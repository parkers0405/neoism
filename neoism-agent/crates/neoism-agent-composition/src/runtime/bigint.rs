//! Bounded primitive integers. The checkpoint spelling is independent of
//! num-bigint's internal limbs and is validated wherever a value is decoded.
use super::{fault, Engine, R, V, MAX_SAFE_INTEGER};
use num_bigint::BigInt;
use num_traits::{FromPrimitive, One, Signed, ToPrimitive, Zero};
use serde::{Deserialize, Deserializer, Serialize, Serializer, de};
use std::{cmp::Ordering, fmt, sync::Arc};

// PsychoScript 0.22 runtime/limits: [-2^MAX_BITS, 2^MAX_BITS).
const MAX_BITS: u64 = (1 << 20) - 64;

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) struct Big(Arc<BigInt>);

impl Big {
    pub(super) fn buffer_bits(&self, signed: bool) -> Option<u64> {
        if signed { self.0.to_i64().map(|n| n as u64) } else { self.0.to_u64() }
    }
    pub(super) fn from_buffer(bits: u64, signed: bool) -> Self {
        Self(Arc::new(if signed { BigInt::from(bits as i64) } else { BigInt::from(bits) }))
    }
    pub(crate) fn literal(decimal: &str) -> Option<Self> {
        // Oxc returns decimal digits even for non-decimal literals. Its input
        // token was already bounded by the pre-Oxc lexical run guard.
        let (digits, radix, negative, _) = integer_parts(decimal).ok()?;
        debug_assert_eq!(radix, 10);
        Self::checked(read_digits(digits, radix, negative)).ok()
    }

    fn checked(value: BigInt) -> R<Self> {
        if value.bits() > MAX_BITS && !(value.is_negative() && value.bits() == MAX_BITS + 1
            && value.magnitude().trailing_zeros() == Some(MAX_BITS)) {
            return Err(size_error());
        }
        Ok(Self(Arc::new(value)))
    }

    pub(super) fn is_zero(&self) -> bool {
        self.0.is_zero()
    }

    pub(super) fn as_number(&self) -> f64 {
        // num-bigint implements rounding from the leading significant bits.
        self.0.to_f64().unwrap_or(if self.0.is_negative() { f64::NEG_INFINITY } else { f64::INFINITY })
    }

    pub(super) fn bits(&self) -> u64 {
        self.0.bits()
    }
}

impl Serialize for Big {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.0.to_str_radix(16))
    }
}

impl<'de> Deserialize<'de> for Big {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct CanonicalHex;
        impl de::Visitor<'_> for CanonicalHex {
            type Value = Big;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a bounded canonical signed hexadecimal BigInt")
            }

            fn visit_str<E: de::Error>(self, text: &str) -> Result<Big, E> {
                let (negative, digits) = text.strip_prefix('-').map_or((false, text), |s| (true, s));
                if digits.is_empty() || digits.len() > MAX_BITS as usize / 4 + usize::from(negative)
                    || (digits.starts_with('0') && (negative || digits.len() != 1))
                    || !digits.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
                {
                    return Err(E::invalid_value(de::Unexpected::Other("invalid BigInt encoding"), &self));
                }
                Big::checked(read_digits(digits, 16, negative)).map_err(|_| E::custom("BigInt out of range"))
            }
        }
        deserializer.deserialize_str(CanonicalHex)
    }
}

fn error(kind: &'static str, message: &'static str) -> super::Fault {
    fault(kind, message, usize::MAX, false)
}

fn size_error() -> super::Fault {
    error("range", "Maximum BigInt size exceeded")
}

fn js_space(c: char) -> bool {
    matches!(c, '\u{0009}'..='\u{000d}' | ' ' | '\u{00a0}' | '\u{1680}'
        | '\u{2000}'..='\u{200a}' | '\u{2028}' | '\u{2029}' | '\u{202f}'
        | '\u{205f}' | '\u{3000}' | '\u{feff}')
}

