use super::*;

// Separate arena: no record key, JSON value or VM diagnostic conveys the brand.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Entry {
    pub name: String,
    pub message: Option<Arc<String>>,
    pub cause: Option<V>,
    pub errors: Option<usize>,
}

// Include handles in faults, scheduler jobs and unfinished operands, not just envs.
thread_local! { static HIGHEST: std::cell::Cell<Option<usize>> = const { std::cell::Cell::new(None) }; }
pub(super) fn track<T>(decode: impl FnOnce() -> T) -> (T, Option<usize>) {
    struct Restore(Option<usize>);
    impl Drop for Restore { fn drop(&mut self) { HIGHEST.set(self.0); } }
    let _restore = Restore(HIGHEST.take());
    (decode(), HIGHEST.take())
}
pub(super) fn saved_id<'de, D: serde::Deserializer<'de>>(d: D) -> Result<usize, D::Error> {
    let id = usize::deserialize(d)?;
    HIGHEST.set(HIGHEST.get().max(Some(id)));
    Ok(id)
}

impl Engine {
    pub(super) fn script_error(&self, name: &str, args: &[V], depth: usize) -> R<V> {
        let aggregate = name == "AggregateError";
        let i = usize::from(aggregate);
        let message = match args.get(i) {
            None | Some(V::Undefined) => None,
            Some(v) => Some(Arc::new(self.text(v)?)),
        };
        let cause = match args.get(i + 1) {
            Some(V::Object(id)) => self.state.lock().unwrap().objects[*id].get("cause").cloned(),
            Some(V::GetterRecord(_)) => return Err(getters::unsupported()),
            Some(V::ScriptError(id)) => self.state.lock().unwrap().script_errors[*id].cause.clone(),
            _ => None,
        };
        let errors = if aggregate {
            let items = match args.first() {
                Some(V::Array(id)) => self.array_snapshot(*id)?,
                Some(V::Str(s)) => self.characters(s, 0, depth)?,
                Some(v @ (V::ByteCodec(_) | V::SearchParams(_) | V::Collection(_) | V::CollectionIterator(_))) => self.collect_native_items(v.clone(), depth)?,
                _ => return Err(fault("type", "AggregateError requires a native iterable", usize::MAX, false)),
            };
            let V::Array(id) = self.array(items)? else { unreachable!() };
            Some(id)
        } else { None };
        self.reserve(256 + message.as_ref().map_or(0, |s| s.len()))?;
        if let Some(v) = &cause { self.data_depth(v, 1)?; }
        if let Some(id) = errors { self.data_depth(&V::Array(id), 1)?; }
        let mut s = self.state.lock().unwrap();
        let id = s.script_errors.len();
        s.script_errors.push(Entry { name: name.into(), message, cause, errors });
        Ok(V::ScriptError(id))
    }

    pub(super) fn error_text(&self, id: usize) -> R<String> {
        let entry = self.state.lock().unwrap().script_errors[id].clone();
        let message = entry.message.as_deref().map(String::as_str).unwrap_or("");
        self.reserve(entry.name.len() + message.len() + 2)?;
        Ok(if message.is_empty() { entry.name } else { format!("{}: {message}", entry.name) })
    }

    pub(super) fn error_member(&self, id: usize, key: &str) -> R<V> {
        let entry = self.state.lock().unwrap().script_errors[id].clone();
        match key {
            "name" => self.string(entry.name),
            "message" => Ok(V::Str(entry.message.unwrap_or_default())),
            "errors" => Ok(entry.errors.map_or(V::Undefined, V::Array)),
            "cause" => Ok(entry.cause.unwrap_or(V::Undefined)),
            "toString" => Ok(V::Method(Box::new(V::ScriptError(id)), key.into())),
            _ => Ok(V::Undefined),
        }
    }
}