//! Element operations on aligned, flattened windows of the byte arena.
use super::*;

impl Wide {
    fn read(self, b: &[u8]) -> f64 {
        match self {
            Self::Uint16Array => u16::from_le_bytes(b.try_into().unwrap()) as f64,
            Self::Uint32Array => u32::from_le_bytes(b.try_into().unwrap()) as f64,
            Self::Int32Array => i32::from_le_bytes(b.try_into().unwrap()) as f64,
            Self::Float32Array => f32::from_le_bytes(b.try_into().unwrap()) as f64,
            Self::Float64Array => f64::from_le_bytes(b.try_into().unwrap()),
        }
    }
    pub(super) fn write(self, b: &mut [u8], n: f64) {
        let uint = || n.trunc().rem_euclid(4294967296.0) as u32;
        match self {
            Self::Uint16Array => b.copy_from_slice(&(uint() as u16).to_le_bytes()),
            Self::Uint32Array | Self::Int32Array => {
                b.copy_from_slice(&uint().to_le_bytes())
            }
            Self::Float32Array => b.copy_from_slice(
                &(if n.is_nan() { f32::NAN } else { n as f32 }).to_le_bytes(),
            ),
            Self::Float64Array => {
                b.copy_from_slice(&(if n.is_nan() { f64::NAN } else { n }).to_le_bytes())
            }
        }
    }
}

impl Heap {
    pub(super) fn wide(&self, id: usize) -> Option<Wide> {
        match self.0.get(id)? {
            Entry::WideView { kind, .. } => Some(*kind),
            _ => None,
        }
    }
    pub(in crate::runtime) fn elements(&self, id: usize) -> Option<usize> {
        Some(self.window(id)?.1.len() / self.wide(id).map_or(1, Wide::size))
    }
    pub(in crate::runtime) fn element(&self, id: usize, i: usize) -> Option<f64> {
        let data = self.raw(id)?;
        if let Some(k) = self.wide(id) {
            Some(k.read(data.chunks_exact(k.size()).nth(i)?))
        } else {
            data.get(i).copied().map(f64::from)
        }
    }
}

fn range_error() -> Fault {
    fault(
        "range",
        "Invalid typed array offset or length",
        usize::MAX,
        false,
    )
}

impl Engine {
    pub(in crate::runtime) async fn wide_set_generator(&self, id: usize, args: &[V], depth: usize) -> R<V> {
        let kind = self.state.lock().unwrap().byte_codecs.wide(id).ok_or_else(|| type_error("Incompatible typed array receiver"))?;
        let offset = args.get(1).unwrap_or(&V::Undefined);
        self.builtin_number(offset, depth)?;
        let source = self.call(V::Builtin(format!("{}.from", kind.name())), vec![args[0].clone()], depth).await?;
        self.wide_method(id, kind, "set", &[source, offset.clone()], depth)
    }