// Validate syntax before the upstream trimmed-input guard and limb allocation.
fn integer_parts(text: &str) -> R<(&str, u32, bool, u64)> {
    let text = text.trim_matches(js_space);
    if text.is_empty() {
        return Ok(("", 10, false, 0));
    }
    let (digits, radix, negative, scaled_bits) = match text.as_bytes() {
        [b'0', b'x' | b'X', ..] => (&text[2..], 16, false, 4000),
        [b'0', b'o' | b'O', ..] => (&text[2..], 8, false, 3000),
        [b'0', b'b' | b'B', ..] => (&text[2..], 2, false, 1000),
        [b'-', ..] => (&text[1..], 10, true, 3322),
        [b'+', ..] => (&text[1..], 10, false, 3322),
        _ => (text, 10, false, 3322),
    };
    if digits.is_empty() || !digits.chars().all(|c| c.is_digit(radix)) {
        return Err(error("syntax", "Cannot convert text to BigInt: expected an integer"));
    }
    // stdlib/number's /^[+-]?\d/ guard also matches prefixed integers.
    if text.len() > (MAX_BITS as f64 * std::f64::consts::LOG10_2).ceil() as usize + 1 {
        return Err(size_error());
    }
    let digits = digits.trim_start_matches('0');
    let len = digits.len() as u64;
    Ok((digits, radix, negative, (len * scaled_bits).div_ceil(1000)))
}

fn read_digits(digits: &str, radix: u32, negative: bool) -> BigInt {
    let value = if digits.is_empty() {
        BigInt::ZERO
    } else {
        BigInt::parse_bytes(digits.as_bytes(), radix).expect("prevalidated BigInt digits")
    };
    if negative { -value } else { value }
}

impl Engine {
    fn big_work(&self, bits: u64, steps: u64) -> R<()> {
        self.step(usize::MAX, 0)?;
        let mut state = self.state.lock().unwrap();
        self.charge_steps(&mut state, usize::MAX, 0, steps)?;
        // Include results and bounded limb/carry scratch, not just retained bytes.
        self.admit(&mut state, 96 + (bits.div_ceil(8) as usize) * 4)
    }

    fn parse_big(&self, text: &str) -> R<Big> {
        self.charge_steps(&mut self.state.lock().unwrap(), usize::MAX, 0, (text.len() as u64).div_ceil(16))?;
        let (digits, radix, negative, bound) = integer_parts(text)?;
        // The library normalizes ASCII into a separate digit buffer first.
        self.reserve(digits.len())?;
        let words = bound.div_ceil(64);
        self.big_work(bound, if radix == 10 { words.pow(2).div_ceil(8) } else { words })?;
        Big::checked(read_digits(digits, radix, negative))
    }

    pub(super) fn bigint_call(&self, value: V) -> R<V> {
        let big = match value {
            V::BigInt(big) => big,
            V::Str(text) => self.parse_big(&text)?,
            V::Bool(value) => {
                self.big_work(1, 1)?;
                Big::checked(BigInt::from(u8::from(value)))?
            }
            V::Num(num) if num.is_finite() && num.fract() == 0.0 => {
                let bits = num.abs().to_bits() >> 52;
                self.big_work(bits.saturating_sub(1022), 1)?;
                Big::checked(BigInt::from_f64(num).expect("finite integer"))?
            }
            V::Num(_) => return Err(error("range", "BigInt requires a finite integer Number")),
            _ => return Err(error("type", "BigInt requires an integer Number, string, boolean or BigInt")),
        };
        Ok(V::BigInt(big))
    }

    pub(super) fn bigint_text(&self, big: &Big, radix: u32) -> R<String> {
        let bits = big.bits().max(1);
        let words = bits.div_ceil(64);
        self.big_work(bits * 2, if radix.is_power_of_two() { words } else { words.pow(2).div_ceil(8) })?;
        self.reserve(bits as usize + 1)?;
        Ok(big.0.to_str_radix(radix))
    }

