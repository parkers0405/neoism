//! UTF-8 codecs and owned bytes. All values are arena
//! handles so aliases, saved methods, and collection keys share an identity.
use super::*;
use base64::{alphabet, engine::{general_purpose::{GeneralPurpose, GeneralPurposeConfig}, DecodePaddingMode}, Engine as _};
use std::cell::RefCell;
use std::collections::BTreeSet;
mod node_buffer;
mod uint8;
mod wide;
use crate::members::Wide;

const SLOT_BYTES: usize = 64;

// PsychoScript 0.22 stdlib/typed-array and stdlib/buffer apply runtime's
// MAX_ARRAY_LENGTH to backing bytes, not encoded strings or scratch space.
pub(super) const MAX_ARRAY_LENGTH: usize = 10_000_000;

fn allocation_error() -> Fault {
    fault("limit", "Byte codec allocation failed", usize::MAX, true)
}

// Call only after charging the shared budget for the requested storage.
fn scratch<T>(len: usize) -> R<Vec<T>> {
    let mut out = Vec::new();
    out.try_reserve_exact(len).map_err(|_| allocation_error())?;
    Ok(out)
}

fn zeroed(len: usize) -> R<Vec<u8>> {
    let mut out = scratch(len)?;
    out.resize(len, 0);
    Ok(out)
}

fn copy_bytes(bytes: &[u8]) -> R<Vec<u8>> {
    let mut out = scratch(bytes.len())?;
    out.extend_from_slice(bytes);
    Ok(out)
}

fn scratch_text(cap: usize) -> R<String> {
    let mut text = String::new();
    text.try_reserve_exact(cap).map_err(|_| allocation_error())?;
    Ok(text)
}

fn decoded_len(digits: usize) -> usize {
    digits - digits.div_ceil(4)
}

fn encode_base64(codec: &GeneralPurpose, data: &[u8]) -> R<String> {
    let mut out = zeroed(data.len().div_ceil(3) * 4)?;
    let written = codec.encode_slice(data, &mut out).map_err(|_| allocation_error())?;
    out.truncate(written);
    String::from_utf8(out).map_err(|_| allocation_error())
}

#[derive(Serialize, Deserialize)]
enum Entry {
    Encoder,
    Decoder { fatal: bool, ignore_bom: bool },
    DecoderStream { fatal: bool, ignore_bom: bool, seen: bool, pending: Vec<u8> },
    Bytes(Vec<u8>),
    // Always flattened to an earlier owned Bytes entry, never another view.
    View { owner: usize, start: usize, len: usize },
    BufferView { owner: usize, start: usize, len: usize },
    WideView { kind: Wide, owner: usize, start: usize, len: usize },
}

#[derive(Default, Serialize, Deserialize)]
#[serde(transparent)]
pub(super) struct Heap(Vec<Entry>);
impl Heap {
    pub(super) fn is_uint8(&self, id: usize) -> bool {
        matches!(self.0.get(id), Some(Entry::Bytes(_) | Entry::View { .. }))
    }
    pub(super) fn integrity_id(&self, id: usize, buffer: bool) -> bool {
        self.0.get(id).is_some_and(|entry| !buffer || matches!(entry, Entry::Bytes(_)))
    }
}

impl Entry {
    fn has_method(&self, name: &str) -> bool {
        if matches!(self, Self::Bytes(_) | Self::View { .. }) && (crate::members::uint8_bulk(name) || crate::members::uint8_walk(name)) { return true; }
        if matches!(self, Self::WideView { .. }) { return Wide::method(name); }
        if matches!(self, Self::BufferView { .. }) {
            if crate::members::buffer_extra(name) { return true; }
            return matches!(name, "at" | "slice" | "subarray" | "keys" | "values" | "entries" | "join" | "toString" | "toHex" | "toBase64" | "equals" | "toJSON" | "toSorted" | "with" | "toReversed");
        }
        matches!((self, name), (Self::Encoder, "encode" | "encodeInto") | (Self::Decoder { .. } | Self::DecoderStream { .. }, "decode") | (Self::Bytes(_) | Self::View { .. }, "at" | "slice" | "subarray" | "toReversed" | "toSorted" | "with" | "includes" | "indexOf" | "lastIndexOf" | "keys" | "values" | "entries" | "join" | "toString" | "toHex" | "toBase64"))
    }
}

impl Heap {
    pub(super) fn is_empty(&self) -> bool { self.0.is_empty() }

    fn window(&self, id: usize) -> Option<(usize, std::ops::Range<usize>)> {
        match self.0.get(id)? {
            Entry::Bytes(bytes) => Some((id, 0..bytes.len())),
            Entry::WideView { kind, start, len, .. } if start % kind.size() != 0 || len % kind.size() != 0 => None,
            Entry::View { owner, start, len } | Entry::WideView {owner, start, len, ..} | Entry::BufferView { owner, start, len } if *owner < id => {
                let Entry::Bytes(bytes) = self.0.get(*owner)? else { return None };
                let end = start.checked_add(*len)?;
                (end <= bytes.len()).then_some((*owner, *start..end))
            }
            _ => None,
        }
    }

    pub(super) fn bytes(&self, id: usize) -> Option<&[u8]> {
        if self.wide(id).is_some() { return None; }
        self.raw(id)
    }

    fn raw(&self, id: usize) -> Option<&[u8]> {
        let (owner, range) = self.window(id)?;
        let Entry::Bytes(bytes) = &self.0[owner] else { unreachable!() };
        Some(&bytes[range])
    }

    fn bytes_mut(&mut self, id: usize) -> Option<&mut [u8]> {
        let (owner, range) = self.window(id)?;
        let Entry::Bytes(bytes) = &mut self.0[owner] else { unreachable!() };
        Some(&mut bytes[range])
    }
}

