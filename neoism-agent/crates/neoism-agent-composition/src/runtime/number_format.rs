use super::{fault, Engine, R, V};
use num_bigint::BigUint;

pub(super) fn pow(base: f64, exponent: f64) -> f64 {
    if exponent.is_nan() || (base.abs() == 1.0 && exponent.is_infinite()) { return f64::NAN; }
    if exponent.abs() == 0.5 {
        let root = if base == 0.0 || base.is_infinite() { base.abs() } else { base.sqrt() };
        return if exponent > 0.0 { root } else { root.recip() };
    }
    if exponent.fract() == 0.0 && (0.0..=1000.0).contains(&exponent) {
        let (mut n, mut factor, mut result) = (exponent as u32, base, 1.0);
        while n != 0 {
            if n & 1 != 0 { result *= factor; }
            n >>= 1;
            factor *= factor;
        }
        return result;
    }
    base.powf(exponent)
}

pub(super) fn hypot(values: &[f64]) -> f64 {
    if values.iter().any(|v| v.is_infinite()) { return f64::INFINITY; }
    if values.iter().any(|v| v.is_nan()) { return f64::NAN; }
    match values {
        [] => 0.0,
        [a] => a.abs(),
        [a, b] => a.hypot(*b),
        [a, b, c] => {
            let scale = a.abs().max(b.abs()).max(c.abs());
            if scale == 0.0 { return 0.0; }
            let (a, b, c) = (a / scale, b / scale, c / scale);
            scale * (a * a + b * b + c * c).sqrt()
        }
        _ => {
            let (mut scale, mut sum) = (0.0_f64, 0.0_f64);
            for &value in values {
                if value.abs() > scale {
                    let ratio = scale / value;
                    sum = sum.mul_add(ratio * ratio, 1.0);
                    scale = value.abs();
                } else if scale != 0.0 {
                    let ratio = value / scale;
                    sum = ratio.mul_add(ratio, sum);
                }
            }
            scale * sum.sqrt()
        }
    }
}

impl Engine {
    pub(super) fn number_to_string(&self, value: f64, radix: &V, depth: usize) -> R<V> {
        let radix = if matches!(radix, V::Undefined) { 10.0 } else { self.builtin_number(radix, depth)?.trunc() };
        if !(2.0..=36.0).contains(&radix) {
            return Err(fault("range", "Number radix must be between 2 and 36", usize::MAX, false));
        }
        if radix == 10.0 || !value.is_finite() || value == 0.0 {
            return self.number_significant(value, &V::Undefined, false, depth);
        }
        if value.fract() != 0.0 {
            self.reserve(8192)?;
            let radix = radix as u32;
            let magnitude = value.abs();
            let mut integer = magnitude as u64;
            // In units of 2^-1075 even half the smallest binary64 spacing is integral.
            let fixed = |x: f64| {
                let (m, e) = binary_parts(x);
                BigUint::from(m) << (1075 + e) as usize
            };
            let one = BigUint::from(1u8) << 1075usize;
            let mask = &one - 1u8;
            let exact = fixed(magnitude);
            let mut lo = (&exact - fixed(f64::from_bits(magnitude.to_bits() - 1))) >> 1usize;
            let mut hi = (fixed(f64::from_bits(magnitude.to_bits() + 1)) - &exact) >> 1usize;
            let mut rem = &exact & &mask;
            let mut digits = Vec::<u8>::new();
            let mut odd = integer & 1 != 0;
            loop {
                self.step(0, depth)?;
                let twice = &rem << 1usize;
                let up = twice > one || (twice == one && odd);
                if up && &rem + &hi > one {
                    while digits.last() == Some(&((radix - 1) as u8)) { digits.pop(); }
                    if let Some(d) = digits.last_mut() { *d += 1; } else { integer += 1; }
                    break;
                }
                if !up && rem < lo { while digits.last() == Some(&0) { digits.pop(); } break; }
                rem *= radix;
                let d = (&rem >> 1075usize).to_u32_digits().first().copied().unwrap_or(0) as u8;
                digits.push(d);
                odd = (radix % 2 == 1 && odd) ^ (d % 2 == 1);
                rem &= &mask;
                lo *= radix; hi *= radix;
            }
            let mut output = BigUint::from(integer).to_str_radix(radix);
            if value < 0.0 { output.insert(0, '-'); }
            if !digits.is_empty() { output.push('.'); output.extend(digits.into_iter().map(|d| char::from_digit(d.into(), radix).unwrap())); }
            return self.string(output);
        }
        self.reserve(4096)?;
        let (significand, exponent) = binary_parts(value);
        let work = (53 + exponent).max(1) as u64;
        self.charge_steps(&mut self.state.lock().unwrap(), 0, depth, work)?;
        let integer = if exponent >= 0 {
            BigUint::from(significand) << exponent as usize
        } else {
            BigUint::from(significand >> (-exponent) as usize)
        };
        let mut output = integer.to_str_radix(radix as u32);
        if value < 0.0 { output.insert(0, '-'); }
        self.string(output)
    }

