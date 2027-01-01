//! Data only. Keep the observable iteration view canonical at mutation time so
//! existing pair cursors can read it live without sorting on every next().
use super::*;

pub(super) const COOKIE: &str = "set-cookie";

#[derive(Default, Serialize, Deserialize)]
#[serde(transparent)]
pub(in crate::runtime) struct Heap(pub(super) Vec<Pairs>);
impl Heap { pub(in crate::runtime) fn contains(&self, id: usize) -> bool { id < self.0.len() } }

fn token(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(|b| b.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&b))
}

fn trimmed(v: &str) -> &str { v.trim_matches(['\t', '\n', '\r', ' ']) }

fn valid_value(v: &str) -> bool {
    v.chars().all(|c| !matches!(c, '\0' | '\r' | '\n') && c <= '\u{ff}')
}

impl Heap {
    pub(in crate::runtime) fn is_empty(&self) -> bool { self.0.is_empty() }

    pub(super) fn remaining(&self, allocated: usize) -> Option<usize> {
        if self.is_empty() { return None; }
        self.0.iter().try_fold(allocated, |remaining, rows| {
            let size = list_size(rows);
            let mut last = None;
            for (k, v) in rows {
                // Joining a final empty duplicate legitimately leaves a trailing ", ".
                if !token(k) || k.bytes().any(|b| b.is_ascii_uppercase()) || !valid_value(v)
                    || trimmed(v) != v && !(k != COOKIE && v.ends_with(", ") && !v.starts_with([' ', '\t']))
                    || k != COOKIE && last.is_some_and(|p| p == COOKIE || p >= k.as_str()) { return None; }
                last = Some(k.as_str());
            }
            remaining.checked_sub(list_storage(size, rows.len())?)
        })
    }
}

pub(super) fn bad_init() -> Fault {
    fault("type", "new Headers(...) expects a record of names to values, iterable [name, value] pairs, or Headers.", usize::MAX, false)
}

fn invalid_header(name: &mut String, prefix: &str, suffix: &str) -> Fault {
    // Reuse the uncommitted input rather than formatting a second name-sized buffer.
    if name.try_reserve(prefix.len() + suffix.len()).is_err() { return allocation_error(); }
    name.insert_str(0, prefix);
    name.push_str(suffix);
    fault("type", std::mem::take(name), usize::MAX, false)
}

fn normalize(name: &mut String, value: &mut String) -> R<()> {
    if !token(name) { return Err(invalid_header(name, "Invalid header name: '", "'")); }
    let text = trimmed(value);
    if !valid_value(text) { return Err(invalid_header(name, "Header '", "' has invalid value")); }
    name.make_ascii_lowercase();
    if text.len() != value.len() { *value = copy_text(text)?; }
    Ok(())
}

fn combine(out: &mut String, value: &str) -> R<()> {
    out.try_reserve(value.len() + 2).map_err(|_| allocation_error())?;
    out.push_str(", ");
    out.push_str(value);
    Ok(())
}

impl Engine {
    pub(super) fn finish_headers(&self, mut pairs: Pairs, depth: usize) -> R<V> {
        let size = list_size(&pairs);
        let mut state = self.state.lock().unwrap();
        let rounds = 1 + u64::from(pairs.len().checked_ilog2().unwrap_or(0));
        self.charge_steps(&mut state, 0, depth, (size as u64).saturating_mul(rounds))?;
        self.admit(&mut state, list_storage(size, pairs.len()).and_then(|n| n.checked_mul(2)).ok_or_else(allocation_error)?)?;
        for (k, v) in &mut pairs { normalize(k, v)?; }
        let mut rows: Pairs = buffer(pairs.len())?;
        for (key, value) in ordered_pairs(pairs, true)? {
            if key != COOKIE {
                if let Some((_, previous)) = rows.last_mut().filter(|(k, _)| k.as_str() == key.as_str()) {
                    combine(previous, &value)?;
                    continue;
                }
            }
            rows.push((key, value));
        }
        let id = state.headers.0.len();
        state.headers.0.try_reserve(1).map_err(|_| allocation_error())?;
        state.headers.0.push(rows);
        Ok(V::SearchParams(ParamsId::Headers(id)))
    }

    pub(super) fn headers_snapshot(&self, state: &mut State, id: usize, depth: usize) -> R<Pairs> {
        let rows = state.headers.0.get(id).ok_or_else(bad_params)?;
        let size = list_size(rows);
        let storage = list_storage(size,rows.len()).ok_or_else(allocation_error)?;
        self.charge_steps(state, 0, depth, (size as u64).saturating_add(1))?;
        self.admit(state, storage)?;
        copy_pairs(&state.headers.0[id])
    }

    pub(super) fn headers_call(&self, id: usize, name: &str, args: &[V], depth: usize) -> R<V> {
        let needed = match name {
            "set" | "append" => 2, "get" | "has" | "delete" => 1, "getSetCookie" => 0,
            _ => return Err(fault("unsupported", "Unsupported Headers method", usize::MAX, false)),
        };
        if args.len() < needed { return Err(fault("type", format!("Headers.{name} requires {needed} argument(s)"), usize::MAX, false)); }
        let mut key = if needed == 0 { COOKIE.into() } else { self.params_text(&args[0], depth)? };
        let mut value = if needed == 2 { self.params_text(&args[1], depth)? } else { String::new() };
        if trimmed(&value).len() != value.len() { self.reserve(value.len())?; }
        normalize(&mut key, &mut value)?;
        let mut state = self.state.lock().unwrap();
        let mut rows = self.headers_snapshot(&mut state, id, depth)?;
        let first = rows.iter().position(|(k,_)| k == &key);
        match name {
            "has" => return Ok(V::Bool(first.is_some())),
            "get" if first.is_none() => return Ok(V::Null),
            "get" => {
                self.admit(&mut state, list_size(&rows))?;
                let mut values = rows.into_iter().filter(|(k,_)| k == &key).map(|(_,v)| v);
                let mut out = values.next().expect("matching header");
                for value in values { combine(&mut out, &value)?; }
                drop(state);
                return self.string(out);
            }
            "getSetCookie" => {
                let count = rows.len() - first.unwrap_or(rows.len());
                self.admit(&mut state, list_storage(0, count).ok_or_else(allocation_error)?)?;
                let mut cookies = buffer(count)?;
                cookies.extend(rows.into_iter().filter(|(k,_)| k == COOKIE).map(|(_,v)| V::Str(Arc::new(v))));
                drop(state);
                return self.array(cookies);
            }
            "delete" => rows.retain(|(k,_)| k != &key),
            _ => {
                let bytes = key.len().checked_add(value.len()).ok_or_else(allocation_error)?;
                self.admit(&mut state, list_storage(bytes, rows.len() + 1).ok_or_else(allocation_error)?)?;
                if name == "set" { rows.retain(|(k,_)| k != &key); }
                if let Some(i) = first.filter(|_| key != COOKIE && name == "append") {
                    self.admit(&mut state, rows[i].1.len())?;
                    combine(&mut rows[i].1, &value)?;
                } else {
                    rows.try_reserve_exact(1).map_err(|_| allocation_error())?;
                    let i = if key == COOKIE { rows.len() } else { rows.partition_point(|(k,_)| k != COOKIE && k < &key) };
                    rows.insert(i,(key,value));
                }
            }
        }
        state.headers.0[id] = rows;
        Ok(V::Undefined)
    }
}