// Record only typed VM handles, wherever decoded (including frames, jobs, and
// throws). Host JSON that happens to contain a ByteCodec key is not a handle.
#[derive(Default)]
pub(super) struct SavedLinks {
    highest: Option<usize>,
    uint8: BTreeSet<usize>,
    bytes: BTreeSet<usize>,
    buffers: BTreeSet<usize>,
    methods: BTreeSet<(usize, String)>,
}

thread_local! {
    static SAVED_LINKS: RefCell<Option<SavedLinks>> = const { RefCell::new(None) };
}

pub(super) fn track_saved_links<T>(decode: impl FnOnce() -> T) -> (T, SavedLinks) {
    struct Restore(Option<SavedLinks>);
    impl Drop for Restore {
        fn drop(&mut self) { SAVED_LINKS.replace(self.0.take()); }
    }
    let _restore = Restore(SAVED_LINKS.replace(Some(SavedLinks::default())));
    (decode(), SAVED_LINKS.take().expect("tracking scope"))
}

impl SavedLinks {
    pub(super) fn valid(&self, heap: Option<&Heap>, allocated: usize, limit: Option<usize>) -> bool {
        let Some(heap) = heap else { return self.highest.is_none() };
        !heap.is_empty() && limit.is_none_or(|max| allocated <= max)
            && self.highest.is_none_or(|id| id < heap.0.len())
            && self.bytes.iter().all(|id| heap.window(*id).is_some())
            && self.uint8.iter().all(|id| heap.is_uint8(*id))
            && self.buffers.iter().all(|id| matches!(heap.0.get(*id), Some(Entry::Bytes(_))))
            && self.methods.iter().all(|(id, name)| heap.0.get(*id).is_some_and(|entry| entry.has_method(name)))
            && heap.0.iter().enumerate().try_fold(allocated, |remaining, (id, entry)| {
                if matches!(entry, Entry::View { .. } | Entry::BufferView { .. } | Entry::WideView { .. }) { heap.window(id)?; }
                if let Entry::DecoderStream { seen, pending, .. } = entry {
                    if pending.len() > 3 || (pending.is_empty() && !seen) || (!pending.is_empty() && incomplete_suffix(pending) != pending.len()) {
                        return None;
                    }
                }
                let len = match entry { Entry::Bytes(bytes) => bytes.len(), _ => 0 };
                if len > MAX_ARRAY_LENGTH { return None; }
                remaining.checked_sub(SLOT_BYTES)?.checked_sub(len)
            }).is_some()
    }
}

fn incomplete_suffix(bytes: &[u8]) -> usize {
    (1..=bytes.len().min(3)).find(|&len| {
        std::str::from_utf8(&bytes[bytes.len() - len..]).is_err_and(|e| e.valid_up_to() == 0 && e.error_len().is_none())
    }).unwrap_or(0)
}

pub(super) fn saved_id<'de, D: serde::Deserializer<'de>>(d: D) -> Result<usize, D::Error> {
    let id = usize::deserialize(d)?;
    SAVED_LINKS.with_borrow_mut(|links| {
        if let Some(links) = links { links.highest = links.highest.max(Some(id)); }
    });
    Ok(id)
}

pub(super) fn saved_method<'de, D: serde::Deserializer<'de>>(d: D) -> Result<(Box<V>, String), D::Error> {
    let (receiver, name) = web_url::saved_method(d)?;
    let mut root = receiver.as_ref();
    while let V::Method(inner, _) = root { root = inner; }
    if matches!(root, V::ScriptError(_)) && !(matches!(receiver.as_ref(), V::ScriptError(_)) && name == "toString") {
        return Err(serde::de::Error::custom("Unsupported Error method in checkpoint"));
    }
    if matches!(root, V::ArrayBuffer(_)) && !(matches!(receiver.as_ref(), V::ArrayBuffer(_)) && name == "slice") {
        return Err(serde::de::Error::custom("Unsupported ArrayBuffer method in checkpoint"));
    }
    if let V::ByteCodec(id) = root {
        let method = match (receiver.as_ref(), name.as_str()) {
            (V::ByteCodec(_), "encode") => "encode",
            (V::ByteCodec(_), "encodeInto") => "encodeInto",
            (V::ByteCodec(_), "decode") => "decode",
            (V::ByteCodec(_), name) if crate::members::uint8_bulk(name) || crate::members::uint8_walk(name) => name,
            (V::ByteCodec(_), name) if Wide::method(name) => name,
            (V::ByteCodec(_), "at") => "at",
            (V::ByteCodec(_), "slice") => "slice",
            (V::ByteCodec(_), "subarray") => "subarray",
            (V::ByteCodec(_), "toReversed") => "toReversed",
            (V::ByteCodec(_), "toSorted") => "toSorted",
            (V::ByteCodec(_), "with") => "with",
            (V::ByteCodec(_), "includes") => "includes",
            (V::ByteCodec(_), "indexOf") => "indexOf",
            (V::ByteCodec(_), "lastIndexOf") => "lastIndexOf",
            (V::ByteCodec(_), "keys") => "keys",
            (V::ByteCodec(_), "values") => "values",
            (V::ByteCodec(_), "entries") => "entries",
            (V::ByteCodec(_), "join") => "join",
            (V::ByteCodec(_), "equals") => "equals",
            (V::ByteCodec(_), "toJSON") => "toJSON",
            (V::ByteCodec(_), "toString") => "toString",
            (V::ByteCodec(_), "toHex") => "toHex",
            (V::ByteCodec(_), "toBase64") => "toBase64",
            (V::ByteCodec(_), name) if crate::members::buffer_extra(name) => name,
            _ => return Err(serde::de::Error::custom("Invalid byte-codec method in checkpoint")),
        };
        SAVED_LINKS.with_borrow_mut(|links| {
            if let Some(links) = links { links.methods.insert((*id, method.to_owned())); }
        });
    }
    Ok((receiver, name))
}

