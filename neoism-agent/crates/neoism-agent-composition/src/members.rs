//! The single member capability table used by runtime dispatch and static preflight.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Receiver {
    Array,
    String,
    Number,
    Boolean,
    BigInt,
    RegExp,
    Date,
    TextEncoder,
    TextDecoder,
    Uint8Array,
    WideArray,
    ArrayBuffer,
    NodeBuffer,
    Url,
    SearchParams,
    Headers,
    Map,
    WeakMap,
    WeakSet,
    Set,
    CollectionIterator,
    Builtin(&'static str),
}

pub(crate) fn array_method(key: &str) -> bool {
    matches!(
        key,
        "map"
            | "filter"
            | "flatMap"
            | "reduce"
            | "reduceRight"
            | "forEach"
            | "slice"
            | "find"
            | "findIndex"
            | "findLast"
            | "findLastIndex"
            | "includes"
            | "join"
            | "toLocaleString"
            | "toString"
            | "some"
            | "every"
            | "concat"
            | "flat"
            | "toSorted"
            | "sort"
            | "toReversed"
            | "toSpliced"
            | "splice"
            | "with"
            | "at"
            | "indexOf"
            | "lastIndexOf"
            | "push"
            | "pop"
            | "reverse"
            | "shift"
            | "unshift"
            | "fill"
            | "copyWithin"
            | "keys"
            | "values"
            | "entries"
    )
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum BufferNum { Unsigned, Signed, Float, BigUnsigned, BigSigned }

/// Exactly the read/write pairs installed by PsychoScript (no 8-bit endian suffix).
pub(crate) fn buffer_numeric(key: &str) -> Option<(bool, BufferNum, usize, bool)> {
    use BufferNum::*;
    let (write, name) = key.strip_prefix("read").map(|s| (false,s)).or_else(|| key.strip_prefix("write").map(|s| (true,s)))?;
    let (name, le) = if let Some(s) = name.strip_suffix("LE") { (s,true) }
        else if let Some(s) = name.strip_suffix("BE") { (s,false) }
        else { return Some((write, match name { "Int8" => Signed, "Uint8" | "UInt8" => Unsigned, _ => return None }, 1, true)); };
    let (kind, width) = match name {
        "UInt" | "Uint" => (Unsigned,0), "Int" => (Signed,0),
        "UInt16" | "Uint16" => (Unsigned,2), "Int16" => (Signed,2),
        "UInt32" | "Uint32" => (Unsigned,4), "Int32" => (Signed,4),
        "Float" => (Float,4), "Double" => (Float,8),
        "BigInt64" => (BigSigned,8), "BigUInt64" | "BigUint64" => (BigUnsigned,8), _ => return None,
    };
    Some((write,kind,width,le))
}

pub(crate) fn uint8_walk(name: &str) -> bool {
    matches!(name, "map" | "filter" | "every" | "some" | "find" | "findIndex" | "findLast" | "findLastIndex" | "reduce" | "reduceRight" | "forEach")
}

pub(crate) fn uint8_bulk(name: &str) -> bool {
    matches!(name, "set" | "copyWithin" | "fill" | "reverse" | "sort" | "setFromHex" | "setFromBase64")
}

pub(crate) fn buffer_extra(name: &str) -> bool {
    matches!(name, "write" | "fill" | "copy" | "compare" | "indexOf" | "lastIndexOf" | "includes" | "swap16" | "swap32" | "swap64") || buffer_numeric(name).is_some()
}
pub(crate) fn string_method(key: &str) -> bool {
    matches!(
        key,
        "slice"
            | "substring"
            | "substr"
            | "toString"
            | "valueOf"
            | "at"
            | "charAt"
            | "charCodeAt"
            | "normalize"
            | "isWellFormed"
            | "toWellFormed"
            | "search"
            | "match"
            | "matchAll"
            | "codePointAt"
            | "includes"
            | "startsWith"
            | "endsWith"
            | "split"
            | "trim"
            | "trimStart"
            | "trimEnd"
            | "trimLeft"
            | "trimRight"
            | "padStart"
            | "padEnd"
            | "toLowerCase"
            | "toUpperCase"
            | "toLocaleLowerCase"
            | "toLocaleUpperCase"
            | "localeCompare"
            | "repeat"
            | "replace"
            | "replaceAll"
            | "concat"
            | "indexOf"
            | "lastIndexOf"
    )
}
pub(crate) fn regexp_method(key: &str) -> bool {
    matches!(key, "test" | "exec" | "toString")
}

pub(crate) fn regexp_flag(key: &str) -> Option<char> {
    Some(match key {
        "hasIndices" => 'd',
        "global" => 'g',
        "ignoreCase" => 'i',
        "multiline" => 'm',
        "dotAll" => 's',
        "unicode" => 'u',
        "unicodeSets" => 'v',
        "sticky" => 'y',
        _ => return None,
    })
}

pub(crate) fn collection_method(receiver: Receiver, key: &str) -> bool {
    match receiver {
        Receiver::Map => matches!(key, "get" | "getOrInsert" | "getOrInsertComputed" | "set" | "has" | "delete" | "clear" | "keys" | "values" | "entries" | "forEach"),
        Receiver::WeakMap => matches!(key, "get" | "getOrInsert" | "getOrInsertComputed" | "set" | "has" | "delete"),
        Receiver::WeakSet => matches!(key, "add" | "has" | "delete"),
        Receiver::Set => matches!(key, "add" | "has" | "delete" | "clear" | "keys" | "values" | "entries" | "forEach") || set_operation(key),
        _ => false,
    }
}

pub(crate) fn set_operation(name: &str) -> bool {
    matches!(name, "union" | "intersection" | "difference" | "symmetricDifference" | "isSubsetOf" | "isSupersetOf" | "isDisjointFrom")
}

/// Inert data on byte constructors; not callable members or prototype access.
pub(crate) fn byte_constructor_length(base: &str) -> Option<u8> {
    Some(match base {
        "TextEncoder" | "TextDecoder" => 0,
        "ArrayBuffer" => 1,
        "Buffer" => 2,
        "Uint8Array" => 3,
        name if Wide::named(name).is_some() => 3,
        _ => return None,
    })
}

pub(crate) fn numeric_constant(base: &str, key: &str) -> Option<f64> {
    use std::f64::consts::*;
    Some(match (base, key) {
        ("Math", "PI") => PI,
        ("Math", "E") => E,
        ("Math", "LN2") => LN_2,
        ("Math", "LN10") => LN_10,
        ("Math", "LOG2E") => LOG2_E,
        ("Math", "LOG10E") => LOG10_E,
        ("Math", "SQRT2") => SQRT_2,
        ("Math", "SQRT1_2") => FRAC_1_SQRT_2,
        ("Number", "MAX_SAFE_INTEGER") => 9_007_199_254_740_991.0,
        ("Number", "MIN_SAFE_INTEGER") => -9_007_199_254_740_991.0,
        ("Number", "MAX_VALUE") => f64::MAX,
        ("Number", "MIN_VALUE") => f64::from_bits(1),
        ("Number", "EPSILON") => f64::EPSILON,
        ("Number", "NaN") => f64::NAN,
        ("Number", "POSITIVE_INFINITY") => f64::INFINITY,
        ("Number", "NEGATIVE_INFINITY") => f64::NEG_INFINITY,
        ("Uint8Array", "BYTES_PER_ELEMENT") => 1.0,
        (name, "BYTES_PER_ELEMENT") if Wide::named(name).is_some() => Wide::named(name)?.size() as f64,
        ("Buffer", "BYTES_PER_ELEMENT") => 1.0,
        ("Buffer", "poolSize") => 8192.0,
        _ => return None,
    })
}

pub(crate) fn error_constructor(name: &str) -> bool {
    matches!(name, "Error" | "TypeError" | "RangeError" | "SyntaxError" | "ReferenceError" | "AggregateError" | "EvalError" | "URIError")
}

/// Inert global function metadata, not dispatchable `Base.member` handles.
pub(crate) fn global_arity(base: &str) -> Option<u8> {
    Some(match base {
        "Headers" | "Iterator" | "Map" | "Set" | "Symbol" | "URLSearchParams" | "WeakMap" | "WeakSet" => 0,
        "Array" | "BigInt" | "Boolean" | "Function" | "Number" | "Object" | "Promise" | "String" | "URL" |
        "atob" | "btoa" | "decodeURI" | "decodeURIComponent" | "encodeURI" | "encodeURIComponent" |
        "isFinite" | "isNaN" | "parseFloat" | "Number.parseFloat" | "require" | "structuredClone" => 1,
        name if error_constructor(name) => 1,
        "RegExp" | "parseInt" | "Number.parseInt" => 2,
        "Date" => 7,
        _ => return byte_constructor_length(base),
    })
}

/// Preflight merges some native globals by their call result type. Their arities
/// need not match, but all have inert string names and numeric lengths.
pub(crate) fn has_global_metadata(base: &str) -> bool {
    global_arity(base).is_some() || matches!(base,"base64Codec" | "uriCodec" | "numberParser" | "numberPredicate")
}

#[derive(Clone, Copy, serde::Serialize, serde::Deserialize)]
pub(crate) enum Wide { Uint16Array, Uint32Array, Int32Array, Float32Array, Float64Array }

impl Wide {
    pub(crate) fn named(name: &str) -> Option<Self> {
        [Self::Uint16Array, Self::Uint32Array, Self::Int32Array, Self::Float32Array, Self::Float64Array].into_iter().find(|k| k.name() == name)
    }
    pub(crate) fn name(self) -> &'static str { match self { Self::Uint16Array => "Uint16Array", Self::Uint32Array => "Uint32Array", Self::Int32Array => "Int32Array", Self::Float32Array => "Float32Array", Self::Float64Array => "Float64Array" } }
    pub(crate) fn size(self) -> usize { match self { Self::Uint16Array => 2, Self::Float64Array => 8, _ => 4 } }
    pub(crate) fn from_static(name: &str) -> Option<Self> { Self::named(name.strip_suffix(".from")?) }
    pub(crate) fn method(key: &str) -> bool { matches!(key, "at" | "slice" | "subarray" | "set" | "fill" | "reverse" | "indexOf" | "lastIndexOf" | "includes" | "join" | "toString" | "keys" | "values" | "entries") }
}

pub(crate) fn builtin_member(base: &str, key: &str) -> bool {
    match base {
        "Function" => matches!(key, "name" | "length"),
        "JSON" => matches!(key, "parse" | "stringify"),
        "Array" => matches!(key, "isArray" | "of" | "from" | "fromAsync"),
        "String" => matches!(key, "fromCodePoint" | "fromCharCode" | "raw"),
        "BigInt" => matches!(key, "asIntN" | "asUintN"),
        "Object" if matches!(key,"create" | "getPrototypeOf") => true,
        "Date" => matches!(key, "parse" | "UTC"),
        name if error_constructor(name) => key == "isError",
        "URL" => matches!(key, "canParse" | "parse"),
        "Object" => matches!(key, "keys" | "values" | "entries" | "getOwnPropertyNames" | "getOwnPropertySymbols" | "defineProperty" | "defineProperties" | "getOwnPropertyDescriptor" | "getOwnPropertyDescriptors" | "fromEntries" | "hasOwn" | "groupBy" | "is" | "assign" | "freeze" | "seal" | "preventExtensions" | "isFrozen" | "isSealed" | "isExtensible"),
        "Map" => key == "groupBy",
        "console" => matches!(key, "log" | "info" | "warn" | "error" | "debug" | "dir" | "trace" | "assert" | "count" | "countReset" | "group" | "groupCollapsed" | "groupEnd" | "table" | "time" | "timeLog" | "timeEnd"),
        "Promise" => matches!(key, "all" | "allSettled" | "race" | "any" | "resolve" | "reject" | "try" | "withResolvers"),
        "Number" => matches!(key, "isFinite" | "isInteger" | "isNaN" | "isSafeInteger" | "parseInt" | "parseFloat"),
        "RegExp" => key == "escape",
        "Uint8Array" => matches!(key, "from" | "of" | "fromHex" | "fromBase64" | "BYTES_PER_ELEMENT"),
        "ArrayBuffer" => key == "isView",
        base if Wide::named(base).is_some() => matches!(key, "from" | "of" | "BYTES_PER_ELEMENT"),
        "Buffer" => matches!(key, "byteLength" | "isBuffer" | "isEncoding" | "from" | "alloc" | "of" | "allocUnsafe" | "allocUnsafeSlow" | "concat" | "compare" | "copyBytesFrom" | "fromHex" | "fromBase64"),
        "Math" => matches!(
            key,
            "abs" | "floor" | "ceil" | "round" | "trunc" | "sqrt" | "pow" | "min" | "max"
                | "sign" | "cbrt" | "sin" | "cos" | "tan" | "asin" | "acos" | "atan" | "atan2"
                | "sinh" | "cosh" | "tanh" | "asinh" | "acosh" | "atanh"
                | "log" | "log2" | "log10" | "log1p" | "exp" | "expm1" | "fround" | "f16round"
                | "hypot" | "clz32" | "imul" | "sumPrecise" | "random"
        ),
        _ => false,
    }
}

pub(crate) fn url_property(key: &str) -> bool {
    matches!(key, "href" | "origin" | "protocol" | "username" | "password" | "host"
        | "hostname" | "port" | "pathname" | "search" | "hash")
}

pub(crate) fn url_setter(key: &str) -> bool {
    url_property(key) && key != "origin"
}

pub(crate) fn url_method(key: &str) -> bool {
    matches!(key, "toString" | "toJSON")
}

pub(crate) fn search_params_method(key: &str) -> bool {
    matches!(key, "toString" | "append" | "delete" | "get" | "getAll" | "has" | "set" | "sort" | "keys" | "values" | "entries" | "forEach")
}

pub(crate) fn headers_method(key: &str) -> bool {
    matches!(key, "append" | "delete" | "get" | "getSetCookie" | "has" | "set" | "keys" | "values" | "entries" | "forEach")
}

pub(crate) fn byte_index(key: &str) -> bool {
    use oxc_syntax::number::ToJsString;
    key == "-0" || key.parse::<f64>().is_ok_and(|n| n.to_js_string() == key)
}

pub(crate) fn date_setter(key: &str) -> Option<(usize, usize)> {
    Some(match key {
        "setTime" => (0, 1),
        "setFullYear" | "setUTCFullYear" => (0, 3),
        "setMonth" | "setUTCMonth" => (1, 2),
        "setDate" | "setUTCDate" => (2, 1),
        "setHours" | "setUTCHours" => (3, 4),
        "setMinutes" | "setUTCMinutes" => (4, 3),
        "setSeconds" | "setUTCSeconds" => (5, 2),
        "setMilliseconds" | "setUTCMilliseconds" => (6, 1),
        _ => return None,
    })
}

pub(crate) fn canonical_index(key: &str) -> Option<usize> {
    key.parse::<usize>().ok().filter(|i| i.to_string() == key)
}

pub(crate) fn allowed(receiver: Receiver, key: &str) -> bool {
    if matches!(receiver, Receiver::Uint8Array) && (uint8_bulk(key) || uint8_walk(key)) { return true; }
    match receiver {
        Receiver::Array => {
            key == "length" || key.parse::<usize>().is_ok() || array_method(key)
        }
        Receiver::String => {
            key == "length" || key.parse::<usize>().is_ok() || string_method(key)
        }
        Receiver::Number => matches!(key, "toFixed" | "toExponential" | "toPrecision" | "toString" | "toLocaleString" | "valueOf"),
        Receiver::Boolean => matches!(key, "toString" | "valueOf"),
        Receiver::BigInt => matches!(key, "toString" | "toLocaleString" | "valueOf"),
        Receiver::TextEncoder => matches!(key, "encoding" | "encode" | "encodeInto"),
        Receiver::TextDecoder => matches!(key, "encoding" | "fatal" | "ignoreBOM" | "decode"),
        Receiver::ArrayBuffer => matches!(key, "byteLength" | "slice"),
        Receiver::NodeBuffer => matches!(key, "buffer" | "length" | "byteLength" | "byteOffset" | "BYTES_PER_ELEMENT" | "at" | "slice" | "subarray" | "keys" | "values" | "entries" | "join" | "toString" | "toHex" | "toBase64" | "equals" | "toJSON" | "toSorted" | "with" | "toReversed") || buffer_extra(key) || byte_index(key),
        Receiver::WideArray => Wide::method(key) || matches!(key, "buffer" | "length" | "byteLength" | "byteOffset" | "BYTES_PER_ELEMENT") || byte_index(key),
        Receiver::Uint8Array => matches!(key, "buffer" | "length" | "byteLength" | "byteOffset" | "BYTES_PER_ELEMENT" | "at" | "slice" | "subarray" | "toReversed" | "toSorted" | "with" | "includes" | "indexOf" | "lastIndexOf" | "keys" | "values" | "entries" | "join" | "toString" | "toHex" | "toBase64") || byte_index(key),
        Receiver::Builtin(base) => builtin_member(base, key) || numeric_constant(base, key).is_some()
            || (matches!(key, "name" | "length") && has_global_metadata(base)),
        Receiver::RegExp => regexp_method(key) || matches!(key, "source" | "flags" | "lastIndex") || regexp_flag(key).is_some(),
        Receiver::Date => date_setter(key).is_some() || matches!(key, "toISOString" | "toString" | "toUTCString" | "toGMTString" | "toDateString" | "toTimeString" | "toLocaleDateString" | "toLocaleTimeString" | "toLocaleString" | "getTime" | "valueOf" | "toJSON"
            | "getUTCFullYear" | "getUTCMonth" | "getUTCDate" | "getUTCDay" | "getUTCHours"
            | "getUTCMinutes" | "getUTCSeconds" | "getUTCMilliseconds" | "getFullYear" | "getMonth" | "getDate"
            | "getDay" | "getHours" | "getMinutes" | "getSeconds" | "getMilliseconds" | "getTimezoneOffset"),
        Receiver::Url => key == "searchParams" || url_property(key) || url_method(key),
        Receiver::SearchParams => key == "size" || search_params_method(key),
        Receiver::Headers => headers_method(key),
        Receiver::Map | Receiver::Set => key == "size" || collection_method(receiver, key),
        Receiver::WeakMap | Receiver::WeakSet => !crate::lower::blocked(key),
        Receiver::CollectionIterator => key == "next" || iterator_helper(key),
    }
}

pub(crate) fn iterator_helper(key: &str) -> bool {
    matches!(key, "map" | "filter" | "flatMap" | "take" | "drop" | "toArray" | "some" | "every" | "find" | "forEach" | "reduce")
}
