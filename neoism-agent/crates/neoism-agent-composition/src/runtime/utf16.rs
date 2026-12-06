use super::*;

pub(super) fn saved<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Arc<Vec<u16>>, D::Error> {
    let units = Vec::<u16>::deserialize(d)?;
    if char::decode_utf16(units.iter().copied()).all(|c| c.is_ok()) {
        return Err(serde::de::Error::custom("well-formed strings require Str"));
    }
    Ok(Arc::new(units))
}

pub(super) fn unrepresentable() -> Fault {
    fault("type", "String contains an unpaired UTF-16 surrogate at a Unicode scalar boundary", usize::MAX, false)
}

impl V {
    pub(super) fn units(&self) -> Option<Box<dyn Iterator<Item = u16> + '_>> {
        match self {
            V::Str(s) => Some(Box::new(s.encode_utf16())),
            V::Str16(s) => Some(Box::new(s.iter().copied())),
            _ => None,
        }
    }

    pub(super) fn unit_len(&self) -> usize {
        match self { V::Str(s) => s.encode_utf16().count(), V::Str16(s) => s.len(), _ => unreachable!() }
    }
}

impl Engine {
    pub(super) fn unit_string(&self, units: impl Iterator<Item = u16>, len: usize) -> R<V> {
        self.reserve(len.saturating_mul(5).saturating_add(32))?;
        let mut data = Vec::with_capacity(len);
        data.extend(units);
        Ok(match String::from_utf16(&data) {
            Ok(text) => V::Str(Arc::new(text)),
            Err(_) => V::Str16(Arc::new(data)),
        })
    }

    pub(super) fn unit_method(&self, s: &V, name: &str, args: &[V], depth: usize) -> R<V> {
        let len = s.unit_len();
        self.charge_steps(&mut self.state.lock().unwrap(), 0, depth, len as u64 + 1)?;
        let integer = |v: &V| -> R<f64> { let n = self.builtin_number(v, depth)?; Ok(if n.is_nan() { 0.0 } else { n.trunc() }) };
        let n = integer(args.first().unwrap_or(&V::Undefined))?;
        let relative = |n: f64| if n < 0.0 { (len as f64 + n).max(0.0) as usize } else { (n as usize).min(len) };
        if matches!(name, "slice" | "substr" | "substring") {
            let mut start = if name == "substring" { (n as usize).min(len) } else { relative(n) };
            let mut end = match args.get(1) {
                Some(v) if !matches!(v, V::Undefined) => { let n = integer(v)?; match name { "substring" => (n as usize).min(len), "substr" => start + (n as usize).min(len-start), _ => relative(n) } },
                _ => len,
            };
            if name == "substring" && start > end { std::mem::swap(&mut start, &mut end); }
            let count = end.saturating_sub(start);
            return self.unit_string(s.units().unwrap().skip(start).take(count), count);
        }
        let n = if name == "at" && n < 0.0 { len as f64 + n } else { n };
        if n < 0.0 || n >= len as f64 {
            return match name { "charAt" => self.string(String::new()), "charCodeAt" => Ok(V::Num(f64::NAN)), _ => Ok(V::Undefined) };
        }
        let mut units = s.units().unwrap().skip(n as usize);
        let unit = units.next().unwrap();
        if matches!(name, "at" | "charAt") { return self.unit_string([unit].into_iter(), 1); }
        let point = if name == "codePointAt" && (0xd800..=0xdbff).contains(&unit) {
            units.next().filter(|u| (0xdc00..=0xdfff).contains(u)).map(|low| 0x10000 + ((u32::from(unit)-0xd800)<<10) + u32::from(low)-0xdc00)
        } else { None };
        Ok(V::Num(f64::from(point.unwrap_or(u32::from(unit)))))
    }
}