pub(super) fn saved_uint8<'de, D: serde::Deserializer<'de>>(d: D) -> Result<usize, D::Error> {
    let id = saved_id(d)?;
    SAVED_LINKS.with_borrow_mut(|links| {
        if let Some(links) = links { links.uint8.insert(id); }
    });
    Ok(id)
}

pub(super) fn saved_bytes<'de, D: serde::Deserializer<'de>>(d: D) -> Result<usize, D::Error> {
    let id = saved_id(d)?;
    SAVED_LINKS.with_borrow_mut(|links| {
        if let Some(links) = links { links.bytes.insert(id); }
    });
    Ok(id)
}

pub(super) fn saved_buffer<'de, D: serde::Deserializer<'de>>(d: D) -> Result<usize, D::Error> {
    let id = saved_id(d)?;
    SAVED_LINKS.with_borrow_mut(|links| {
        if let Some(links) = links { links.buffers.insert(id); }
    });
    Ok(id)
}

fn invalid_handle() -> Fault {
    fault("checkpoint", "Invalid byte-codec handle", usize::MAX, true)
}

fn type_error(message: &'static str) -> Fault {
    fault("type", message, usize::MAX, false)
}

// Deliberately no object/string-to-number coercion in the byte constructor
// or at(). NaN, infinities, and wrapping are handled as in the reference.
fn numeric(value: &V) -> R<f64> {
    match value {
        V::Undefined => Ok(f64::NAN),
        V::Num(_) | V::Bool(_) | V::Null => value.number(),
        _ => Err(type_error("Expected a number, boolean, null, or undefined for byte conversion")),
    }
}

fn integer(n: f64) -> f64 { if n.is_nan() { 0.0 } else { n.trunc() } }

pub(super) fn to_byte(value: &V) -> R<u8> {
    Ok(wrap_byte(numeric(value)?))
}

pub(super) fn wrap_byte(n: f64) -> u8 { if n.is_finite() { n.trunc().rem_euclid(256.0) as u8 } else { 0 } }

// Compare only against short, fixed labels; never allocate or lowercase unbounded input.
fn buffer_encoding(value: Option<&V>) -> Option<&'static str> {
    let Some(V::Str(s)) = value else { return None };
    ["utf8", "utf-8", "hex", "base64", "base64url", "latin1", "binary", "ascii", "ucs2", "ucs-2", "utf16le", "utf-16le"]
        .into_iter().find(|name| s.eq_ignore_ascii_case(name))
}

fn byte_entries(values: &[V]) -> R<Entry> {
    let mut bytes = scratch(values.len())?;
    for value in values { bytes.push(to_byte(value)?); }
    Ok(Entry::Bytes(bytes))
}

fn byte_number(byte: Option<&u8>) -> V {
    byte.map_or(V::Undefined, |b| V::Num(f64::from(*b)))
}

fn base64_options<'a>(state: &'a State, value: Option<&V>) -> R<Option<&'a BTreeMap<String, V>>> {
    match value {
        None | Some(V::Undefined) => Ok(None),
        Some(V::Object(id)) => Ok(Some(&state.objects[*id])),
        _ => Err(type_error("Uint8Array Base64 options must be a native record")),
    }
}

fn base64_alphabet(options: Option<&BTreeMap<String, V>>) -> R<&'static alphabet::Alphabet> {
    match options.and_then(|o| o.get("alphabet")) {
        None | Some(V::Undefined) => Ok(&alphabet::STANDARD),
        Some(V::Str(s)) if s.as_str() == "base64" => Ok(&alphabet::STANDARD),
        Some(V::Str(s)) if s.as_str() == "base64url" => Ok(&alphabet::URL_SAFE),
        _ => Err(type_error("Expected alphabet to be base64 or base64url")),
    }
}

impl Engine {
    pub(super) fn buffer_static(&self, name: &str, args: &[V], depth: usize) -> R<V> {
        let value = args.first().unwrap_or(&V::Undefined);
        match name {
            "Buffer.concat" | "Buffer.compare" | "Buffer.copyBytesFrom" => return self.buffer_collection(name,args,depth),
            "Buffer.isEncoding" => return Ok(V::Bool(buffer_encoding(Some(value)).is_some())),
            "Buffer.isBuffer" => return Ok(V::Bool(matches!(value, V::ByteCodec(id) if matches!(self.state.lock().unwrap().byte_codecs.0.get(*id), Some(Entry::BufferView { .. }))))),
            "Buffer.from" | "Buffer.alloc" | "Buffer.of" | "Buffer.allocUnsafe" | "Buffer.allocUnsafeSlow" => return self.make_node_buffer(name, args, depth),
            "Buffer.byteLength" => (),
            _ => unreachable!(),
        }
        let converted;
        let text = match value {
            V::ByteCodec(id) => return self.state.lock().unwrap().byte_codecs.bytes(*id)
                .map(|bytes| V::Num(bytes.len() as f64)).ok_or_else(|| type_error("Expected Uint8Array or primitive text")),
            V::Str(s) => s.as_str(),
            V::Undefined | V::Null | V::Bool(_) | V::Num(_) | V::BigInt(_) => { converted = self.text(value)?; &converted }
            _ => return Err(type_error("Buffer.byteLength accepts only Uint8Array or primitive text")),
        };
        self.charge_steps(&mut self.state.lock().unwrap(), usize::MAX, depth, text.len() as u64 + 1)?;
        let n = match buffer_encoding(args.get(1)) {
            Some("ascii" | "binary" | "latin1") => text.encode_utf16().count(),
            Some("ucs2" | "ucs-2" | "utf16le" | "utf-16le") => text.encode_utf16().count() * 2,
            Some("hex") => text.len() / 2,
            Some("base64" | "base64url") => {
                let text = text.strip_suffix('=').unwrap_or(text);
                decoded_len(text.strip_suffix('=').unwrap_or(text).len())
            }
            _ => text.len(),
        };
        Ok(V::Num(n as f64))
    }

