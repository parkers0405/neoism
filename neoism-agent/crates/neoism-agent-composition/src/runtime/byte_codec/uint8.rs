//! Fixed-size writes operate on the receiver's window, not the entire owner.
use super::*;

impl Engine {
    pub(in crate::runtime) fn uint8_iteration(&self, id: usize, name: &str, callback: Option<&V>) -> bool {
        (crate::members::uint8_walk(name) || name == "sort" && !matches!(callback,None|Some(V::Undefined))) && self.state.lock().unwrap().byte_codecs.is_uint8(id)
    }
    pub(super) fn uint8_bulk(&self, id: usize, name: &str, args: &[V], depth: usize) -> R<V> {
        let arg = |i| args.get(i).unwrap_or(&V::Undefined);
        let len = {
            let mut s = self.state.lock().unwrap();
            let len = s.byte_codecs.bytes(id).ok_or_else(invalid_handle)?.len();
            let passes = if name == "sort" { usize::BITS - len.leading_zeros() } else { 1 };
            self.charge_steps(&mut s, 0, depth, len as u64 * u64::from(passes) + 1)?;
            len
        };
        let relative = |i, default| -> R<usize> {
            if matches!(arg(i), V::Undefined) { return Ok(default); }
            let n = integer(self.builtin_number(arg(i), depth)?);
            Ok((if n < 0.0 { len as f64 + n } else { n }).clamp(0.0, len as f64) as usize)
        };
        match name {
            "set" => {
                let offset = integer(self.builtin_number(arg(1), depth)?);
                let values = self.wide_source(arg(0), depth)?;
                self.reserve(values.len())?;
                let data = values.iter().map(|v| self.builtin_number(v, depth).map(wrap_byte)).collect::<R<Vec<_>>>()?;
                if offset < 0.0 || offset + data.len() as f64 > len as f64 { return Err(fault("range", "Source does not fit Uint8Array", usize::MAX, false)); }
                let start = offset as usize;
                self.state.lock().unwrap().byte_codecs.bytes_mut(id).ok_or_else(invalid_handle)?[start..start+data.len()].copy_from_slice(&data);
                return Ok(V::Undefined);
            }
            "fill" => {
                let value = wrap_byte(self.builtin_number(arg(0), depth)?);
                let start = relative(1, 0)?;
                let end = relative(2, len)?.max(start);
                self.state.lock().unwrap().byte_codecs.bytes_mut(id).ok_or_else(invalid_handle)?[start..end].fill(value);
            }
            "copyWithin" => {
                let target = relative(0, 0)?;
                let start = relative(1, 0)?;
                let count = relative(2, len)?.saturating_sub(start).min(len-target);
                self.state.lock().unwrap().byte_codecs.bytes_mut(id).ok_or_else(invalid_handle)?.copy_within(start..start+count, target);
            }
            "reverse" => self.state.lock().unwrap().byte_codecs.bytes_mut(id).ok_or_else(invalid_handle)?.reverse(),
            "sort" => self.state.lock().unwrap().byte_codecs.bytes_mut(id).ok_or_else(invalid_handle)?.sort_unstable(),
            "setFromHex" | "setFromBase64" => {
                let V::Str(text) = arg(0) else { return Err(type_error("Expected encoded text")); };
                if text.len() > MAX_ENCODED_BYTES { return Err(fault("limit", "Encoded byte input exceeds limit", usize::MAX, true)); }
                let mut s = self.state.lock().unwrap();
                self.charge_steps(&mut s, 0, depth, text.len() as u64)?;
                let counts = if name == "setFromHex" {
                    decode_hex(text, s.byte_codecs.bytes_mut(id).ok_or_else(invalid_handle)?)
                } else {
                    let options = base64_options(&s, args.get(1))?;
                    let alphabet = base64_alphabet(options)?.as_str().as_bytes();
                    let mode = match options.and_then(|o| o.get("lastChunkHandling")) {
                        None | Some(V::Undefined) => "loose",
                        Some(V::Str(m)) if m.as_str() == "loose" => "loose",
                        Some(V::Str(m)) if m.as_str() == "strict" => "strict",
                        Some(V::Str(m)) if m.as_str() == "stop-before-partial" => "stop-before-partial",
                        _ => return Err(type_error("Invalid lastChunkHandling")),
                    };
                    decode_base64(text, s.byte_codecs.bytes_mut(id).ok_or_else(invalid_handle)?, alphabet, mode)
                };
                drop(s);
                let (read,written) = counts.ok_or_else(|| fault("syntax", format!("Invalid input to {name}"), usize::MAX, false))?;
                return self.object(BTreeMap::from([("read".into(), V::Num(read as f64)), ("written".into(), V::Num(written as f64))]));
            }
            _ => return Err(type_error("Unknown Uint8Array operation")),
        }
        Ok(V::ByteCodec(id))
    }

    pub(in crate::runtime) fn commit_byte_sort(&self, id: usize, items: &[V]) -> R<V> {
        let mut state = self.state.lock().unwrap();
        let bytes = state.byte_codecs.bytes_mut(id).ok_or_else(invalid_handle)?;
        if bytes.len() != items.len() { return Err(invalid_handle()); }
        for (dst,v) in bytes.iter_mut().zip(items) { *dst = to_byte(v)?; }
        Ok(V::ByteCodec(id))
    }
}

fn decode_hex(text: &str, out: &mut [u8]) -> Option<(usize,usize)> {
    if text.encode_utf16().count() % 2 != 0 { return None; }
    let mut written = 0;
    for (slot, pair) in out.iter_mut().zip(text.as_bytes().chunks_exact(2)) {
        *slot = (char::from(pair[0]).to_digit(16)? * 16 + char::from(pair[1]).to_digit(16)?) as u8;
        written += 1;
    }
    Some((written*2,written))
}

// Only complete quanta commit. Read counts include intervening whitespace, but
// not an unconsumed partial group or trailing whitespace after filling the view.
fn decode_base64(text: &str, out: &mut [u8], alphabet: &[u8], mode: &str) -> Option<(usize,usize)> {
    let mut chars = text.bytes().enumerate().filter(|(_,b)| !matches!(b, 9|10|12|13|32));
    let (mut read,mut written) = (0,0);
    while written < out.len() {
        let (mut bits,mut n) = (0u32,0usize);
        loop {
            match chars.next() {
                Some((_, b'=')) => {
                    if n < 2 { return None; }
                    if n == 2 { match chars.next() {
                        Some((_, b'=')) => (), None if mode == "stop-before-partial" => return Some((read,written)), _ => return None,
                    } }
                    if chars.next().is_some() || mode == "strict" && bits & ((1 << (6*n % 8))-1) != 0 { return None; }
                    read = text.len(); break;
                }
                None if n == 0 => return Some((text.len(),written)),
                None if mode == "stop-before-partial" => return Some((read,written)),
                None if mode == "loose" && n >= 2 => { read = text.len(); break; }
                None => return None,
                Some((pos,b)) => {
                    let digit = alphabet.iter().position(|&x| x == b)?;
                    if n > out.len()-written { return Some((read,written)); }
                    bits = bits << 6 | digit as u32;
                    n += 1;
                    if n == 4 { read = pos+1; break; }
                }
            }
        }
        let group = (bits << (6*(4-n))).to_be_bytes();
        out[written..written+n-1].copy_from_slice(&group[1..n]);
        written += n-1;
        if n < 4 { break; }
    }
    Some((read,written))
}