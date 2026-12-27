use std::collections::HashMap;

pub fn parse_numstat(bytes: &[u8]) -> HashMap<String, (u32, u32)> {
    let mut out = HashMap::new();
    let mut i = 0usize;
    while i < bytes.len() {
        let start = i;
        while i < bytes.len() && bytes[i] != 0 {
            i += 1;
        }
        let record = &bytes[start..i];
        i = i.saturating_add(1);
        if record.is_empty() {
            continue;
        }
        let s = match std::str::from_utf8(record) {
            Ok(s) => s,
            Err(_) => continue,
        };
        let mut parts = s.splitn(3, '\t');
        let add = parts.next().unwrap_or("0");
        let del = parts.next().unwrap_or("0");
        let path = parts.next().unwrap_or("");
        if path.is_empty() {
            // Renamed: numstat with -z emits "<add>\t<del>\t" then two
            // separate NUL records for old and new paths.
            while i < bytes.len() && bytes[i] != 0 {
                i += 1;
            }
            i = i.saturating_add(1);
            let new_start = i;
            while i < bytes.len() && bytes[i] != 0 {
                i += 1;
            }
            let new_path = &bytes[new_start..i];
            i = i.saturating_add(1);
            let new_path = String::from_utf8_lossy(new_path).into_owned();
            let a: u32 = add.parse().unwrap_or(0);
            let d: u32 = del.parse().unwrap_or(0);
            out.insert(new_path, (a, d));
            continue;
        }
        let a: u32 = add.parse().unwrap_or(0);
        let d: u32 = del.parse().unwrap_or(0);
        out.insert(path.to_string(), (a, d));
    }
    out
}