    pub(super) fn buffer_slice(&self, owner: usize, args: &[V], depth: usize) -> R<V> {
        // The saved buffer handle is already restricted to a full owned allocation.
        let V::ByteCodec(copy) = self.codec_method(owner, "slice", args, depth)? else { unreachable!() };
        Ok(V::ArrayBuffer(copy))
    }
    pub(super) fn codec_size(len: usize) -> R<()> {
        if len > MAX_ARRAY_LENGTH { return Err(fault("range", "Invalid array length", usize::MAX, false)); }
        Ok(())
    }

    fn codec_store(&self, state: &mut State, len: usize, depth: usize, make: impl FnOnce(&State) -> R<Entry>) -> R<V> {
        Self::codec_size(len)?;
        self.charge_steps(state, usize::MAX, depth, len as u64 + 1)?;
        self.admit(state, SLOT_BYTES + len)?;
        state.byte_codecs.0.try_reserve(1).map_err(|_| allocation_error())?;
        let entry = make(state)?;
        let id = state.byte_codecs.0.len();
        state.byte_codecs.0.push(entry);
        Ok(V::ByteCodec(id))
    }

    pub(super) fn clone_bytes(&self, state: &mut State, id: usize, depth: usize, buffer: bool) -> R<V> {
        let len = state.byte_codecs.raw(id).ok_or_else(structured_clone::unsupported)?.len();
        let kind = state.byte_codecs.wide(id);
        let copy = self.codec_store(state, len, depth, |s| Ok(Entry::Bytes(copy_bytes(s.byte_codecs.raw(id).unwrap())?)))?;
        if let (Some(kind), V::ByteCodec(owner)) = (kind, &copy) {
            return self.codec_store(state, 0, depth, |_| Ok(Entry::WideView { kind, owner: *owner, start: 0, len }));
        }
        match copy { V::ByteCodec(owner) if buffer => Ok(V::ArrayBuffer(owner)), v => Ok(v) }
    }

    pub(super) fn codec_construct(&self, name: &str, first: &V, second: &V, third: &V, depth: usize) -> R<V> {
        if let Some(kind) = Wide::named(name) { return self.wide_construct(kind, first, second, third, depth); }
        if let ("Uint8Array", V::ByteCodec(id)) = (name, first) {
            if self.state.lock().unwrap().byte_codecs.wide(*id).is_some() { return self.codec_from_values(&self.byte_values(*id, depth)?, depth); }
        }
        let index = |value: &V| -> R<usize> {
            let n = integer(self.builtin_number(value, depth)?);
            if !n.is_finite() || n < 0.0 { return Err(fault("range", "Invalid buffer length or offset", usize::MAX, false)); }
            Ok(n as usize)
        };
        if name == "ArrayBuffer" {
            let len = index(first)?;
            let V::ByteCodec(owner) = self.codec_store(&mut self.state.lock().unwrap(), len, depth,
                |_| Ok(Entry::Bytes(zeroed(len)?)))? else { unreachable!() };
            return Ok(V::ArrayBuffer(owner));
        }
        if let ("Uint8Array", V::ArrayBuffer(owner)) = (name, first) {
            let start = index(second)?;
            let explicit = if matches!(third, V::Undefined) { None } else { Some(index(third)?) };
            let mut state = self.state.lock().unwrap();
            let total = state.byte_codecs.bytes(*owner).ok_or_else(invalid_handle)?.len();
            let remaining = total.checked_sub(start).ok_or_else(|| fault("range", "Start offset exceeds buffer length", usize::MAX, false))?;
            let len = explicit.unwrap_or(remaining);
            if len > remaining { return Err(fault("range", "View exceeds buffer length", usize::MAX, false)); }
            return self.codec_store(&mut state, 0, depth, |_| Ok(Entry::View { owner: *owner, start, len }));
        }
        let mut state = self.state.lock().unwrap();
        match name {
            "TextEncoder" => self.codec_store(&mut state, 0, depth, |_| Ok(Entry::Encoder)),
            "TextDecoder" => {
                const LABELS: [&str; 6] = ["unicode-1-1-utf-8", "unicode11utf8", "unicode20utf8", "utf-8", "utf8", "x-unicode20utf8"];
                if !matches!(first, V::Undefined) {
                    let V::Str(label) = first else { return Err(type_error("TextDecoder label must be a string")); };
                    self.charge_steps(&mut state, usize::MAX, depth, label.len() as u64)?;
                    let label = label.trim_matches(|c: char| c.is_ascii_whitespace());
                    if !LABELS.iter().any(|name| label.eq_ignore_ascii_case(name)) {
                        return Err(fault("range", "Only UTF-8 encoding is supported", usize::MAX, false));
                    }
                }
                let flag = |name| matches!(second, V::Object(id) if state.objects[*id].get(name).is_some_and(V::truthy));
                let entry = Entry::Decoder { fatal: flag("fatal"), ignore_bom: flag("ignoreBOM") };
                self.codec_store(&mut state, 0, depth, |_| Ok(entry))
            }
            "Uint8Array" => match first {
                V::Array(id) => {
                    let len = state.arrays[*id].len();
                    self.codec_store(&mut state, len, depth, |state| byte_entries(&state.arrays[*id]))
                }
                V::ByteCodec(id) => {
                    let Some(bytes) = state.byte_codecs.bytes(*id) else {
                        return Err(type_error("Uint8Array copy requires native bytes"));
                    };
                    let len = bytes.len();
                    self.codec_store(&mut state, len, depth, |state| {
                        Ok(Entry::Bytes(copy_bytes(state.byte_codecs.bytes(*id).ok_or_else(invalid_handle)?)?))
                    })
                }
                _ => {
                    let len = integer(numeric(first)?);
                    if !len.is_finite() || len < 0.0 {
                        return Err(fault("range", "Invalid typed array length", usize::MAX, false));
                    }
                    self.codec_store(&mut state, len as usize, depth, |_| Ok(Entry::Bytes(zeroed(len as usize)?)))
                }
            },
            _ => unreachable!(),
        }
    }

