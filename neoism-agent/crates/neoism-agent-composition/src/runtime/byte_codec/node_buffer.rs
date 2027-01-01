//! Node Buffer operations on VM-owned storage only. BufferView is a brand on
//! the window, not on its backing ArrayBuffer or other views of that allocation.
use super::*;
mod operations;

fn encoding(arg: Option<&V>) -> R<&'static str> {
    if matches!(arg, None | Some(V::Undefined)) { Ok("utf8") }
    else { buffer_encoding(arg).ok_or_else(|| type_error("Unknown Buffer encoding")) }
}

impl Engine {
    fn buffer_scratch(&self, len: usize, depth: usize) -> R<()> {
        Self::codec_size(len)?;
        let mut state = self.state.lock().unwrap();
        self.charge_steps(&mut state, usize::MAX, depth, len as u64 + 1)?;
        self.admit(&mut state, len)
    }

    fn buffer_encode(&self, s: &str, enc: &str, depth: usize) -> R<Vec<u8>> {
        self.charge_steps(&mut self.state.lock().unwrap(), usize::MAX, depth, s.len() as u64 + 1)?;
        let cap = match enc {
            "ucs2" | "ucs-2" | "utf16le" | "utf-16le" => s.encode_utf16().count() * 2,
            "ascii" | "latin1" | "binary" => s.encode_utf16().count(),
            "hex" => s.len() / 2,
            "base64" | "base64url" => decoded_len(s.len()),
            _ => s.len(),
        };
        self.buffer_scratch(cap, depth)?;
        let mut out = scratch(cap)?;
        match enc {
            "hex" => for pair in s.as_bytes().chunks_exact(2) {
                let (Some(a), Some(b)) = ((pair[0] as char).to_digit(16), (pair[1] as char).to_digit(16)) else { break };
                out.push((a * 16 + b) as u8);
            },
            "base64" | "base64url" => {
                let (mut acc, mut bits) = (0u32, 0);
                for c in s.chars() {
                    let n = match c {
                        'A'..='Z' => c as u32 - 65, 'a'..='z' => c as u32 - 97 + 26,
                        '0'..='9' => c as u32 - 48 + 52, '+' | '-' => 62, '/' | '_' => 63,
                        c if c.is_whitespace() => continue, _ => break,
                    };
                    acc = (acc << 6) | n; bits += 6;
                    if bits >= 8 { bits -= 8; out.push((acc >> bits) as u8); }
                }
            }
            "ascii" | "binary" | "latin1" => out.extend(s.encode_utf16().map(|u| u as u8)),
            "ucs2" | "ucs-2" | "utf16le" | "utf-16le" => out.extend(s.encode_utf16().flat_map(u16::to_le_bytes)),
            _ => out.extend_from_slice(s.as_bytes()),
        }
        Ok(out)
    }

