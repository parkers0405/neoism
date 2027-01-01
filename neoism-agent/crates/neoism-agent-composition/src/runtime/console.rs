//! Captured diagnostics only. The timer clock is VM fuel, never host time.
use super::*;

#[derive(Default, Clone, Serialize, Deserialize)]
pub(super) struct Local {
    groups: u64,
    counts: BTreeMap<String, u64>,
    timers: BTreeMap<String, u64>,
}

impl Local {
    pub(super) fn empty(&self) -> bool {
        self.groups == 0 && self.counts.is_empty() && self.timers.is_empty()
    }
    pub(super) fn valid(&self, steps: u64, allocated: usize) -> bool {
        let mut remaining = allocated;
        self.groups <= steps && self.counts.iter().chain(&self.timers).all(|(k, v)| {
            let Some(rest) = remaining.checked_sub(96usize.saturating_add(k.len())) else { return false; };
            remaining = rest;
            *v <= steps
        })
    }
}

fn limit() -> Fault { fault("limit", "Console allocation or counter overflow", usize::MAX, true) }

// Stream indentation as well as payload into the same UTF-8 byte budget.
struct Line<'a> { engine: &'a Engine, text: String, indent: usize, cap: usize, clipped: bool, error: Option<Fault> }
impl Line<'_> {
    fn grow(&mut self, n: usize) -> bool {
        if self.clipped { return false; }
        let needed = self.text.len() + n;
        if needed <= self.text.capacity() { return true; }
        let target = needed.max(self.text.capacity().saturating_mul(2)).min(self.cap);
        let result = self.engine.reserve(target - self.text.capacity()).and_then(|_| {
            self.text.try_reserve_exact(target - self.text.len()).map_err(|_| limit())
        });
        if let Err(e) = result { self.error = Some(e); self.clipped = true; return false; }
        true
    }
    fn raw(&mut self, s: &str) {
        if self.clipped { return; }
        let mut n = s.len().min(self.cap - self.text.len());
        while !s.is_char_boundary(n) { n -= 1; }
        if !self.grow(n) { return; }
        self.text.push_str(&s[..n]);
        self.clipped |= n < s.len();
    }
    fn put(&mut self, s: &str) {
        if self.clipped { return; }
        if self.indent == 0 { self.raw(s); return; }
        for part in s.split_inclusive(['\r','\n','\u{2028}','\u{2029}']) {
            self.raw(part);
            if self.clipped { break; }
            if part.ends_with(['\r','\n','\u{2028}','\u{2029}']) { self.pad(); }
        }
    }
    fn pad(&mut self) {
        let n = self.indent.min(self.cap - self.text.len());
        if !self.grow(n) { return; }
        self.text.extend(std::iter::repeat_n(' ', n)); self.clipped |= n < self.indent;
    }
    fn json(&mut self, v: &Value) {
        if let Value::String(s) = v { self.put(s); } else {
            match bounded_json(v, self.cap - self.text.len()) {
                Ok(bytes) => self.put(std::str::from_utf8(&bytes).unwrap()),
                Err(_) => self.clipped = true,
            }
        }
    }
}