    pub(super) fn codec_from_values(&self, values: &[V], depth: usize) -> R<V> {
        self.codec_store(&mut self.state.lock().unwrap(), values.len(), depth, |_| byte_entries(values))
    }

    pub(super) fn byte_values(&self, id: usize, depth: usize) -> R<Vec<V>> {
        let mut state = self.state.lock().unwrap();
        let Some(len) = state.byte_codecs.elements(id) else {
            return Err(type_error("Array conversion requires native Uint8Array bytes"));
        };
        self.charge_steps(&mut state, 0, depth, len as u64)?;
        self.admit(&mut state, len.saturating_mul(std::mem::size_of::<V>()))?;
        let mut values = scratch(len)?;
        values.extend((0..len).map(|i| V::Num(state.byte_codecs.element(id,i).unwrap())));
        Ok(values)
    }

    pub(super) fn codec_from_text(&self, name: &str, first: &V, options: Option<&V>, depth: usize) -> R<V> {
        let V::Str(text) = first else { return Err(type_error("Uint8Array text conversion requires a string")); };
        let mut state = self.state.lock().unwrap();
        self.charge_steps(&mut state, usize::MAX, depth, text.len() as u64)?;
        let invalid = || fault("syntax", format!("Invalid input to {name}"), usize::MAX, false);
        if name == "Uint8Array.fromHex" {
            if text.len() % 2 != 0 { return Err(invalid()); }
            return self.codec_store(&mut state, text.len() / 2, depth, |_| {
                let digit = |b: u8| char::from(b).to_digit(16).map(|n| n as u8).ok_or_else(&invalid);
                let mut bytes = scratch(text.len() / 2)?;
                for pair in text.as_bytes().chunks_exact(2) {
                    bytes.push((digit(pair[0])? << 4) | digit(pair[1])?);
                }
                Ok(Entry::Bytes(bytes))
            });
        }
        let options = base64_options(&state, options)?;
        let alphabet = base64_alphabet(options)?;
        let (strict, stop) = match options.and_then(|o| o.get("lastChunkHandling")) {
            None | Some(V::Undefined) => (false, false),
            Some(V::Str(s)) if s.as_str() == "loose" => (false, false),
            Some(V::Str(s)) if s.as_str() == "strict" => (true, false),
            Some(V::Str(s)) if s.as_str() == "stop-before-partial" => (false, true),
            _ => return Err(type_error("Invalid Base64 lastChunkHandling option")),
        };
        self.admit(&mut state, text.len())?;
        let mut input = scratch(text.len())?;
        for b in text.bytes().filter(|b| !matches!(b, b'\t' | b'\n' | 0x0c | b'\r' | b' ')) {
            if b != b'=' && !alphabet.as_str().as_bytes().contains(&b) { return Err(invalid()); }
            input.push(b);
        }
        let digits = input.iter().position(|&b| b == b'=').unwrap_or(input.len());
        let padding = input.len() - digits;
        if stop && (padding == 0 || (padding == 1 && digits % 4 == 2 && input.last() == Some(&b'='))) {
            input.truncate(digits / 4 * 4);
        } else if padding > 0 && (input.len() % 4 != 0 || !matches!((digits % 4, padding), (2, 2) | (3, 1))) {
            return Err(invalid());
        }
        let len = decoded_len(digits.min(input.len()));
        let config = GeneralPurposeConfig::new()
            .with_decode_allow_trailing_bits(!strict)
            .with_decode_padding_mode(if strict { DecodePaddingMode::RequireCanonical } else { DecodePaddingMode::Indifferent });
        self.codec_store(&mut state, len, depth, |_| {
            let mut bytes = zeroed(len)?;
            let written = GeneralPurpose::new(alphabet, config).decode_slice(&input, &mut bytes).map_err(|_| invalid())?;
            debug_assert_eq!(written, len);
            Ok(Entry::Bytes(bytes))
        })
    }

