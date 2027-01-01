use super::*;
use crate::members::{buffer_numeric, BufferNum};

fn range_error() -> Fault {
    fault(
        "range",
        "Buffer value or range is out of bounds",
        usize::MAX,
        false,
    )
}
fn index(value: Option<&V>, default: usize, max: usize) -> R<usize> {
    match value {
        None | Some(V::Undefined) => Ok(default),
        Some(V::Num(n)) if n.fract() == 0.0 && *n >= 0.0 && *n <= max as f64 => {
            Ok(*n as usize)
        }
        Some(V::Num(_)) => Err(range_error()),
        _ => Err(type_error("Buffer index must be a number")),
    }
}

impl Engine {
    fn window_len(&self, id: usize) -> R<usize> {
        self.state
            .lock()
            .unwrap()
            .byte_codecs
            .bytes(id)
            .map(<[u8]>::len)
            .ok_or_else(|| type_error("Expected Buffer or Uint8Array"))
    }

    fn bytes_arg(&self, arg: Option<&V>) -> R<(usize, usize)> {
        let Some(V::ByteCodec(id)) = arg else {
            return Err(type_error("Expected Buffer or Uint8Array"));
        };
        Ok((*id, self.window_len(*id)?))
    }

    fn snapshot_part(
        &self,
        id: usize,
        start: usize,
        end: usize,
        depth: usize,
    ) -> R<Vec<u8>> {
        self.buffer_scratch(end - start, depth)?;
        copy_bytes(&self
            .state
            .lock()
            .unwrap()
            .byte_codecs
            .bytes(id)
            .ok_or_else(invalid_handle)?[start..end])
    }

    fn compare_parts(
        &self,
        a: usize,
        ar: std::ops::Range<usize>,
        b: usize,
        br: std::ops::Range<usize>,
        depth: usize,
    ) -> R<V> {
        let mut state = self.state.lock().unwrap();
        self.charge_steps(&mut state, 0, depth, ar.len().min(br.len()) as u64 + 1)?;
        let heap = &state.byte_codecs;
        Ok(V::Num(
            heap.bytes(a).ok_or_else(invalid_handle)?[ar]
                .cmp(&heap.bytes(b).ok_or_else(invalid_handle)?[br]) as i8
                as f64,
        ))
    }

    pub(in super::super) fn buffer_collection(
        &self,
        name: &str,
        args: &[V],
        depth: usize,
    ) -> R<V> {
        if name == "Buffer.concat" {
            let Some(V::Array(list)) = args.first() else {
                return Err(type_error("Buffer.concat expects a dense byte-array list"));
            };
            Self::codec_size(self.state.lock().unwrap().arrays[*list].len())?;
            let items = self.array_snapshot(*list)?;
            self.charge_steps(
                &mut self.state.lock().unwrap(),
                0,
                depth,
                items.len() as u64 + 1,
            )?;
            let mut len = 0usize;
            for item in &items {
                len = len.saturating_add(self.bytes_arg(Some(item))?.1);
            }
            if let Some(v) = args.get(1).filter(|v| !matches!(v, V::Undefined)) {
                let n = self.builtin_number(v, depth)?;
                if n < 0.0 || n.fract() != 0.0 {
                    return Err(range_error());
                }
                len = n as usize;
            }
            self.buffer_scratch(len, depth)?;
            let mut out = scratch(len)?;
            let state = self.state.lock().unwrap();
            for item in items {
                let V::ByteCodec(id) = item else {
                    unreachable!()
                };
                let data = state.byte_codecs.bytes(id).ok_or_else(invalid_handle)?;
                out.extend_from_slice(&data[..data.len().min(len - out.len())]);
                if out.len() == len {
                    break;
                }
            }
            drop(state);
            out.resize(len, 0);
            return self.branded_bytes(out, depth);
        }
        if name == "Buffer.compare" {
            let (id, len) = self.bytes_arg(args.first())?;
            let (other, n) = self.bytes_arg(args.get(1))?;
            return self.compare_parts(id, 0..len, other, 0..n, depth);
        }
        let Some(V::ByteCodec(id)) = args.first() else { return Err(type_error("Expected a typed array")); };
        let (len, width) = {
            let state = self.state.lock().unwrap();
            let heap = &state.byte_codecs;
            (heap.elements(*id).ok_or_else(|| type_error("Expected a typed array"))?, heap.wide(*id).map_or(1, Wide::size))
        };
        let safe = 9_007_199_254_740_991usize;
        let start = if len == 0 {
            0
        } else {
            index(args.get(1), 0, safe)?.min(len)
        };
        let end = if start == len {
            len
        } else {
            start + index(args.get(2), len - start, safe)?.min(len - start)
        };
        self.buffer_scratch((end - start) * width, depth)?;
        let copy = copy_bytes(&self.state.lock().unwrap().byte_codecs.raw(*id).ok_or_else(invalid_handle)?[start * width..end * width])?;
        self.branded_bytes(copy, depth)
    }