    pub(super) fn number_significant(&self, value: f64, digits: &V, exponential: bool, depth: usize) -> R<V> {
        let explicit = !matches!(digits, V::Undefined);
        let digits = self.builtin_number(digits, depth)?;
        let digits = if digits.is_nan() { 0.0 } else { digits.trunc() };
        if !value.is_finite() {
            return self.string(if value.is_nan() { "NaN" } else if value.is_sign_negative() { "-Infinity" } else { "Infinity" }.into());
        }
        if explicit && !((if exponential { 0.0 } else { 1.0 })..=100.0).contains(&digits) {
            return Err(fault("range", "Number formatting precision is out of range", usize::MAX, false));
        }
        let count = digits as usize + usize::from(exponential);
        let (decimal, exponent) = if explicit && value != 0.0 {
            // Every binary64 value has a finite decimal expansion. Its first
            // discarded digit decides rounding without an intermediate float.
            let (significand, binary_exponent) = binary_parts(value);
            let scale = (-binary_exponent).max(0) as u32;
            self.reserve(8192)?;
            self.charge_steps(&mut self.state.lock().unwrap(), 0, depth, 32 + u64::from(scale) + count as u64)?;
            let mut exact = BigUint::from(significand);
            if scale == 0 {
                exact <<= binary_exponent as usize;
            } else {
                exact *= BigUint::from(5u32).pow(scale);
            }
            let mut decimal = exact.to_str_radix(10).into_bytes();
            let mut exponent = decimal.len() as i32 - 1 - scale as i32;
            let round_up = decimal.get(count).is_some_and(|digit| *digit >= b'5');
            decimal.resize(count, b'0');
            if round_up {
                if let Some(index) = decimal.iter().rposition(|digit| *digit != b'9') {
                    decimal[index] += 1;
                    decimal[index + 1..].fill(b'0');
                } else {
                    decimal.fill(b'0');
                    decimal[0] = b'1';
                    exponent += 1;
                }
            }
            (String::from_utf8(decimal).expect("decimal digits"), exponent)
        } else if explicit {
            self.reserve(512)?;
            ("0".repeat(count), 0)
        } else {
            self.reserve(512)?;
            let shortest = format!("{:e}", value.abs());
            let (mantissa, exponent) = shortest.split_once('e').expect("exponential format");
            (mantissa.replace('.', ""), exponent.parse::<i32>().expect("decimal exponent"))
        };
        let mut output = String::new();
        if value < 0.0 { output.push('-'); }
        if exponential || exponent < -6 || exponent >= if explicit { count as i32 } else { 21 } {
            output.push_str(&decimal[..1]);
            if decimal.len() > 1 {
                output.push('.');
                output.push_str(&decimal[1..]);
            }
            output.push('e');
            if exponent >= 0 { output.push('+'); }
            output.push_str(&exponent.to_string());
        } else if exponent < 0 {
            output.push_str("0.");
            output.extend(std::iter::repeat_n('0', (-exponent - 1) as usize));
            output.push_str(&decimal);
        } else {
            let integer_len = exponent as usize + 1;
            if integer_len >= decimal.len() {
                output.push_str(&decimal);
                output.extend(std::iter::repeat_n('0', integer_len - decimal.len()));
            } else {
                output.push_str(&decimal[..integer_len]);
                output.push('.');
                output.push_str(&decimal[integer_len..]);
            }
        }
        self.string(output)
    }

    pub(super) fn number_to_fixed(&self, value: f64, digits: &V, depth: usize) -> R<V> {
        let digits = self.builtin_number(digits, depth)?;
        let digits = if digits.is_nan() { 0.0 } else { digits.trunc() };
        if !(0.0..=100.0).contains(&digits) {
            return Err(fault("range", "toFixed precision must be between 0 and 100", usize::MAX, false));
        }
        if !value.is_finite() {
            return self.string(if value.is_nan() { "NaN" } else if value.is_sign_negative() { "-Infinity" } else { "Infinity" }.into());
        }
        self.reserve(1024)?;
        if value.abs() >= 1e21 {
            let formatted = format!("{value:e}");
            let (mantissa, exponent) = formatted.split_once('e').expect("exponential format");
            return self.string(format!("{mantissa}e+{exponent}"));
        }

        // Scale the exact binary rational before rounding; multiplying in
        // binary64 first would introduce a second rounding step.
        let digits = digits as usize;
        self.charge_steps(&mut self.state.lock().unwrap(), 0, depth, 16 + digits as u64)?;
        let (significand, exponent) = binary_parts(value);
        let exponent = exponent + digits as i32;
        let scaled = BigUint::from(significand) * BigUint::from(5u32).pow(digits as u32);
        let rounded = if exponent < 0 {
            let shift = (-exponent) as u64;
            let round_up = scaled.bit(shift - 1);
            (scaled >> shift) + u32::from(round_up)
        } else {
            scaled << exponent as u64
        };
        let decimal = rounded.to_str_radix(10);
        let mut output = String::new();
        if value < 0.0 { output.push('-'); }
        if digits == 0 {
            output.push_str(&decimal);
        } else if decimal.len() <= digits {
            output.push_str("0.");
            output.extend(std::iter::repeat_n('0', digits - decimal.len()));
            output.push_str(&decimal);
        } else {
            let (integer, fraction) = decimal.split_at(decimal.len() - digits);
            output.push_str(integer);
            output.push('.');
            output.push_str(fraction);
        }
        self.string(output)
    }
}

fn binary_parts(value: f64) -> (u64, i32) {
    let bits = value.abs().to_bits();
    let exponent = (bits >> 52) as i32;
    ((bits & ((1 << 52) - 1)) | (u64::from(exponent != 0) << 52), exponent.max(1) - 1075)
}