    pub(super) fn codec_member(&self, id: usize, key: String, callee: bool) -> R<V> {
        let mut state = self.state.lock().unwrap();
        let entry = state.byte_codecs.0.get(id).ok_or_else(invalid_handle)?;
        if entry.has_method(&key) {
            if !callee && key == "values" {
                // Extraction carries a family identity only, never a heap id. A
                // pending direct call instead retains the validated Method below.
                let family = state.byte_codecs.wide(id).map_or("Uint8Array", |k| k.name());
                self.admit(&mut state, family.len() + "#typed-values:".len())?;
                return Ok(V::Builtin(format!("#typed-values:{family}")));
            }
            self.admit(&mut state, key.len() + std::mem::size_of::<V>())?;
            return Ok(V::Method(Box::new(V::ByteCodec(id)), key));
        }
        match (entry, key.as_str()) {
            (Entry::Encoder | Entry::Decoder { .. } | Entry::DecoderStream { .. }, "encoding") => {
                drop(state);
                self.string("utf-8".to_owned())
            }
            (Entry::Decoder { fatal, .. } | Entry::DecoderStream { fatal, .. }, "fatal") => Ok(V::Bool(*fatal)),
            (Entry::Decoder { ignore_bom, .. } | Entry::DecoderStream { ignore_bom, .. }, "ignoreBOM") => Ok(V::Bool(*ignore_bom)),
            (Entry::Bytes(_) | Entry::View { .. } | Entry::BufferView { .. } | Entry::WideView { .. }, key) => {
                let (owner, range) = state.byte_codecs.window(id).ok_or_else(invalid_handle)?;
                match key {
                    "buffer" => Ok(V::ArrayBuffer(owner)),
                    "length" => Ok(V::Num(state.byte_codecs.elements(id).unwrap() as f64)),
                    "byteLength" => Ok(V::Num(range.len() as f64)),
                    "byteOffset" => Ok(V::Num(range.start as f64)),
                    "BYTES_PER_ELEMENT" => Ok(V::Num(state.byte_codecs.wide(id).map_or(1,Wide::size) as f64)),
                    key if crate::members::byte_index(key) => Ok(key.parse::<usize>().ok().and_then(|i| state.byte_codecs.element(id,i)).map_or(V::Undefined,V::Num)),
                    _ => Err(fault("unsupported", format!("Unsupported byte-codec member: {key}"), usize::MAX, false)),
                }
            }
            _ => Err(fault("unsupported", format!("Unsupported byte-codec member: {key}"), usize::MAX, false)),
        }
    }

    pub(super) fn write_byte(&self, id: usize, index: Option<u32>, value: &V) -> R<()> {
        let Some(index) = index else { return Ok(()) };
        // Canonical array indices convert even when they miss the fixed-length storage.
        let n = self.builtin_number(value, 0)?;
        let mut state = self.state.lock().unwrap();
        let kind = state.byte_codecs.wide(id);
        let bytes = state.byte_codecs.bytes_mut(id).ok_or_else(invalid_handle)?;
        if let Some(k) = kind { if let Some(slot) = bytes.chunks_exact_mut(k.size()).nth(index as usize) { k.write(slot,n); } }
        else if let Some(slot) = bytes.get_mut(index as usize) { *slot = wrap_byte(n); }
        Ok(())
    }

