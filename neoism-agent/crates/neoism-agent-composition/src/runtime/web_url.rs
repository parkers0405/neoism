//! Local URLs and native form-encoded query lists.
use super::*;
use collection::Projection;
use std::cell::Cell;
use url::{form_urlencoded, quirks, Url};
pub(super) mod headers;

const ENTRY_OVERHEAD: usize = 128;
const PAIR_OVERHEAD: usize = 128;

type Pairs = Vec<(String, String)>;

fn allocation_error() -> Fault {
    fault("limit", "URL or header storage allocation failed", usize::MAX, true)
}

fn buffer<T>(len: usize) -> R<Vec<T>> {
    let mut out = Vec::new();
    out.try_reserve_exact(len).map_err(|_| allocation_error())?;
    Ok(out)
}

fn copy_text(text: &str) -> R<String> {
    let mut out = String::new();
    out.try_reserve_exact(text.len()).map_err(|_| allocation_error())?;
    out.push_str(text);
    Ok(out)
}

fn copy_pairs(rows: &[(String, String)]) -> R<Pairs> {
    let mut out = buffer(rows.len())?;
    for (k, v) in rows { out.push((copy_text(k)?, copy_text(v)?)); }
    Ok(out)
}

// Tie-break by original position so the in-place sort needs no hidden scratch allocation.
fn ordered_pairs(pairs: Pairs, headers: bool) -> R<Pairs> {
    let mut indexed = buffer(pairs.len())?;
    indexed.extend(pairs.into_iter().enumerate());
    indexed.sort_unstable_by(|(i, (a, _)), (j, (b, _))| {
        let order = if headers {
            (a == headers::COOKIE, a).cmp(&(b == headers::COOKIE, b))
        } else {
            a.encode_utf16().cmp(b.encode_utf16())
        };
        order.then_with(|| i.cmp(j))
    });
    let mut out = buffer(indexed.len())?;
    out.extend(indexed.into_iter().map(|(_, pair)| pair));
    Ok(out)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub(super) enum ParamsId {
    Headers(#[serde(deserialize_with = "saved_headers")] usize),
    Owned(#[serde(deserialize_with = "saved_params")] usize),
    // A linked view has no second copy of the query or independent handle to
    // reconcile at restore. Its identity is the owning URL's arena slot.
    Linked(#[serde(deserialize_with = "saved_url")] usize),
}

impl ParamsId {
    pub(super) fn valid(self, state: &State) -> bool {
        match self {
            Self::Headers(id) => id < state.headers.0.len(),
            Self::Owned(id) => id < state.search_params.0.len(),
            Self::Linked(id) => state.urls.contains(id),
        }
    }

    pub(super) fn max_position(self) -> usize {
        // A live list can shrink after a pull. Bound the historical position by
        // representability, not the current length; cursor validation also checks steps.
        match self {
            Self::Owned(_) | Self::Headers(_) => isize::MAX as usize / std::mem::size_of::<(String, String)>(),
            Self::Linked(_) => (isize::MAX as usize).min(u32::MAX as usize).div_ceil(2),
        }
    }
}

#[derive(Default, Serialize, Deserialize)]
#[serde(transparent)]
pub(super) struct ParamsHeap(Vec<Pairs>);

fn list_size(pairs: &[(String, String)]) -> usize {
    pairs.iter().fold(0usize, |size, (k, v)| size.saturating_add(k.len()).saturating_add(v.len()).saturating_add(2))
}

fn list_storage(size: usize, len: usize) -> Option<usize> {
    size.checked_add(len.checked_mul(PAIR_OVERHEAD)?)?.checked_add(ENTRY_OVERHEAD)
}

impl ParamsHeap {
    pub(super) fn contains(&self, id: usize) -> bool { id < self.0.len() }
    pub(super) fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    fn remaining(&self, allocated: usize) -> Option<usize> {
        self.0.iter().try_fold(allocated, |remaining, pairs| {
            remaining.checked_sub(list_storage(list_size(pairs), pairs.len())?)
        })
    }
}

// Collect typed references wherever serde decodes them (operands, generators,
// jobs, throws, etc.). A JSON payload that happens to have the same tag is not
// a VM handle. Only maxima are needed because these arenas are dense.
#[derive(Default)]
pub(super) struct SavedLinks {
    headers: Option<usize>,
    regex: Option<usize>,
    url: Option<usize>,
    params: Option<usize>,
    iterator: Option<usize>,
}

thread_local! {
    static SAVED_LINKS: Cell<Option<SavedLinks>> = const { Cell::new(None) };
}

pub(super) fn track_saved_links<T>(decode: impl FnOnce() -> T) -> (T, SavedLinks) {
    struct Restore(Option<SavedLinks>);
    impl Drop for Restore {
        fn drop(&mut self) { SAVED_LINKS.replace(self.0.take()); }
    }
    let _restore = Restore(SAVED_LINKS.replace(Some(SavedLinks::default())));
    let data = decode();
    (data, SAVED_LINKS.take().expect("tracking scope"))
}

impl SavedLinks {
    pub(super) fn valid_regex(&self, heap: Option<&regex::Heap>) -> bool {
        self.regex.is_none_or(|id| heap.is_some_and(|arena| arena.contains(id)))
    }

    pub(super) fn valid(
        &self, urls: Option<&Heap>, params: Option<&ParamsHeap>, headers: Option<&headers::Heap>, iterators: usize, allocated: usize, limit: Option<usize>,
    ) -> bool {
        self.url.is_none_or(|id| urls.is_some_and(|arena| arena.contains(id)))
            && self.headers.is_none_or(|id| headers.is_some_and(|arena| id < arena.0.len()))
            && self.params.is_none_or(|id| params.is_some_and(|arena| id < arena.0.len()))
            && self.iterator.is_none_or(|id| id < iterators)
            && limit.is_none_or(|max| allocated <= max)
            && allocated.checked_sub(collection::cursor_bytes(iterators)).and_then(|remaining| {
                match params {
                    Some(arena) if !arena.is_empty() => arena.remaining(remaining),
                    Some(_) => None,
                    None => Some(remaining),
                }
            }).and_then(|remaining| match headers { Some(h) => h.remaining(remaining), None => Some(remaining) })
            .is_some_and(|remaining| urls.is_none_or(|urls| urls.valid(remaining)))
    }
}

pub(super) fn saved_regex<'de, D: serde::Deserializer<'de>>(d: D) -> Result<usize, D::Error> {
    saved_id(d, |links| &mut links.regex)
}

fn saved_id<'de, D: serde::Deserializer<'de>>(d: D, field: impl FnOnce(&mut SavedLinks) -> &mut Option<usize>) -> Result<usize, D::Error> {
    let id = usize::deserialize(d)?;
    let mut links = SAVED_LINKS.take();
    if let Some(links) = &mut links {
        let max = field(links);
        *max = (*max).max(Some(id));
    }
    SAVED_LINKS.set(links);
    Ok(id)
}

pub(super) fn saved_url<'de, D: serde::Deserializer<'de>>(d: D) -> Result<usize, D::Error> {
    saved_id(d, |links| &mut links.url)
}

pub(super) fn saved_setter<'de, D: serde::Deserializer<'de>>(d: D) -> Result<String, D::Error> {
    let name = String::deserialize(d)?;
    if crate::members::url_setter(&name) { Ok(name) } else {
        Err(serde::de::Error::custom("Invalid URL assignment property in checkpoint"))
    }
}

fn saved_params<'de, D: serde::Deserializer<'de>>(d: D) -> Result<usize, D::Error> {
    saved_id(d, |links| &mut links.params)
}

fn saved_headers<'de, D: serde::Deserializer<'de>>(d: D) -> Result<usize, D::Error> {
    saved_id(d, |links| &mut links.headers)
}

pub(super) fn saved_iterator<'de, D: serde::Deserializer<'de>>(d: D) -> Result<usize, D::Error> {
    saved_id(d, |links| &mut links.iterator)
}

pub(super) fn saved_method<'de, D: serde::Deserializer<'de>>(d: D) -> Result<(Box<V>, String), D::Error> {
    let (receiver, name) = <(Box<V>, String)>::deserialize(d)?;
    let mut root = receiver.as_ref();
    while let V::Method(inner, _) = root { root = inner; }
    let valid = match root {
        V::SearchParams(ParamsId::Headers(_)) => matches!(receiver.as_ref(), V::SearchParams(ParamsId::Headers(_))) && crate::members::headers_method(&name),
        V::Url(_) => matches!(receiver.as_ref(), V::Url(_)) && crate::members::url_method(&name),
        V::SearchParams(_) => matches!(receiver.as_ref(), V::SearchParams(_)) && crate::members::search_params_method(&name),
        V::CollectionIterator(_) => matches!(receiver.as_ref(), V::CollectionIterator(_)) && name == "next",
        _ => true,
    };
    if !valid { return Err(serde::de::Error::custom("Invalid URL, URLSearchParams or iterator method in checkpoint")); }
    Ok((receiver, name))
}

#[derive(Default, Serialize, Deserialize)]
#[serde(transparent)]
pub(super) struct Heap(Vec<Entry>);

#[derive(Serialize, Deserialize)]
#[serde(transparent)]
struct Entry(#[serde(with = "canonical")] Arc<Url>);

mod canonical {
    use super::*;

    pub(super) fn parse(href: &str) -> Option<Url> {
        // url stores component offsets in u32, including when restored URLs are mutated.
        u32::try_from(href.len()).ok()?;
        let url = Url::parse(href).ok()?;
        (url.as_str() == href).then_some(url)
    }

    pub(super) fn serialize<S: serde::Serializer>(url: &Arc<Url>, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(url.as_str())
    }

    pub(super) fn deserialize<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Arc<Url>, D::Error> {
        let href = String::deserialize(d)?;
        parse(&href).map(Arc::new).ok_or_else(|| serde::de::Error::custom("Invalid or noncanonical URL in checkpoint"))
    }
}

impl Heap {
    pub(super) fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub(super) fn contains(&self, id: usize) -> bool {
        id < self.0.len()
    }

    pub(super) fn valid(&self, allocated: usize) -> bool {
        !self.is_empty() && self.0.iter().try_fold(allocated, |remaining, Entry(url)| {
            remaining.checked_sub(ENTRY_OVERHEAD + url.as_str().len())
        }).is_some()
    }
}

pub(super) enum Operation {
    Construct,
    CanParse,
    Parse,
}

fn parse_storage(bytes: usize) -> R<usize> {
    bytes.checked_mul(16).and_then(|n| n.checked_add(512)).ok_or_else(allocation_error)
}

// In-place url setters can unwrap offset conversions. Check representability
// before mutating, allowing for percent expansion and component delimiters.
fn mutation_storage(url: &Url, input: &str) -> R<usize> {
    let bound = input.len().checked_mul(3)
        .and_then(|n| n.checked_add(url.as_str().len()))
        .and_then(|n| n.checked_add(8)).ok_or_else(allocation_error)?;
    u32::try_from(bound).map_err(|_| allocation_error())?;
    parse_storage(url.as_str().len() + input.len())
}

impl Engine {
    fn url_get(&self, id: usize) -> R<Arc<Url>> {
        self.state.lock().unwrap().urls.0.get(id).map(|Entry(url)| url.clone())
            .ok_or_else(|| fault("checkpoint", "Invalid URL handle", usize::MAX, true))
    }

    fn url_text<'a>(&self, value: &'a V) -> R<Cow<'a, str>> {
        let text = match value {
            V::Str(s) => Cow::Borrowed(s.as_str()),
            V::Url(id) => Cow::Owned(self.url_href(*id)?),
            V::Undefined | V::Null | V::Bool(_) | V::Num(_) | V::BigInt(_) => Cow::Owned(self.text(value)?),
            _ => return Err(fault("type", "URL input and base require a primitive or URL value", usize::MAX, false)),
        };
        Ok(text)
    }

    fn charge_url_parse(&self, bytes: usize, depth: usize) -> R<()> {
        self.step(0, depth)?;
        self.charge_steps(&mut self.state.lock().unwrap(), 0, depth, bytes as u64)?;
        // Account up front for percent expansion, parser/IDNA scratch, and failed parses.
        self.reserve(parse_storage(bytes)?)
    }

    pub(super) fn url_create(&self, operation: Operation, input: &V, base: &V, argc: usize, depth: usize) -> R<V> {
        if argc == 0 {
            return Err(fault("type", "URL requires an input argument", usize::MAX, false));
        }
        let input = self.url_text(input)?;
        let base = if matches!(base, V::Undefined) { None } else { Some(self.url_text(base)?) };
        self.charge_url_parse(input.len() + base.as_ref().map_or(0, |s| s.len()), depth)?;
        let parsed = match base {
            Some(base) => Url::parse(&base).and_then(|base| base.join(&input)),
            None => Url::parse(&input),
        };
        let parsed = match parsed {
            Ok(url) => {
                let href = url.as_str();
                // Use precisely the representation a checkpoint can reconstruct.
                self.charge_url_parse(href.len(), depth)?;
                canonical::parse(href)
            }
            Err(_) => None,
        };
        match (operation, parsed) {
            (Operation::CanParse, url) => Ok(V::Bool(url.is_some())),
            (Operation::Parse, None) => Ok(V::Null),
            (Operation::Construct, None) => Err(fault("type", "Invalid URL or base URL", usize::MAX, false)),
            (_, Some(url)) => {
                let mut state = self.state.lock().unwrap();
                self.admit(&mut state, ENTRY_OVERHEAD + url.as_str().len())?;
                let id = state.urls.0.len();
                state.urls.0.try_reserve(1).map_err(|_| allocation_error())?;
                state.urls.0.push(Entry(Arc::new(url)));
                Ok(V::Url(id))
            }
        }
    }

    pub(super) fn url_href(&self, id: usize) -> R<String> {
        let url = self.url_get(id)?;
        self.reserve(url.as_str().len() + 32)?;
        copy_text(url.as_str())
    }

    pub(super) fn url_member(&self, id: usize, key: String) -> R<V> {
        if key == "searchParams" {
            self.url_get(id)?;
            return Ok(V::SearchParams(ParamsId::Linked(id)));
        }
        if crate::members::url_method(&key) {
            self.url_get(id)?;
            self.reserve(key.len() + std::mem::size_of::<V>())?;
            return Ok(V::Method(Box::new(V::Url(id)), key));
        }
        let url = self.url_get(id)?;
        let text = match key.as_str() {
            "origin" => return self.url_origin(&url),
            "href" => quirks::href(&url),
            "protocol" => quirks::protocol(&url),
            "username" => quirks::username(&url),
            "password" => quirks::password(&url),
            "host" => quirks::host(&url),
            "hostname" => quirks::hostname(&url),
            "port" => quirks::port(&url),
            "pathname" => quirks::pathname(&url),
            "search" => quirks::search(&url),
            "hash" => quirks::hash(&url),
            _ => return Err(fault("unsupported", "Unsupported URL member", usize::MAX, false)),
        };
        self.reserve(text.len() + 32)?;
        Ok(V::Str(Arc::new(copy_text(text)?)))
    }

    pub(super) fn url_set(&self, id: usize, key: &str, value: &V) -> R<()> {
        let text = self.url_text(value)?;
        let mut state = self.state.lock().unwrap();
        let previous = state.urls.0.get(id).ok_or_else(|| {
            fault("checkpoint", "Invalid URL assignment target", usize::MAX, true)
        })?.0.clone();
        let estimate = previous.as_str().len() + text.len();
        self.charge_steps(&mut state, 0, 0, estimate as u64 + 1)?;
        self.admit(&mut state, mutation_storage(&previous, &text)?)?;
        let mut changed = (*previous).clone();
        match key {
            "href" => quirks::set_href(&mut changed, &text).map_err(|_| {
                fault("type", "URL.href received an invalid value", usize::MAX, false)
            })?,
            "protocol" => { let _ = quirks::set_protocol(&mut changed, &text); }
            "username" => { let _ = quirks::set_username(&mut changed, &text); }
            "password" => { let _ = quirks::set_password(&mut changed, &text); }
            "host" => { let _ = quirks::set_host(&mut changed, &text); }
            "hostname" => { let _ = quirks::set_hostname(&mut changed, &text); }
            "port" => { let _ = quirks::set_port(&mut changed, &text); }
            "pathname" => quirks::set_pathname(&mut changed, &text),
            "search" => quirks::set_search(&mut changed, &text),
            "hash" => quirks::set_hash(&mut changed, &text),
            _ => return Err(fault("checkpoint", "Invalid URL assignment property", usize::MAX, true)),
        }
        let href = changed.as_str();
        if href == previous.as_str() { return Ok(()); }
        let canonical = canonical::parse(href).ok_or_else(|| {
            fault("type", "Updated URL cannot round-trip through the URL parser", usize::MAX, false)
        })?;
        self.admit(&mut state, ENTRY_OVERHEAD + href.len())?;
        state.urls.0[id] = Entry(Arc::new(canonical));
        Ok(())
    }

    fn url_origin(&self, url: &Url) -> R<V> {
        let mut current = None;
        // url::Url::origin recurses for blob URLs. Keep those reparses iterative and metered.
        loop {
            let url = current.as_ref().unwrap_or(url);
            match url.scheme() {
                "ftp" | "http" | "https" | "ws" | "wss" => {
                    self.reserve(quirks::host(url).len().checked_mul(3).and_then(|n| n.checked_add(64)).ok_or_else(allocation_error)?)?;
                    return Ok(V::Str(Arc::new(quirks::origin(url))));
                }
                "blob" => {
                    let path = url.path();
                    self.charge_url_parse(path.len(), 0)?;
                    let Ok(inner) = Url::parse(path) else { break };
                    current = Some(inner);
                }
                _ => break,
            }
        }
        self.reserve(36)?;
        Ok(V::Str(Arc::new("null".into())))
    }
}

fn bad_params() -> Fault {
    fault("checkpoint", "Invalid URLSearchParams handle", usize::MAX, true)
}

fn pair_error() -> Fault {
    fault("type", "URLSearchParams requires native [name, value] pairs of length two", usize::MAX, false)
}

impl Engine {
    fn params_text(&self, value: &V, depth: usize) -> R<String> {
        let text = match value {
            V::SearchParams(ParamsId::Headers(_)) => "[object Headers]".to_owned(),
            V::Str(s) => {
                self.reserve(s.len() + 32)?;
                copy_text(s)?
            }
            V::Undefined | V::Null | V::Bool(_) | V::Num(_) | V::BigInt(_) | V::Object(_) => self.text(value)?,
            V::Url(id) => self.url_href(*id)?,
            V::SearchParams(id) => {
                let mut state = self.state.lock().unwrap();
                let pairs = self.params_snapshot(&mut state, *id, depth)?;
                self.params_encode(&mut state, &pairs, depth)?
            }
            _ => return Err(fault("type", "Unsupported URLSearchParams text conversion", usize::MAX, false)),
        };
        self.charge_steps(&mut self.state.lock().unwrap(), 0, depth, text.len() as u64)?;
        Ok(text)
    }

    fn params_parse(&self, state: &mut State, input: &str, depth: usize) -> R<Pairs> {
        self.charge_steps(state, 0, depth, input.len() as u64 + 1)?;
        let rows = input.split('&').filter(|s| !s.is_empty()).count();
        let bytes = input.len().checked_mul(5).ok_or_else(allocation_error)?;
        self.admit(state, list_storage(bytes, rows).ok_or_else(allocation_error)?)?;
        let mut pairs = buffer(rows)?;
        let own = |s: Cow<'_, str>| match s {
            Cow::Owned(s) => Ok(s),
            Cow::Borrowed(s) => copy_text(s),
        };
        for (k, v) in form_urlencoded::parse(input.as_bytes()) {
            pairs.push((own(k)?, own(v)?));
        }
        Ok(pairs)
    }

    pub(super) fn params_snapshot(&self, state: &mut State, id: ParamsId, depth: usize) -> R<Pairs> {
        match id {
            ParamsId::Headers(id) => self.headers_snapshot(state, id, depth),
            ParamsId::Owned(id) => {
                let pairs = state.search_params.0.get(id).ok_or_else(bad_params)?;
                let size = list_size(pairs);
                let memory = list_storage(size, pairs.len()).ok_or_else(allocation_error)?;
                self.charge_steps(state, 0, depth, size as u64)?;
                self.admit(state, memory)?;
                copy_pairs(&state.search_params.0[id])
            }
            ParamsId::Linked(id) => {
                let url = state.urls.0.get(id).ok_or_else(bad_params)?.0.clone();
                self.params_parse(state, url.query().unwrap_or_default(), depth)
            }
        }
    }

    pub(super) fn params_pull(
        &self, state: &mut State, target: ParamsId, position: usize, projection: Projection, depth: usize,
    ) -> R<Option<(V, Option<V>)>> {
        let project = |key: &str, value: &str| -> R<_> {
            let string = |text: &str| copy_text(text).map(|s| V::Str(Arc::new(s)));
            Ok(Some(match projection {
                Projection::Keys => (string(key)?, None),
                Projection::Values => (string(value)?, None),
                Projection::Entries => (string(key)?, Some(string(value)?)),
            }))
        };
        match target {
            ParamsId::Headers(id) => {
                let rows = state.headers.0.get(id).ok_or_else(bad_params)?;
                let Some((k,v)) = rows.get(position) else { return Ok(None) };
                let size = k.len() + v.len();
                self.charge_steps(state, 0, depth, 1 + size as u64)?;
                self.admit(state, size + PAIR_OVERHEAD)?;
                let (k,v) = &state.headers.0[id][position];
                project(k,v)
            }
            ParamsId::Owned(id) => {
                let pairs = state.search_params.0.get(id).ok_or_else(bad_params)?;
                let Some((key, value)) = pairs.get(position) else { return Ok(None); };
                let bytes = match projection {
                    Projection::Keys => key.len(),
                    Projection::Values => value.len(),
                    Projection::Entries => key.len() + value.len(),
                };
                self.charge_steps(state, 0, depth, 1 + bytes as u64)?;
                self.admit(state, bytes + PAIR_OVERHEAD)?;
                let (key, value) = &state.search_params.0[id][position];
                project(key, value)
            }
            ParamsId::Linked(id) => {
                // The URL remains the sole source of truth. Locate one field
                // by list ordinal, without materializing or decoding a list.
                let url = state.urls.0.get(id).ok_or_else(bad_params)?.0.clone();
                let query = url.query().unwrap_or_default();
                self.charge_steps(state, 0, depth, 1 + query.len() as u64)?;
                let Some(field) = query.split('&').filter(|field| !field.is_empty()).nth(position) else { return Ok(None); };
                self.charge_steps(state, 0, depth, field.len() as u64)?;
                self.admit(state, field.len().checked_mul(8).and_then(|n| n.checked_add(PAIR_OVERHEAD)).ok_or_else(allocation_error)?)?;
                let (key, value) = form_urlencoded::parse(field.as_bytes()).next().expect("nonempty query field");
                project(&key, &value)
            }
        }
    }

    fn params_encode(&self, state: &mut State, pairs: &[(String, String)], depth: usize) -> R<String> {
        let size = list_size(pairs);
        self.charge_steps(state, 0, depth, size as u64)?;
        let bytes = size.checked_mul(3).ok_or_else(allocation_error)?;
        self.admit(state, bytes.checked_add(32).ok_or_else(allocation_error)?)?;
        let mut out = String::new();
        out.try_reserve_exact(bytes).map_err(|_| allocation_error())?;
        Ok(form_urlencoded::Serializer::new(out).extend_pairs(pairs).finish())
    }

    pub(super) fn search_params_create(&self, init: V, depth: usize, headers: bool) -> R<V> {
        self.step(0, depth)?;
        let mut pairs = Vec::new();
        let mut push = |k: String, v: String| -> R<()> {
            self.reserve(k.len().checked_add(v.len()).and_then(|n| n.checked_add(PAIR_OVERHEAD)).ok_or_else(allocation_error)?)?;
            pairs.try_reserve(1).map_err(|_| allocation_error())?;
            pairs.push((k, v));
            Ok(())
        };
        let mut push_pair = |item| -> R<()> {
            let V::Array(id) = item else { return Err(pair_error()); };
            let (k, v) = {
                let state = self.state.lock().unwrap();
                let [k, v] = state.arrays.get(id).ok_or_else(bad_params)?.as_slice() else { return Err(pair_error()); };
                (k.clone(), v.clone())
            };
            self.step(0, depth)?;
            push(self.params_text(&k, depth)?, self.params_text(&v, depth)?)
        };
        match init {
            V::Undefined => {}
            V::Str(_) | V::Null | V::Num(_) | V::Bool(_) => {
                if headers { return Err(headers::bad_init()); }
                let text = self.params_text(&init, depth)?;
                let input = text.strip_prefix('?').unwrap_or(&text);
                pairs = self.params_parse(&mut self.state.lock().unwrap(), input, depth)?;
            }
            V::SearchParams(id) => pairs = self.params_snapshot(&mut self.state.lock().unwrap(), id, depth)?,
            V::Object(id) => for (key, value) in self.object_snapshot(id)? {
                self.charge_steps(&mut self.state.lock().unwrap(), 0, depth, key.len() as u64 + 1)?;
                push(key, self.params_text(&value, depth)?)?;
            },
            V::Array(id) => for item in self.array_snapshot(id)? { push_pair(item)?; },
            V::Collection(id) => {
                let mut cursor = 0;
                while let Some(item) = self.collection_next(id, &mut cursor, depth)? { push_pair(item)?; }
            }
            V::CollectionIterator(id) => {
                while let Some(item) = self.collection_iterator_advance(id, depth)? { push_pair(item)?; }
            }
            _ if headers => return Err(headers::bad_init()),
            _ => return Err(fault("type", "URLSearchParams requires a query string, native record, native pairs, or URLSearchParams", usize::MAX, false)),
        }
        if headers { return self.finish_headers(pairs, depth); }
        let mut state = self.state.lock().unwrap();
        self.admit(&mut state, list_storage(list_size(&pairs), pairs.len()).ok_or_else(allocation_error)?)?;
        let id = state.search_params.0.len();
        state.search_params.0.try_reserve(1).map_err(|_| allocation_error())?;
        state.search_params.0.push(pairs);
        Ok(V::SearchParams(ParamsId::Owned(id)))
    }

    pub(super) fn search_params_member(&self, id: ParamsId, key: String) -> R<V> {
        if matches!(id, ParamsId::Headers(_)) {
            if !crate::members::headers_method(&key) { return Err(fault("unsupported", "Unsupported Headers member", usize::MAX, false)); }
            self.reserve(key.len() + std::mem::size_of::<V>())?;
            return Ok(V::Method(Box::new(V::SearchParams(id)), key));
        }
        if key == "size" {
            let mut state = self.state.lock().unwrap();
            let size = match id {
                ParamsId::Headers(_) => unreachable!(),
                ParamsId::Owned(id) => state.search_params.0.get(id).ok_or_else(bad_params)?.len(),
                ParamsId::Linked(id) => {
                    let url = state.urls.0.get(id).ok_or_else(bad_params)?.0.clone();
                    let query = url.query().unwrap_or_default();
                    self.charge_steps(&mut state, 0, 0, query.len() as u64)?;
                    query.split('&').filter(|field| !field.is_empty()).count()
                }
            };
            return Ok(V::Num(size as f64));
        }
        if !crate::members::search_params_method(&key) {
            return Err(fault("unsupported", "Unsupported URLSearchParams member", usize::MAX, false));
        }
        self.reserve(key.len() + std::mem::size_of::<V>())?;
        Ok(V::Method(Box::new(V::SearchParams(id)), key))
    }

    pub(super) fn search_params_call(&self, id: ParamsId, name: &str, args: &[V], depth: usize) -> R<V> {
        let projection = match name {
            "keys" => Some(Projection::Keys),
            "values" => Some(Projection::Values),
            "entries" => Some(Projection::Entries),
            _ => None,
        };
        if let Some(projection) = projection {
            return self.params_iterator(id, projection, depth).map(V::CollectionIterator);
        }
        if let ParamsId::Headers(id) = id { return self.headers_call(id, name, args, depth); }
        self.step(0, depth)?;
        let needed = match name {
            "append" | "set" => 2,
            "get" | "getAll" | "has" | "delete" => 1,
            "sort" | "toString" => 0,
            _ => return Err(fault("unsupported", "Unsupported URLSearchParams method", usize::MAX, false)),
        };
        if args.len() < needed {
            return Err(fault("type", format!("URLSearchParams.{name} requires {needed} argument(s)"), usize::MAX, false));
        }
        let key = if needed > 0 { self.params_text(&args[0], depth)? } else { String::new() };
        let value = match (needed, name, args.get(1)) {
            (2, _, Some(value)) => Some(self.params_text(value, depth)?),
            (1, "has" | "delete", Some(value)) if !matches!(value, V::Undefined) => Some(self.params_text(value, depth)?),
            _ => None,
        };
        // Read the current list and commit the replacement under the same lock;
        // independent script turns cannot overwrite an intervening mutation.
        let mut state = self.state.lock().unwrap();
        let mut pairs = self.params_snapshot(&mut state, id, depth)?;
        let matches = |(k, v): &(String, String)| k == &key && value.as_ref().is_none_or(|x| v == x);
        match name {
            "toString" => return Ok(V::Str(Arc::new(self.params_encode(&mut state, &pairs, depth)?))),
            "get" => return Ok(pairs.into_iter().find(matches).map_or(V::Null, |(_, v)| V::Str(Arc::new(v)))),
            "has" => return Ok(V::Bool(pairs.iter().any(matches))),
            "getAll" => {
                let count = pairs.iter().filter(|p| matches(p)).count();
                self.admit(&mut state, list_storage(0, count).ok_or_else(allocation_error)?)?;
                let mut found = buffer(count)?;
                found.extend(pairs.into_iter().filter(matches).map(|(_, v)| V::Str(Arc::new(v))));
                drop(state);
                return self.array(found);
            }
            "delete" => pairs.retain(|pair| !matches(pair)),
            "sort" => {
                let rounds = pairs.len().checked_ilog2().unwrap_or(0) as usize + 1;
                self.charge_steps(&mut state, 0, depth, (list_size(&pairs) as u64).saturating_mul(2 * rounds as u64))?;
                self.admit(&mut state, list_storage(0, pairs.len()).ok_or_else(allocation_error)?)?;
                pairs = ordered_pairs(pairs, false)?;
            }
            "append" | "set" => {
                let value = value.expect("required second argument");
                self.admit(&mut state, list_storage(0, pairs.len()).ok_or_else(allocation_error)?)?;
                pairs.try_reserve_exact(1).map_err(|_| allocation_error())?;
                if name == "set" {
                    let mut value = Some(value);
                    pairs.retain_mut(|(k, v)| {
                        if k != &key { return true; }
                        let Some(replacement) = value.take() else { return false; };
                        *v = replacement;
                        true
                    });
                    if let Some(value) = value { pairs.push((key, value)); }
                } else {
                    pairs.push((key, value));
                }
            }
            _ => unreachable!(),
        }
        match id {
            ParamsId::Headers(_) => unreachable!(),
            ParamsId::Owned(id) => state.search_params.0[id] = pairs,
            ParamsId::Linked(id) => {
                let text = self.params_encode(&mut state, &pairs, depth)?;
                let url = state.urls.0[id].0.clone();
                let estimate = url.as_str().len() + text.len();
                self.charge_steps(&mut state, 0, depth, estimate as u64)?;
                self.admit(&mut state, mutation_storage(&url, &text)?)?;
                let mut changed = (*url).clone();
                changed.set_query((!pairs.is_empty()).then_some(text.as_str()));
                let canonical = canonical::parse(changed.as_str()).ok_or_else(|| {
                    fault("type", "Updated URL cannot round-trip through the URL parser", usize::MAX, false)
                })?;
                self.admit(&mut state, ENTRY_OVERHEAD + changed.as_str().len())?;
                state.urls.0[id] = Entry(Arc::new(canonical));
            }
        }
        Ok(V::Undefined)
    }
}