    pub(super) fn make_node_buffer(&self, name: &str, args: &[V], depth: usize) -> R<V> {
        let first = args.first().unwrap_or(&V::Undefined);
        let values = |items: &[V]| -> R<Vec<u8>> {
            self.buffer_scratch(items.len(), depth)?;
            let mut out = scratch(items.len())?;
            for v in items { out.push(wrap_byte(self.builtin_number(v, depth)?)); }
            Ok(out)
        };
        let copy = |id: usize| -> R<Vec<u8>> {
            let mut state = self.state.lock().unwrap();
            let len = state.byte_codecs.bytes(id).ok_or_else(|| type_error("Expected Buffer or Uint8Array"))?.len();
            self.admit(&mut state, len)?;
            self.charge_steps(&mut state, usize::MAX, depth, len as u64 + 1)?;
            copy_bytes(state.byte_codecs.bytes(id).ok_or_else(invalid_handle)?)
        };
        let data = match name {
            "Buffer.of" => values(args)?,
            "Buffer.from" => match first {
                V::Str(s) => self.buffer_encode(s, encoding(args.get(1))?, depth)?,
                V::ByteCodec(id) => copy(*id)?,
                V::Array(id) => {
                    Self::codec_size(self.state.lock().unwrap().arrays[*id].len())?;
                    values(&self.array_snapshot(*id)?)?
                }
                V::Object(id) => {
                    let fields = self.object_snapshot(*id)?;
                    let tagged = matches!(fields.get("type"), Some(V::Str(tag)) if tag.as_str() == "Buffer");
                    if let Some(V::Array(items)) = fields.get("data").filter(|_| tagged) {
                        Self::codec_size(self.state.lock().unwrap().arrays[*items].len())?;
                        values(&self.array_snapshot(*items)?)?
                    } else {
                        let Some(V::Num(n)) = fields.get("length") else { return Err(type_error("Expected Buffer data or numeric length")) };
                        let len = *n as usize;
                        self.buffer_scratch(len,depth)?;
                        let mut data = scratch(len)?;
                        for i in 0..len { data.push(wrap_byte(self.builtin_number(fields.get(&i.to_string()).unwrap_or(&V::Undefined),depth)?)); }
                        data
                    }
                }
                _ => return Err(type_error("Buffer.from expects primitive text, dense array, or native bytes")),
            },
            _ => {
                let n = self.builtin_number(first, depth)?;
                if !n.is_finite() || n < 0.0 || n.fract() != 0.0 { return Err(fault("range", "Invalid Buffer size", usize::MAX, false)); }
                let len = n as usize;
                self.buffer_scratch(len, depth)?;
                let mut out = zeroed(len)?;
                if name == "Buffer.alloc" {
                    match args.get(1) {
                        None | Some(V::Undefined) => (),
                        Some(v @ (V::Str(_) | V::ByteCodec(_))) => {
                            let pattern = match v {
                                V::Str(s) => self.buffer_encode(s, encoding(args.get(2))?, depth)?,
                                V::ByteCodec(id) => copy(*id)?, _ => unreachable!(),
                            };
                            if !pattern.is_empty() { for chunk in out.chunks_mut(pattern.len()) { chunk.copy_from_slice(&pattern[..chunk.len()]); } }
                        }
                        Some(v) => out.fill(wrap_byte(self.builtin_number(v, depth)?)),
                    }
                }
                out
            }
        };
        self.branded_bytes(data, depth)
    }

    fn branded_bytes(&self, data: Vec<u8>, depth: usize) -> R<V> {
        let len = data.len();
        let mut state = self.state.lock().unwrap();
        let V::ByteCodec(owner) = self.codec_store(&mut state, len, depth, |_| Ok(Entry::Bytes(data)))? else { unreachable!() };
        self.codec_store(&mut state, 0, depth, |_| Ok(Entry::BufferView { owner, start: 0, len }))
    }

    pub(super) fn node_buffer_string(&self, id: usize, args: &[V], depth: usize) -> R<V> {
        use std::fmt::Write;
        let enc = encoding(args.first())?;
        let index = |arg: Option<&V>, default| match arg {
            None | Some(V::Undefined) => Ok(default),
            Some(v) => self.builtin_number(v, depth).map(|n| n as usize),
        };
        let start = index(args.get(1), 0)?;
        let end = index(args.get(2), usize::MAX)?;
        let mut state = self.state.lock().unwrap();
        let len = state.byte_codecs.bytes(id).ok_or_else(invalid_handle)?.len();
        let start = start.min(len);
        let end = end.min(len).max(start);
        let cap = (end - start).checked_mul(3).ok_or_else(allocation_error)?;
        self.admit(&mut state, cap + 32)?;
        self.charge_steps(&mut state, usize::MAX, depth, cap as u64 + 1)?;
        let data = &state.byte_codecs.bytes(id).ok_or_else(invalid_handle)?[start..end];
        let out = match enc {
            "base64" => encode_base64(&base64::engine::general_purpose::STANDARD, data)?,
            "base64url" => encode_base64(&base64::engine::general_purpose::URL_SAFE_NO_PAD, data)?,
            _ => {
                let mut text = scratch_text(cap)?;
                match enc {
                    "hex" => for b in data { write!(text, "{b:02x}").unwrap(); },
                    "ascii" => text.extend(data.iter().map(|b| (b & 0x7f) as char)),
                    "latin1" | "binary" => text.extend(data.iter().map(|&b| b as char)),
                    "ucs2" | "ucs-2" | "utf16le" | "utf-16le" => {
                        for c in char::decode_utf16(data.chunks_exact(2).map(|p| u16::from_le_bytes([p[0],p[1]]))) {
                            text.push(c.map_err(|_| type_error("Lone UTF-16 surrogates cannot be represented"))?);
                        }
                    }
                    _ => for chunk in data.utf8_chunks() {
                        text.push_str(chunk.valid()); if !chunk.invalid().is_empty() { text.push('\u{fffd}'); }
                    },
                }
                text
            }
        };
        Ok(V::Str(Arc::new(out)))
    }
}