    pub(in super::super) fn buffer_operation(
        &self,
        id: usize,
        name: &str,
        args: &[V],
        depth: usize,
    ) -> R<V> {
        let len = self.window_len(id)?;
        let first = args.first().unwrap_or(&V::Undefined);
        if let Some((write, kind, fixed, le)) = buffer_numeric(name) {
            use BufferNum::*;
            let width = if fixed != 0 {
                fixed
            } else {
                match args.get(usize::from(write) + 1) {
                    Some(V::Num(n)) if (1.0..=6.0).contains(n) && n.fract() == 0.0 => {
                        *n as usize
                    }
                    _ => return Err(range_error()),
                }
            };
            let big = if write && matches!(kind, BigSigned | BigUnsigned) {
                let V::BigInt(b) = first else {
                    return Err(type_error("Expected BigInt for 64-bit write"));
                };
                b.buffer_bits(kind == BigSigned).ok_or_else(range_error)?
            } else {
                0
            };
            let off = index(args.get(usize::from(write)), 0, len.saturating_sub(width))?;
            if width > len {
                return Err(range_error());
            }
            if write {
                let bits = if matches!(kind, BigSigned | BigUnsigned) {
                    big
                } else {
                    let n = self.builtin_number(first, depth)?;
                    match kind {
                        Float if width == 4 => (n as f32).to_bits() as u64,
                        Float => n.to_bits(),
                        _ => {
                            let bound = 1u64 << (8 * width - usize::from(kind == Signed));
                            let min = if kind == Signed { -(bound as f64) } else { 0.0 };
                            if !(min..=(bound - 1) as f64).contains(&n) {
                                return Err(range_error());
                            }
                            n as i64 as u64
                        }
                    }
                };
                let mut state = self.state.lock().unwrap();
                let dest =
                    &mut state.byte_codecs.bytes_mut(id).ok_or_else(invalid_handle)?
                        [off..off + width];
                dest.copy_from_slice(&bits.to_le_bytes()[..width]);
                if !le {
                    dest.reverse();
                }
                return Ok(V::Num((off + width) as f64));
            }
            let mut state = self.state.lock().unwrap();
            let mut raw = [0; 8];
            raw[..width].copy_from_slice(
                &state.byte_codecs.bytes(id).ok_or_else(invalid_handle)?
                    [off..off + width],
            );
            if !le {
                raw[..width].reverse();
            }
            let bits = u64::from_le_bytes(raw);
            return Ok(match kind {
                BigSigned | BigUnsigned => {
                    self.admit(&mut state, 64)?;
                    V::BigInt(bigint::Big::from_buffer(bits, kind == BigSigned))
                }
                Float if width == 4 => V::Num(f32::from_bits(bits as u32) as f64),
                Float => V::Num(f64::from_bits(bits)),
                Signed => {
                    let shift = 64 - 8 * width;
                    V::Num((((bits << shift) as i64) >> shift) as f64)
                }
                Unsigned => V::Num(bits as f64),
            });
        }
        if matches!(name, "swap16" | "swap32" | "swap64") {
            let size = match name {
                "swap16" => 2,
                "swap32" => 4,
                _ => 8,
            };
            if len % size != 0 {
                return Err(range_error());
            }
            let mut state = self.state.lock().unwrap();
            self.charge_steps(&mut state, 0, depth, len as u64 + 1)?;
            for part in state
                .byte_codecs
                .bytes_mut(id)
                .ok_or_else(invalid_handle)?
                .chunks_exact_mut(size)
            {
                part.reverse();
            }
            return Ok(V::ByteCodec(id));
        }
        if matches!(name, "compare" | "copy") {
            // The installed copy accepts the full ArrayBuffer storage as a destination,
            // although compare and the Buffer constructors do not accept that brand.
            let (target, n) = match (name, first) {
                ("copy", V::ArrayBuffer(owner)) => (*owner, self.window_len(*owner)?),
                _ => self.bytes_arg(Some(first))?,
            };
            if name == "compare" {
                let ts = index(args.get(1), 0, n)?;
                let te = index(args.get(2), n, n)?;
                let ss = index(args.get(3), 0, len)?;
                let se = index(args.get(4), len, len)?;
                return self.compare_parts(
                    id,
                    ss.min(se)..se,
                    target,
                    ts.min(te)..te,
                    depth,
                );
            }
            let ts = index(args.get(1), 0, usize::MAX >> 12)?;
            let ss = index(args.get(2), 0, len)?;
            let se = index(args.get(3), len, usize::MAX >> 12)?.min(len);
            let count = n.saturating_sub(ts).min(se.saturating_sub(ss));
            if count != 0 {
                let snapshot = self.snapshot_part(id, ss, ss + count, depth)?;
                self.state
                    .lock()
                    .unwrap()
                    .byte_codecs
                    .bytes_mut(target)
                    .ok_or_else(invalid_handle)?[ts..ts + count]
                    .copy_from_slice(&snapshot);
            }
            return Ok(V::Num(count as f64));
        }
        if matches!(name, "fill" | "write") {
            let write = name == "write";
            if write && !matches!(first, V::Str(_)) {
                return Err(type_error("Buffer.write requires text"));
            }
            let (off, end, enc) = match (args.get(1), args.get(2)) {
                (e @ Some(V::Str(_)), _) => (None, None, e),
                (o, e @ Some(V::Str(_))) => (o, None, e),
                (o, l) => (o, l, args.get(3)),
            };
            let off = index(off, 0, len)?;
            let end = if write {
                off + index(end, len - off, len)?.min(len - off)
            } else {
                index(end, len, len)?
            };
            let enc = if matches!(first, V::Str(_)) {
                encoding(enc)?
            } else {
                "utf8"
            };
            if !write && off >= end {
                return Ok(V::ByteCodec(id));
            }
            let pattern = match first {
                V::Str(s) => self.buffer_encode(s, enc, depth)?,
                V::ByteCodec(src) => {
                    self.snapshot_part(*src, 0, self.window_len(*src)?, depth)?
                }
                other => vec![wrap_byte(self.builtin_number(other, depth)?)],
            };
            let mut state = self.state.lock().unwrap();
            self.charge_steps(&mut state, 0, depth, (end - off) as u64 + 1)?;
            let dest = &mut state.byte_codecs.bytes_mut(id).ok_or_else(invalid_handle)?
                [off..end];
            if write {
                let mut n = dest.len().min(pattern.len());
                if matches!(enc, "utf8" | "utf-8") {
                    let V::Str(s) = first else { unreachable!() };
                    while !s.is_char_boundary(n) {
                        n -= 1;
                    }
                }
                dest[..n].copy_from_slice(&pattern[..n]);
                return Ok(V::Num(n as f64));
            }
            if pattern.is_empty() {
                dest.fill(0)
            } else {
                for chunk in dest.chunks_mut(pattern.len()) {
                    chunk.copy_from_slice(&pattern[..chunk.len()]);
                }
            }
            return Ok(V::ByteCodec(id));
        }
        let reverse = name == "lastIndexOf";
        let (off, enc) = match args.get(1) {
            e @ Some(V::Str(_)) => (None, e),
            o => (o, args.get(2)),
        };
        let needle = match first {
            V::Str(s) => self.buffer_encode(s, encoding(enc)?, depth)?,
            V::Num(n) => vec![wrap_byte(*n)],
            V::ByteCodec(src) => {
                self.snapshot_part(*src, 0, self.window_len(*src)?, depth)?
            }
            _ => {
                return Err(type_error(
                    "Expected text, numeric byte, Buffer or Uint8Array search value",
                ))
            }
        };
        let default = if reverse { len as f64 } else { 0.0 };
        let from = match off {
            None | Some(V::Undefined) => default,
            Some(v) => {
                let n = self.builtin_number(v, depth)?.trunc();
                if n.is_nan() {
                    default
                } else if n < 0.0 {
                    (len as f64 + n).max(if reverse { -1.0 } else { 0.0 })
                } else {
                    n
                }
            }
        };
        let found = if needle.is_empty() {
            from.min(len as f64)
        } else if from < 0.0 || needle.len() > len {
            -1.0
        } else {
            let last = len - needle.len();
            let start = from as usize;
            let (lo, hi) = if reverse {
                (0, start.min(last) + 1)
            } else {
                (start.min(last + 1), last + 1)
            };
            let mut state = self.state.lock().unwrap();
            // Account for worst-case repeated prefix comparisons before scanning.
            self.charge_steps(
                &mut state,
                0,
                depth,
                ((hi - lo) as u64).saturating_mul(needle.len() as u64).saturating_add(1),
            )?;
            let hay = state.byte_codecs.bytes(id).ok_or_else(invalid_handle)?;
            let same = |i: &usize| hay[*i..*i + needle.len()] == needle;
            (if reverse {
                (lo..hi).rev().find(same)
            } else {
                (lo..hi).find(same)
            })
            .map_or(-1.0, |i| i as f64)
        };
        Ok(if name == "includes" {
            V::Bool(found >= 0.0)
        } else {
            V::Num(found)
        })
    }
}