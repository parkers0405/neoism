use super::{fault, Engine, R, V};
use num_bigint::BigUint;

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
            return Err(fault("unsupported", "Nondecimal Number formatting requires an integer", usize::MAX, false));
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