impl Engine {
    pub(super) fn console(&self, method: &str, mut args: &[V], depth: usize) -> R<V> {
        let first = args.first().unwrap_or(&V::Undefined);
        let mut prefix = "";
        let mut message = String::new();
        let (groups, cap) = {
            let s = self.state.lock().unwrap();
            (s.console.groups, self.limits.max_log_bytes.saturating_sub(s.log_bytes))
        };
        match method {
            "log" | "info" => (), "warn" => prefix = "[warn] ", "error" => prefix = "[error] ", "debug" => prefix = "[debug] ",
            "assert" => {
                if first.truthy() { return Ok(V::Undefined); }
                prefix = "[error] "; args = args.get(1..).unwrap_or_default();
                message.push_str(match args.first() { None => "Assertion failed", Some(V::Str(_)) => "Assertion failed: ", _ => "Assertion failed " });
            }
            "trace" => { prefix = "[error] "; message.push_str(if args.is_empty() { "Trace" } else { "Trace: " }); }
            "dir" => { args = std::slice::from_ref(first); }
            "groupEnd" => { let mut s = self.state.lock().unwrap(); s.console.groups = s.console.groups.saturating_sub(1); return Ok(V::Undefined); }
            "group" | "groupCollapsed" => {
                let mut s = self.state.lock().unwrap();
                s.console.groups = s.console.groups.checked_add(1).ok_or_else(limit)?;
                if args.is_empty() { return Ok(V::Undefined); }
            }
            "count" | "countReset" | "time" | "timeLog" | "timeEnd" => {
                let label = if matches!(first,V::Undefined) { "default".into() } else { self.text(first)? };
                self.reserve(label.len().saturating_add(64))?;
                let tail = args.get(1..).unwrap_or_default(); args = &[];
                let mut s = self.state.lock().unwrap(); let now = s.steps;
                self.charge_steps(&mut s, 0, depth, label.len() as u64)?;
                let new_label = match method { "count" => !s.console.counts.contains_key(&label), "time" => !s.console.timers.contains_key(&label), _ => false };
                if new_label { self.admit(&mut s, 96 + label.len())?; }
                let map = if method.starts_with("count") { &mut s.console.counts } else { &mut s.console.timers };
                match (method, map.get(&label).copied()) {
                    ("count", n) => { let n = n.unwrap_or(0).checked_add(1).ok_or_else(limit)?; message = format!("{label}: {n}"); map.insert(label,n); }
                    ("countReset", Some(_)) => { map.insert(label,0); return Ok(V::Undefined); }
                    ("countReset", None) => { prefix = "[warn] "; message = format!("Count for '{label}' does not exist"); }
                    ("time", None) => { map.insert(label,now); return Ok(V::Undefined); }
                    ("time", Some(_)) => { prefix = "[warn] "; message = format!("Label '{label}' already exists for console.time()"); }
                    (_, None) => { prefix = "[warn] "; message = format!("No such label '{label}' for console.{method}()"); }
                    (_, Some(start)) => { message = format!("{label}: {} steps", now - start); if method == "timeEnd" { map.remove(&label); } else if !tail.is_empty() { message.push(' '); args = tail; } }
                }
            }
            "table" => (),
            _ => return Err(fault("type", "Unknown console method", usize::MAX, false)),
        }
        if cap == 0 { self.state.lock().unwrap().truncated = true; return Ok(V::Undefined); }
        let cap = cap.min(self.limits.allocation_limit());
        let indent = usize::try_from(groups).unwrap_or(usize::MAX).saturating_mul(2);
        let mut line = Line { engine: self, text: String::new(), cap, indent, clipped: false, error: None };
        line.raw(prefix); line.pad(); line.put(&message);
        if method == "table" && !matches!(first,V::Undefined) {
            self.console_table(&mut line, first, args.get(1), depth)?;
        } else {
            if method == "table" { args = std::slice::from_ref(first); }
            for (i,v) in args.iter().enumerate() {
                if line.clipped { break; }
                if i > 0 { line.put(" "); }
                match v { V::Undefined => line.put("undefined"), V::Str(s) => line.put(s), _ => line.json(&self.json(v,depth+1)?) }
            }
        }
        if let Some(error) = line.error { return Err(error); }
        let mut s = self.state.lock().unwrap();
        s.truncated |= line.clipped | clip(&mut line.text,self.limits.max_log_bytes.saturating_sub(s.log_bytes));
        if !line.text.is_empty() { s.log_bytes += line.text.len(); s.logs.push(line.text); }
        Ok(V::Undefined)
    }

    fn console_table(&self, line: &mut Line<'_>, value: &V, columns: Option<&V>, depth: usize) -> R<()> {
        let data = self.json(value, depth+1)?;
        let mut keys: Vec<String> = Vec::new();
        line.put("(index)");
        if let Some(V::Array(id)) = columns {
            for v in self.array_snapshot(*id)? {
                self.step(0, depth)?;
                let key = self.text(&v)?;
                line.put("\t"); line.put(&key);
                if line.clipped { return Ok(()); }
                self.reserve(std::mem::size_of::<String>())?;
                keys.try_reserve(1).map_err(|_| limit())?;
                keys.push(key);
            }
        } else {
            let mut seen = std::collections::HashSet::new();
            let mut add = |k: &str| -> R<bool> {
                self.step(0, depth)?;
                if !line.clipped && !seen.contains(k) {
                    line.put("\t"); line.put(k);
                    if line.clipped { return Ok(false); }
                    self.reserve(96usize.saturating_add(k.len().saturating_mul(2)))?;
                    keys.try_reserve(1).map_err(|_| limit())?;
                    seen.try_reserve(1).map_err(|_| limit())?;
                    seen.insert(k.to_owned()); keys.push(k.to_owned());
                }
                Ok(!line.clipped)
            };
            let values: Box<dyn Iterator<Item=&Value> + '_> = match &data {
                Value::Array(a) => Box::new(a.iter()), Value::Object(o) => Box::new(o.values()),
                v => Box::new(std::iter::once(v)),
            };
            for v in values {
                if let Value::Object(o) = v {
                    for k in o.keys() { if !add(k)? { return Ok(()); } }
                } else if !add("Value")? { return Ok(()); }
            }
        }
        let mut row = |index: &str, v: &Value| -> R<bool> {
            self.step(0, depth)?;
            line.put("\n"); line.put(index);
            for k in &keys {
                self.step(0, depth)?;
                line.put("\t"); if line.clipped { break; }
                if let Some(cell) = if v.is_object() { v.get(k) } else { (k == "Value").then_some(v) } { line.json(cell); }
            }
            Ok(!line.clipped)
        };
        match &data {
            Value::Array(a) => for (i,v) in a.iter().enumerate() { if !row(&i.to_string(),v)? { break; } },
            Value::Object(o) => for (k,v) in o { if !row(k,v)? { break; } },
            v => { row("0", v)?; }
        }
        Ok(())
    }
}