    pub(super) fn bigint_wrap(&self, width: &V, value: &V, signed: bool, depth: usize) -> R<V> {
        let width = self.builtin_number(width, depth)?;
        let width = if width.is_nan() { 0.0 } else { width.trunc() };
        if !(0.0..=MAX_SAFE_INTEGER).contains(&width) {
            return Err(error("range", "BigInt width must be a nonnegative safe integer"));
        }
        // Unlike BigInt(value), these methods use ToBigInt, which rejects Numbers.
        let value = match value {
            V::BigInt(big) => big.clone(),
            V::Str(_) | V::Bool(_) => {
                let V::BigInt(big) = self.bigint_call(value.clone())? else { unreachable!() };
                big
            }
            _ => return Err(error("type", "BigInt wrapping requires a BigInt, string or boolean")),
        };
        let width = width as u64;
        if width > MAX_BITS {
            return if signed || !value.0.is_negative() {
                Ok(V::BigInt(value))
            } else {
                Err(size_error())
            };
        }
        self.big_work(value.bits().max(width + 1), value.bits().max(width).div_ceil(64))?;
        let modulus = BigInt::one() << width;
        let mut wrapped = value.0.as_ref() & (&modulus - 1u32);
        if signed && width != 0 && wrapped.bit(width - 1) {
            wrapped -= modulus;
        }
        Ok(V::BigInt(Big::checked(wrapped)?))
    }

    pub(super) fn bigint_method(&self, big: Big, name: &str, radix: &V, depth: usize) -> R<V> {
        match name {
            "valueOf" => Ok(V::BigInt(big)),
            "toString" => {
                let radix = if matches!(radix, V::Undefined) { 10.0 } else { self.builtin_number(radix, depth)?.trunc() };
                if !(2.0..=36.0).contains(&radix) {
                    return Err(error("range", "BigInt radix must be between 2 and 36"));
                }
                self.string(self.bigint_text(&big, radix as u32)?)
            }
            _ => Err(error("unsupported", "Unsupported BigInt method")),
        }
    }

    pub(super) fn bigint_adjust(&self, big: &Big, add: bool) -> R<V> {
        self.big_work(big.bits() + 1, big.bits().div_ceil(64))?;
        let n = big.0.as_ref();
        Ok(V::BigInt(Big::checked(if add { n + 1u32 } else { n - 1u32 })?))
    }

    pub(super) fn bigint_unary(&self, op: &str, big: &Big) -> R<V> {
        if op == "+" {
            return Err(error("type", "Unary plus is not supported for BigInt; use Number explicitly"));
        }
        self.big_work(big.bits() + 1, big.bits().div_ceil(64))?;
        let n = big.0.as_ref();
        Ok(V::BigInt(Big::checked(if op == "-" { -n } else { !n })?))
    }

    pub(super) fn bigint_binary(&self, op: &str, a: &V, b: &V) -> R<V> {
        if matches!(op, "==" | "!=" | "<" | "<=" | ">" | ">=") {
            let cmp = if matches!(op, "==" | "!=")
                && (matches!(a, V::Null | V::Undefined) || matches!(b, V::Null | V::Undefined))
            {
                None
            } else if let V::BigInt(x) = a {
                self.bigint_cmp(x, b)?
            } else if let V::BigInt(y) = b {
                self.bigint_cmp(y, a)?.map(Ordering::reverse)
            } else {
                unreachable!("BigInt operand required")
            };
            return Ok(V::Bool(match op {
                "==" => cmp == Some(Ordering::Equal),
                "!=" => cmp != Some(Ordering::Equal),
                "<" => cmp == Some(Ordering::Less),
                "<=" => cmp.is_some_and(Ordering::is_le),
                ">" => cmp == Some(Ordering::Greater),
                _ => cmp.is_some_and(Ordering::is_ge),
            }));
        }
        if op == ">>>" {
            return Err(error("type", "BigInt has no unsigned right shift; use >> instead"));
        }
        let (V::BigInt(a), V::BigInt(b)) = (a, b) else {
            return Err(error("type", "Cannot mix BigInt and other types in arithmetic"));
        };
        let (x, y) = (a.0.as_ref(), b.0.as_ref());
        let bits = x.bits().max(y.bits());
        let words = bits.div_ceil(64);
        let value = match op {
            "*" => self.bigint_mul(x, y)?,
            "**" => self.bigint_pow(x, y)?,
            "<<" | ">>" => self.bigint_shift(x, y, op == "<<")?,
            "/" | "%" => {
                if y.is_zero() { return Err(error("range", "BigInt division by zero")); }
                self.big_work(bits + 1, words.pow(2).div_ceil(8))?;
                if op == "/" { x / y } else { x % y }
            }
            "+" | "-" | "&" | "|" | "^" => {
                self.big_work(bits + 1, words)?;
                match op {
                    "+" => x + y,
                    "-" => x - y,
                    "&" => x & y,
                    "|" => x | y,
                    _ => x ^ y,
                }
            }
            _ => return Err(error("unsupported", "Unsupported BigInt operator")),
        };
        Ok(V::BigInt(Big::checked(value)?))
    }

