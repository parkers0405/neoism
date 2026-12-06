//! Data only. Keep the observable iteration view canonical at mutation time so
//! existing pair cursors can read it live without sorting on every next().
use super::*;

const COOKIE: &str = "set-cookie";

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
            if size > MAX_PARAMS_LIST_BYTES { return None; }
            let mut last = None;
            for (k, v) in rows {
                // Joining a final empty duplicate legitimately leaves a trailing ", ".
                if !token(k) || k.bytes().any(|b| b.is_ascii_uppercase()) || !valid_value(v)
                    || trimmed(v) != v && !(k != COOKIE && v.ends_with(", ") && !v.starts_with([' ', '\t']))
                    || k != COOKIE && last.is_some_and(|p| p == COOKIE || p >= k.as_str()) { return None; }
                last = Some(k.as_str());
            }
            remaining.checked_sub(list_storage(size, rows.len()))
        })
    }
}

pub(super) fn bad_init() -> Fault {
    fault("type", "new Headers(...) expects a record of names to values, iterable [name, value] pairs, or Headers.", usize::MAX, false)
}

fn normalize(name: &str, v: &str) -> R<(String,String)> {
    if !token(name) { return Err(fault("type", format!("Invalid header name: '{name}'"), usize::MAX, false)); }
    let value = trimmed(v);
    if !valid_value(value) { return Err(fault("type", format!("Header '{name}' has invalid value"), usize::MAX, false)); }
    Ok((name.to_ascii_lowercase(), value.to_owned()))
}

impl Engine {
    pub(super) fn finish_headers(&self, pairs: Pairs, depth: usize) -> R<V> {
        let size = list_size(&pairs);
        let mut state = self.state.lock().unwrap();
        self.charge_steps(&mut state, 0, depth, (size * (1 + pairs.len().checked_ilog2().unwrap_or(0) as usize)) as u64)?;
        self.admit(&mut state, 2 * list_storage(size, pairs.len()))?;
        let mut names = BTreeMap::<String,String>::new();
        let mut cookies = Vec::new();
        for (k,v) in pairs {
            let (key,value) = normalize(&k,&v)?;
            if key == COOKIE { cookies.push((key,value)); }
            else { match names.entry(key) {
                std::collections::btree_map::Entry::Vacant(e) => { e.insert(value); }
                std::collections::btree_map::Entry::Occupied(mut e) => { e.get_mut().push_str(", "); e.get_mut().push_str(&value); }
            } }
        }
        let rows = names.into_iter().chain(cookies).collect();
        let id = state.headers.0.len();
        state.headers.0.push(rows);
        Ok(V::SearchParams(ParamsId::Headers(id)))
    }

    pub(super) fn headers_snapshot(&self, state: &mut State, id: usize, depth: usize) -> R<Pairs> {
        let rows = state.headers.0.get(id).ok_or_else(bad_params)?;
        let size = list_size(rows);
        let storage = list_storage(size,rows.len());
        self.charge_steps(state, 0, depth, size as u64 + 1)?;
        self.admit(state, storage)?;
        Ok(state.headers.0[id].clone())
    }

    pub(super) fn headers_call(&self, id: usize, name: &str, args: &[V], depth: usize) -> R<V> {
        let needed = match name {
            "set" | "append" => 2, "get" | "has" | "delete" => 1, "getSetCookie" => 0,
            _ => return Err(fault("unsupported", "Unsupported Headers method", usize::MAX, false)),
        };
        if args.len() < needed { return Err(fault("type", format!("Headers.{name} requires {needed} argument(s)"), usize::MAX, false)); }
        let raw = if needed == 0 { COOKIE.into() } else { self.params_text(&args[0], depth)? };
        let v = if needed == 2 { self.params_text(&args[1], depth)? } else { String::new() };
        let (key,value) = normalize(&raw, &v)?;
        let mut state = self.state.lock().unwrap();
        let mut rows = self.headers_snapshot(&mut state, id, depth)?;
        let first = rows.iter().position(|(k,_)| k == &key);
        match name {
            "has" => return Ok(V::Bool(first.is_some())),
            "get" if first.is_none() => return Ok(V::Null),
            "get" => {
                drop(state);
                return self.string(rows.iter().filter(|(k,_)| k == &key).map(|(_,v)| v.as_str()).collect::<Vec<_>>().join(", "));
            }
            "getSetCookie" => {
                drop(state);
                return self.array(rows.into_iter().filter(|(k,_)| k == COOKIE).map(|(_,v)| V::Str(Arc::new(v))).collect());
            }
            "delete" => rows.retain(|(k,_)| k != &key),
            _ => {
                self.admit(&mut state, raw.len() + v.len() + PAIR_OVERHEAD)?;
                if name == "set" { rows.retain(|(k,_)| k != &key); }
                if key == COOKIE { rows.push((key,value)); }
                else if let Some(i) = first.filter(|_| name == "append") { rows[i].1.push_str(", "); rows[i].1.push_str(&value); }
                else {
                    let i = rows.partition_point(|(k,_)| k != COOKIE && k < &key);
                    rows.insert(i,(key,value));
                }
            }
        }
        if list_size(&rows) > MAX_PARAMS_LIST_BYTES { return Err(params_limit()); }
        state.headers.0[id] = rows;
        Ok(V::Undefined)
    }
}