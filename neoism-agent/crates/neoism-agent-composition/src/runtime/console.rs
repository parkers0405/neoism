//! Captured diagnostics only. The timer clock is VM fuel, never host time.
use super::*;

const LABELS: usize = 64;
const LABEL_BYTES: usize = 128;
const GROUPS: u8 = 32;
const ROWS: usize = 128;
const COLUMNS: usize = 32;

#[derive(Default, Clone, Serialize, Deserialize)]
pub(super) struct Local {
    groups: u8,
    counts: BTreeMap<String, u64>,
    timers: BTreeMap<String, u64>,
}

impl Local {
    pub(super) fn empty(&self) -> bool {
        self.groups == 0 && self.counts.is_empty() && self.timers.is_empty()
    }
    pub(super) fn valid(&self, steps: u64, allocated: usize) -> bool {
        self.groups <= GROUPS && [&self.counts, &self.timers].iter().all(|m| {
            m.len() <= LABELS && m.iter().all(|(k, v)| k.len() <= LABEL_BYTES && *v <= steps)
        }) && self.counts.keys().chain(self.timers.keys()).map(|k| 96 + k.len()).sum::<usize>() <= allocated
    }
}

fn limit() -> Fault { fault("limit", "Console state or table limit exceeded", usize::MAX, false) }

// Stream indentation as well as payload into the same UTF-8 byte budget.
struct Line { text: String, indent: String, cap: usize, clipped: bool }
impl Line {
    fn raw(&mut self, s: &str) {
        if self.clipped { return; }
        let mut n = s.len().min(self.cap - self.text.len());
        while !s.is_char_boundary(n) { n -= 1; }
        self.text.push_str(&s[..n]);
        self.clipped |= n < s.len();
    }
    fn put(&mut self, s: &str) {
        if self.indent.is_empty() { self.raw(s); return; }
        for part in s.split_inclusive(['\r','\n','\u{2028}','\u{2029}']) {
            self.raw(part);
            if self.clipped { break; }
            if part.ends_with(['\r','\n','\u{2028}','\u{2029}']) { self.pad(); }
        }
    }
    fn pad(&mut self) {
        let n = self.indent.len().min(self.cap - self.text.len());
        self.text.push_str(&self.indent[..n]); self.clipped |= n < self.indent.len();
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
                if s.console.groups == GROUPS { return Err(limit()); }
                s.console.groups += 1;
                if args.is_empty() { return Ok(V::Undefined); }
            }
            "count" | "countReset" | "time" | "timeLog" | "timeEnd" => {
                if matches!(first, V::Str(v) if v.len() > LABEL_BYTES) { return Err(limit()); }
                let label = if matches!(first,V::Undefined) { "default".into() } else { first.text()? };
                if label.len() > LABEL_BYTES { return Err(limit()); }
                let tail = args.get(1..).unwrap_or_default(); args = &[];
                let mut s = self.state.lock().unwrap(); let now = s.steps;
                let new_label = match method { "count" => !s.console.counts.contains_key(&label) && s.console.counts.len() < LABELS, "time" => !s.console.timers.contains_key(&label) && s.console.timers.len() < LABELS, _ => false };
                if new_label { self.admit(&mut s, 96 + label.len())?; }
                let map = if method.starts_with("count") { &mut s.console.counts } else { &mut s.console.timers };
                match (method, map.get(&label).copied()) {
                    ("count" | "time", None) if map.len() == LABELS => return Err(limit()),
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
        self.reserve(cap.saturating_mul(3))?;
        let mut line = Line { text: String::new(), cap, indent: "  ".repeat(groups.into()), clipped: false };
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
        let mut s = self.state.lock().unwrap();
        s.truncated |= line.clipped | clip(&mut line.text,self.limits.max_log_bytes.saturating_sub(s.log_bytes));
        if !line.text.is_empty() { s.log_bytes += line.text.len(); s.logs.push(line.text); }
        Ok(V::Undefined)
    }

    fn console_table(&self, line: &mut Line, value: &V, columns: Option<&V>, depth: usize) -> R<()> {
        let data = self.json(value, depth+1)?;
        let rows: Vec<(_,_)> = match &data {
            Value::Array(a) if a.len() <= ROWS => a.iter().enumerate().map(|(i,v)|(i.to_string(),v)).collect(),
            Value::Object(o) if o.len() <= ROWS => o.iter().map(|(k,v)|(k.clone(),v)).collect(),
            Value::Array(_) | Value::Object(_) => return Err(limit()),
            v => vec![("0".into(),v)],
        };
        let mut keys = Vec::new();
        if let Some(V::Array(id)) = columns {
            let s = self.state.lock().unwrap(); let a = &s.arrays[*id];
            if a.len() > COLUMNS { return Err(limit()); }
            for v in a {
                if matches!(v,V::Str(s) if s.len() > LABEL_BYTES) { return Err(limit()); }
                keys.push(v.text()?);
            }
        } else {
            let mut add = |k: &str| -> R<()> {
                if k.len() > LABEL_BYTES { return Err(limit()); }
                if !keys.iter().any(|s| s == k) { if keys.len() == COLUMNS { return Err(limit()); } keys.push(k.to_owned()); } Ok(())
            };
            for (_,v) in &rows { if let Value::Object(o) = v { for k in o.keys() { add(k)?; } } else { add("Value")?; } }
        }
        line.put("(index)"); for k in &keys { line.put("\t"); line.put(k); }
        for (index,v) in rows {
            if line.clipped { break; } line.put("\n"); line.put(&index);
            for k in &keys { line.put("\t"); if let Some(cell) = if v.is_object() { v.get(k) } else { (k == "Value").then_some(v) } { line.json(cell); } }
        }
        Ok(())
    }
}