    fn bigint_cmp(&self, x: &Big, other: &V) -> R<Option<Ordering>> {
        let number = match other {
            V::BigInt(y) => return Ok(Some(x.cmp_value(y))),
            V::Str(text) => return match self.parse_big(text) {
                Ok(y) => Ok(Some(x.cmp_value(&y))),
                Err(e) if e.kind == "syntax" => Ok(None),
                Err(e) => Err(e),
            },
            V::Num(n) => *n,
            V::Bool(b) => f64::from(u8::from(*b)),
            V::Null => 0.0,
            V::Undefined => f64::NAN,
            _ => return Err(error("type", "BigInt comparison requires primitive operands")),
        };
        if number.is_nan() { return Ok(None); }
        if number.is_infinite() {
            return Ok(Some(if number.is_sign_positive() { Ordering::Less } else { Ordering::Greater }));
        }
        let integer = number.trunc();
        self.big_work((integer.abs().to_bits() >> 52).saturating_sub(1022), 1)?;
        let integer_big = BigInt::from_f64(integer).expect("finite integer");
        Ok(Some(x.0.as_ref().cmp(&integer_big).then_with(|| {
            0.0f64.partial_cmp(&(number - integer)).expect("finite fraction")
        })))
    }

    fn bigint_mul(&self, x: &BigInt, y: &BigInt) -> R<BigInt> {
        let bits = if x.is_zero() || y.is_zero() { 0 } else { x.bits() + y.bits() };
        if bits > MAX_BITS + 2 { return Err(size_error()); }
        self.big_work(bits, (x.bits().div_ceil(64) * y.bits().div_ceil(64)).div_ceil(8))?;
        Ok(x * y)
    }

    fn bigint_pow(&self, x: &BigInt, exponent: &BigInt) -> R<BigInt> {
        if exponent.is_negative() { return Err(error("range", "BigInt exponent must be non-negative")); }
        if exponent.is_zero() || x.bits() <= 1 {
            self.big_work(1, 1)?;
            return Ok(if exponent.is_zero() { BigInt::one() }
                else if x.is_negative() && !exponent.bit(0) { BigInt::one() }
                else { x.clone() });
        }
        let mut exponent = exponent.to_u64().ok_or_else(size_error)?;
        if exponent == 1 { self.big_work(x.bits(), 1)?; return Ok(x.clone()); }
        if (x.bits() - 1).saturating_mul(exponent) >= MAX_BITS { return Err(size_error()); }
        self.big_work(x.bits(), 1)?;
        let mut base = x.clone();
        let mut result = BigInt::one();
        // Bound each intermediate before multiplying.
        loop {
            if exponent & 1 != 0 { result = self.bigint_mul(&result, &base)?; }
            exponent >>= 1;
            if exponent == 0 { return Ok(result); }
            base = self.bigint_mul(&base, &base)?;
        }
    }

    fn bigint_shift(&self, x: &BigInt, by: &BigInt, left: bool) -> R<BigInt> {
        let amount = by.magnitude().to_u64();
        if x.is_zero() || ((left == by.is_negative()) && amount.is_none_or(|n| n >= x.bits())) {
            self.big_work(1, 1)?;
            return Ok(BigInt::from(if x.is_negative() { -1 } else { 0 }));
        }
        if left != by.is_negative() {
            let shift = amount.ok_or_else(size_error)?;
            let bits = x.bits().saturating_add(shift);
            if shift >= MAX_BITS || bits > MAX_BITS + 1 { return Err(size_error()); }
            self.big_work(bits, bits.div_ceil(64))?;
            Ok(x << shift as usize)
        } else {
            self.big_work(x.bits(), x.bits().div_ceil(64))?;
            Ok(x >> amount.expect("bounded right shift") as usize)
        }
    }
}

impl Big {
    fn cmp_value(&self, other: &Self) -> Ordering {
        self.0.cmp(&other.0)
    }
}