    fn wide_index(&self, v: &V, depth: usize) -> R<usize> {
        let n = integer(self.builtin_number(v, depth)?);
        if n < 0.0 || !n.is_finite() {
            Err(range_error())
        } else {
            Ok(n as usize)
        }
    }
    fn wide_owned(
        &self,
        s: &mut State,
        k: Wide,
        len: usize,
        depth: usize,
        make: impl FnOnce(&State) -> R<Vec<u8>>,
    ) -> R<V> {
        let V::ByteCodec(owner) =
            self.codec_store(s, len, depth, |s| make(s).map(Entry::Bytes))?
        else {
            unreachable!()
        };
        self.codec_store(s, 0, depth, |_| {
            Ok(Entry::WideView {
                kind: k,
                owner,
                start: 0,
                len,
            })
        })
    }
    pub(in crate::runtime) fn wide_values(
        &self,
        k: Wide,
        values: &[V],
        depth: usize,
    ) -> R<V> {
        let len = values.len().saturating_mul(k.size());
        Self::codec_size(len)?;
        self.reserve(len)?;
        let mut data = zeroed(len)?;
        for (slot, v) in data.chunks_exact_mut(k.size()).zip(values) {
            k.write(slot, self.builtin_number(v, depth)?);
        }
        self.wide_owned(&mut self.state.lock().unwrap(), k, len, depth, |_| Ok(data))
    }
    pub(super) fn wide_source(&self, v: &V, depth: usize) -> R<Vec<V>> {
        match v {
            V::Object(id) => array_callbacks::snapshot_array_like(self, *id, depth),
            V::Array(id) => self.array_snapshot(*id),
            V::Str(s) => self.characters(s, 0, depth),
            V::ByteCodec(id) => self.byte_values(*id, depth),
            V::Collection(_) | V::CollectionIterator(_) | V::SearchParams(_) => {
                self.collect_native_items(v.clone(), depth)
            }
            V::Bool(_) | V::Num(_) | V::BigInt(_) | V::ArrayBuffer(_) => Ok(Vec::new()),
            _ => Err(type_error("Expected a native iterable or array-like typed array source")),
        }
    }
    pub(super) fn wide_construct(
        &self,
        k: Wide,
        v: &V,
        offset: &V,
        length: &V,
        depth: usize,
    ) -> R<V> {
        if let V::ArrayBuffer(owner) = v {
            let start = self.wide_index(offset, depth)?;
            let explicit = if matches!(length, V::Undefined) {
                None
            } else {
                Some(
                    self.wide_index(length, depth)?
                        .checked_mul(k.size())
                        .ok_or_else(range_error)?,
                )
            };
            let mut s = self.state.lock().unwrap();
            let remaining = s
                .byte_codecs
                .bytes(*owner)
                .ok_or_else(invalid_handle)?
                .len()
                .checked_sub(start)
                .ok_or_else(range_error)?;
            let len = explicit.unwrap_or(remaining);
            if start % k.size() != 0 || len % k.size() != 0 || len > remaining {
                return Err(range_error());
            }
            return self.codec_store(&mut s, 0, depth, |_| {
                Ok(Entry::WideView {
                    kind: k,
                    owner: *owner,
                    start,
                    len,
                })
            });
        }
        if matches!(
            v,
            V::Undefined | V::Num(_) | V::Bool(_) | V::Str(_) | V::Null | V::BigInt(_)
        ) {
            let len = self.wide_index(v, depth)?.saturating_mul(k.size());
            return self.wide_owned(
                &mut self.state.lock().unwrap(),
                k,
                len,
                depth,
                |_| zeroed(len),
            );
        }
        self.wide_values(k, &self.wide_source(v, depth)?, depth)
    }
    pub(super) fn wide_join(&self, id: usize, name: &str, sep: &V, depth: usize) -> R<V> {
        let sep = if name == "toString" || matches!(sep, V::Undefined) {
            ",".into()
        } else {
            self.text(sep)?
        };
        let values = self.byte_values(id, depth)?;
        self.reserve(values.len().saturating_sub(1).saturating_mul(sep.len()))?;
        let mut out = String::new();
        for (i, v) in values.iter().enumerate() {
            if i > 0 {
                out.try_reserve(sep.len()).map_err(|_| allocation_error())?;
                out.push_str(&sep);
            }
            let text = self.text(v)?;
            self.reserve(text.len())?;
            out.try_reserve(text.len()).map_err(|_| allocation_error())?;
            out.push_str(&text);
        }
        self.string(out)
    }
    pub(super) fn wide_method(
        &self,
        id: usize,
        k: Wide,
        name: &str,
        args: &[V],
        depth: usize,
    ) -> R<V> {
        let arg = |i: usize| args.get(i).unwrap_or(&V::Undefined);
        let (owner, window) = self
            .state
            .lock()
            .unwrap()
            .byte_codecs
            .window(id)
            .ok_or_else(invalid_handle)?;
        let size = k.size();
        let len = window.len() / size;
        let index = |i| -> R<f64> { Ok(integer(self.builtin_number(arg(i), depth)?)) };
        let relative = |i, default| -> R<usize> {
            if matches!(arg(i), V::Undefined) {
                return Ok(default);
            }
            let n = index(i)?;
            Ok((if n < 0. { len as f64 + n } else { n }).clamp(0., len as f64) as usize)
        };
        self.charge_steps(&mut self.state.lock().unwrap(), 0, depth, len as u64 + 1)?;
        match name {
            "at" => {
                let n = index(0)?;
                let i = if n < 0. { len as f64 + n } else { n };
                Ok(if i >= 0. && i < len as f64 {
                    V::Num(
                        self.state
                            .lock()
                            .unwrap()
                            .byte_codecs
                            .element(id, i as usize)
                            .unwrap(),
                    )
                } else {
                    V::Undefined
                })
            }
            "slice" | "subarray" => {
                let a = relative(0, 0)? * size;
                let b = (relative(1, len)? * size).max(a);
                let mut s = self.state.lock().unwrap();
                if name == "slice" {
                    self.wide_owned(&mut s, k, b - a, depth, |s| {
                        copy_bytes(&s.byte_codecs.raw(id).unwrap()[a..b])
                    })
                } else {
                    self.codec_store(&mut s, 0, depth, |_| {
                        Ok(Entry::WideView {
                            kind: k,
                            owner,
                            start: window.start + a,
                            len: b - a,
                        })
                    })
                }
            }
            "fill" => {
                let n = self.builtin_number(arg(0), depth)?;
                let a = relative(1, 0)?;
                let b = relative(2, len)?.max(a);
                for slot in self
                    .state
                    .lock()
                    .unwrap()
                    .byte_codecs
                    .bytes_mut(id)
                    .unwrap()[a * size..b * size]
                    .chunks_exact_mut(size)
                {
                    k.write(slot, n);
                }
                Ok(V::ByteCodec(id))
            }
            "reverse" => {
                let mut s = self.state.lock().unwrap();
                let bytes = s.byte_codecs.bytes_mut(id).unwrap();
                for i in 0..len / 2 {
                    for j in 0..size {
                        bytes.swap(i * size + j, (len - 1 - i) * size + j);
                    }
                }
                Ok(V::ByteCodec(id))
            }
            "set" => {
                let offset = self.wide_index(arg(1), depth)?;
                let values = self.wide_source(arg(0), depth)?;
                if offset > len || values.len() > len - offset {
                    return Err(range_error());
                }
                let n = values.len() * size;
                self.reserve(n)?;
                let mut data = zeroed(n)?;
                for (slot, v) in data.chunks_exact_mut(size).zip(values) {
                    k.write(slot, self.builtin_number(&v, depth)?);
                }
                self.state
                    .lock()
                    .unwrap()
                    .byte_codecs
                    .bytes_mut(id)
                    .unwrap()[offset * size..offset * size + n]
                    .copy_from_slice(&data);
                Ok(V::Undefined)
            }
            "indexOf" | "lastIndexOf" | "includes" => {
                let last = name == "lastIndexOf";
                let n = if last && args.len() < 2 {
                    len as f64 - 1.
                } else {
                    index(1)?
                };
                let from = if n < 0. { len as f64 + n } else { n };
                let s = self.state.lock().unwrap();
                let mut iter = s
                    .byte_codecs
                    .raw(id)
                    .unwrap()
                    .chunks_exact(size)
                    .enumerate();
                let hit = |&(i, b): &(usize, &[u8])| {
                    let x = k.read(b);
                    (if last {
                        i as f64 <= from
                    } else {
                        i as f64 >= from
                    }) && matches!(arg(0),V::Num(y) if x==*y || name=="includes" && x.is_nan() && y.is_nan())
                };
                let found = if last {
                    iter.rfind(hit)
                } else {
                    iter.find(hit)
                };
                Ok(if name == "includes" {
                    V::Bool(found.is_some())
                } else {
                    V::Num(found.map_or(-1., |(i, _)| i as f64))
                })
            }
            _ => Err(type_error("Unsupported typed array method")),
        }
    }
}