    pub(super) fn codec_method(&self, id: usize, name: &str, args: &[V], depth: usize) -> R<V> {
        // Check the brand even for restored bound methods.
        let branded = {
            let state = self.state.lock().unwrap();
            let entry = state.byte_codecs.0.get(id).ok_or_else(invalid_handle)?;
            if !entry.has_method(name) { return Err(type_error("Incompatible byte-codec receiver")); }
            matches!(entry, Entry::BufferView { .. })
        };
        if branded && name == "toString" { return self.node_buffer_string(id, args, depth); }
        if branded && crate::members::buffer_extra(name) { return self.buffer_operation(id, name, args, depth); }
        if branded && name == "toJSON" {
            let data = self.array(self.byte_values(id, depth)?)?;
            return self.object(BTreeMap::from([("type".into(), self.string("Buffer".into())?), ("data".into(), data)]));
        }
        if branded && name == "equals" {
            let Some(V::ByteCodec(other)) = args.first() else { return Err(type_error("Expected Buffer or Uint8Array")) };
            let mut state = self.state.lock().unwrap();
            let len = state.byte_codecs.bytes(id).ok_or_else(invalid_handle)?.len();
            self.charge_steps(&mut state, usize::MAX, depth, len as u64 + 1)?;
            let other = state.byte_codecs.bytes(*other).ok_or_else(|| type_error("Expected Buffer or Uint8Array"))?;
            return Ok(V::Bool(state.byte_codecs.bytes(id).ok_or_else(invalid_handle)? == other));
        }
        if let Some(projection) = match name {
            "keys" => Some(collection::Projection::Keys),
            "values" => Some(collection::Projection::Values),
            "entries" => Some(collection::Projection::Entries),
            _ => None,
        } {
            return self.bytes_iterator(id, projection, depth);
        }
        let first = args.first().unwrap_or(&V::Undefined);
        let wide = self.state.lock().unwrap().byte_codecs.wide(id);
        if let Some(kind) = wide {
            return if matches!(name, "join" | "toString") { self.wide_join(id,name,first,depth) }
                else { self.wide_method(id,kind,name,args,depth) };
        }
        if matches!(name, "join" | "toString") {
            use std::fmt::Write;
            let converted;
            let sep = if name == "toString" || matches!(first, V::Undefined) { "," } else {
                converted = self.text(first)?;
                &converted
            };
            let mut state = self.state.lock().unwrap();
            let len = state.byte_codecs.bytes(id).ok_or_else(invalid_handle)?.len();
            let capacity = len.saturating_mul(3).saturating_add(len.saturating_sub(1).saturating_mul(sep.len()));
            self.charge_steps(&mut state, usize::MAX, depth, capacity as u64)?;
            self.admit(&mut state, capacity.saturating_add(32))?;
            let mut out = scratch_text(capacity)?;
            for (index, byte) in state.byte_codecs.bytes(id).ok_or_else(invalid_handle)?.iter().enumerate() {
                if index != 0 { out.push_str(sep); }
                write!(out, "{byte}").expect("writing to a String is infallible");
            }
            return Ok(V::Str(Arc::new(out)));
        }
        if !branded && crate::members::uint8_bulk(name) { return self.uint8_bulk(id, name, args, depth); }
        if matches!(name, "encode" | "encodeInto") {
            let converted;
            let text = match first {
                V::Str(text) => text.as_str(),
                V::Undefined => if name == "encode" { "" } else { "undefined" },
                V::Null | V::Bool(_) | V::Num(_) | V::BigInt(_) => {
                    converted = self.text(first)?;
                    &converted
                }
                _ => return Err(type_error("TextEncoder.encode accepts only primitive text input")),
            };
            if name == "encodeInto" {
                let wrong_target = || type_error("TextEncoder.encodeInto requires a Uint8Array destination");
                let Some(V::ByteCodec(target)) = args.get(1) else { return Err(wrong_target()); };
                let mut state = self.state.lock().unwrap();
                let capacity = state.byte_codecs.bytes(*target).ok_or_else(wrong_target)?.len();
                let mut written = capacity.min(text.len());
                self.charge_steps(&mut state, usize::MAX, depth, written as u64 + 1)?;
                while !text.is_char_boundary(written) { written -= 1; }
                let read = text[..written].encode_utf16().count();
                let bytes = state.byte_codecs.bytes_mut(*target).ok_or_else(invalid_handle)?;
                bytes[..written].copy_from_slice(&text.as_bytes()[..written]);
                drop(state);
                return self.object(BTreeMap::from([("read".into(), V::Num(read as f64)), ("written".into(), V::Num(written as f64))]));
            }
            return self.codec_store(&mut self.state.lock().unwrap(), text.len(), depth,
                |_| Ok(Entry::Bytes(copy_bytes(text.as_bytes())?)));
        }
        if matches!(name, "slice" | "subarray") {
            let (owner, range) = self.state.lock().unwrap().byte_codecs.window(id).ok_or_else(invalid_handle)?;
            let len = range.len();
            let relative = |value: &V| -> R<usize> {
                let index = integer(self.builtin_number(value, depth)?);
                let index = if index < 0.0 { len as f64 + index } else { index };
                Ok(index.clamp(0.0, len as f64) as usize)
            };
            let start = relative(first)?;
            let end = match args.get(1) {
                None | Some(V::Undefined) => len,
                Some(value) => relative(value)?.max(start),
            };
            let mut state = self.state.lock().unwrap();
            return if branded {
                self.codec_store(&mut state, 0, depth, |_| Ok(Entry::BufferView { owner, start: range.start + start, len: end - start }))
            } else if name == "subarray" {
                self.codec_store(&mut state, 0, depth, |_| Ok(Entry::View { owner, start: range.start + start, len: end - start }))
            } else {
                self.codec_store(&mut state, end - start, depth, |state| {
                    let bytes = state.byte_codecs.bytes(id).ok_or_else(invalid_handle)?;
                    Ok(Entry::Bytes(copy_bytes(&bytes[start..end])?))
                })
            };
        }
        let mut state = self.state.lock().unwrap();
        match name {
            "at" => {
                let bytes = state.byte_codecs.bytes(id).ok_or_else(invalid_handle)?;
                let mut index = integer(numeric(first)?);
                if index < 0.0 { index += bytes.len() as f64; }
                Ok(if index >= 0.0 && index < bytes.len() as f64 { byte_number(bytes.get(index as usize)) } else { V::Undefined })
            }
            "toReversed" | "toSorted" | "with" => {
                let len = state.byte_codecs.bytes(id).ok_or_else(invalid_handle)?.len();
                let replacement = if name == "with" {
                    let index = if matches!(first, V::Undefined) { 0.0 } else { numeric(first)? };
                    let index = if index < 0.0 { len as f64 + index } else { index };
                    let byte = to_byte(args.get(1).unwrap_or(&V::Undefined))?;
                    if len == 0 || index < 0.0 || index >= len as f64 {
                        return Err(fault("range", "Uint8Array.with index is out of range", usize::MAX, false));
                    }
                    Some((integer(index) as usize, byte))
                } else { None };
                if name == "toSorted" {
                    if !matches!(first, V::Undefined) {
                        return Err(fault("unsupported", "Uint8Array.toSorted does not support comparators", usize::MAX, false));
                    }
                    self.charge_steps(&mut state, usize::MAX, depth, len as u64 + 256)?;
                }
                self.codec_store(&mut state, len, depth, |state| {
                    let original = state.byte_codecs.bytes(id).ok_or_else(invalid_handle)?;
                    let bytes = if let Some((index, byte)) = replacement {
                        let mut bytes = copy_bytes(original)?;
                        bytes[index] = byte;
                        bytes
                    } else if name == "toReversed" {
                        let mut bytes = copy_bytes(original)?;
                        bytes.reverse();
                        bytes
                    } else {
                        let mut counts = [0usize; 256];
                        for &byte in original { counts[usize::from(byte)] += 1; }
                        let mut bytes = scratch(len)?;
                        for (byte, count) in counts.into_iter().enumerate() { bytes.resize(bytes.len() + count, byte as u8); }
                        bytes
                    };
                    Ok(Entry::Bytes(bytes))
                })
            }
            "includes" | "indexOf" | "lastIndexOf" => {
                let bytes = state.byte_codecs.bytes(id).ok_or_else(invalid_handle)?;
                let len = bytes.len();
                let reverse = name == "lastIndexOf";
                let from = match args.get(1) {
                    None if reverse => len as f64 - 1.0,
                    None => 0.0,
                    Some(value) => integer(numeric(value)?),
                };
                let from = if from < 0.0 && args.len() >= 2 { len as f64 + from } else { from };
                let range = if reverse {
                    0..(from + 1.0).clamp(0.0, len as f64) as usize
                } else {
                    from.clamp(0.0, len as f64) as usize..len
                };
                let found = if let V::Num(n) = first {
                    self.charge_steps(&mut state, usize::MAX, depth, range.len() as u64)?;
                    let bytes = state.byte_codecs.bytes(id).ok_or_else(invalid_handle)?;
                    let same = |&byte: &u8| f64::from(byte) == *n;
                    let offset = if reverse { bytes[range.clone()].iter().rposition(same) }
                        else { bytes[range.clone()].iter().position(same) };
                    offset.map(|offset| range.start + offset)
                } else { None };
                Ok(if name == "includes" { V::Bool(found.is_some()) }
                    else { V::Num(found.map_or(-1.0, |i| i as f64)) })
            }
            "toBase64" => {
                let options = base64_options(&state, args.first())?;
                let alphabet = base64_alphabet(options)?;
                let pad = !options.and_then(|o| o.get("omitPadding")).is_some_and(V::truthy);
                let bytes = state.byte_codecs.bytes(id).ok_or_else(invalid_handle)?;
                let len = bytes.len();
                self.charge_steps(&mut state, usize::MAX, depth, len as u64)?;
                self.admit(&mut state, len.div_ceil(3) * 4 + 32)?;
                let bytes = state.byte_codecs.bytes(id).ok_or_else(invalid_handle)?;
                let codec = GeneralPurpose::new(alphabet, GeneralPurposeConfig::new().with_encode_padding(pad));
                Ok(V::Str(Arc::new(encode_base64(&codec, bytes)?)))
            }
            "toHex" => {
                let bytes = state.byte_codecs.bytes(id).ok_or_else(invalid_handle)?;
                let len = bytes.len();
                self.charge_steps(&mut state, usize::MAX, depth, len as u64)?;
                self.admit(&mut state, (2 * len).saturating_add(32))?;
                let bytes = state.byte_codecs.bytes(id).ok_or_else(invalid_handle)?;
                const HEX: &[u8] = b"0123456789abcdef";
                let mut text = scratch_text(2 * len)?;
                for b in bytes {
                    text.push(HEX[(b >> 4) as usize] as char);
                    text.push(HEX[(b & 15) as usize] as char);
                }
                Ok(V::Str(Arc::new(text)))
            }
            "decode" => {
                let (fatal, ignore_bom, seen, pending) = match &state.byte_codecs.0[id] {
                    Entry::Decoder { fatal, ignore_bom } => (*fatal, *ignore_bom, false, &[][..]),
                    Entry::DecoderStream { fatal, ignore_bom, seen, pending } => (*fatal, *ignore_bom, *seen, pending.as_slice()),
                    _ => unreachable!(),
                };
                let source = match first {
                    V::Undefined => None,
                    V::ByteCodec(id) if state.byte_codecs.bytes(*id).is_some() => Some(*id),
                    _ => return Err(type_error("TextDecoder.decode expects a native Uint8Array")),
                };
                let stream = match args.get(1) {
                    None | Some(V::Undefined | V::Null) => false,
                    Some(V::Object(id)) => state.objects[*id].get("stream").is_some_and(V::truthy),
                    _ => return Err(type_error("TextDecoder.decode expects a native options record")),
                };
                let mut prefix = [0; 3];
                let pending_len = pending.len();
                prefix[..pending_len].copy_from_slice(pending);
                let len = pending_len + source.and_then(|source| state.byte_codecs.bytes(source)).map_or(0, <[u8]>::len);
                self.charge_steps(&mut state, usize::MAX, depth, len as u64)?;
                let cap = len.checked_mul(if fatal { 1 } else { 3 }).ok_or_else(allocation_error)?;
                self.admit(&mut state, cap.saturating_add(if pending_len == 0 { 32 } else { len + 32 }))?;
                let chunk = source.and_then(|source| state.byte_codecs.bytes(source)).unwrap_or_default();
                let mut joined;
                let bytes = if pending_len == 0 { chunk } else {
                    joined = scratch(len)?;
                    joined.extend_from_slice(&prefix[..pending_len]);
                    joined.extend_from_slice(chunk);
                    &joined
                };
                let tail = if stream { incomplete_suffix(bytes) } else { 0 };
                let (part, pending) = bytes.split_at(bytes.len() - tail);
                let mut text = scratch_text(part.len())?;
                for chunk in part.utf8_chunks() {
                    if fatal && !chunk.invalid().is_empty() {
                        state.byte_codecs.0[id] = Entry::Decoder { fatal, ignore_bom };
                        return Err(type_error("TextDecoder.decode: the input is not valid utf-8."));
                    }
                    text.try_reserve(chunk.valid().len() + if chunk.invalid().is_empty() { 0 } else { 3 })
                        .map_err(|_| allocation_error())?;
                    text.push_str(chunk.valid());
                    if !chunk.invalid().is_empty() { text.push('\u{fffd}'); }
                }
                let decoded_seen = !text.is_empty();
                let next = if stream && (seen || decoded_seen || !pending.is_empty()) {
                    Entry::DecoderStream { fatal, ignore_bom, seen: seen || decoded_seen, pending: pending.to_vec() }
                } else { Entry::Decoder { fatal, ignore_bom } };
                state.byte_codecs.0[id] = next;
                if !ignore_bom && !seen && text.starts_with('\u{feff}') { text.drain(..3); }
                Ok(V::Str(Arc::new(text)))
            }
            _ => unreachable!(),
        }
    }
}