use super::{collection, fault, generator, Engine, R, V};
use num_bigint::{BigInt, Sign};
use num_traits::{ToPrimitive, Zero};

impl Engine {
    pub(super) async fn sum_precise(&self, source: V, depth: usize) -> R<V> {
        let source = match source {
            V::ByteCodec(id) => {
                if self.state.lock().unwrap().byte_codecs.elements(id).is_none() {
                    return Err(fault("type", "Math.sumPrecise requires an iterable, not a text codec", usize::MAX, false));
                }
                self.bytes_iterator(id, collection::Projection::Values, depth)?
            }
            source => source,
        };
        let mut array = match source {
            V::Array(id) => Some(self.array_snapshot(id)?.into_iter()),
            V::Collection(_) | V::CollectionIterator(_) => None,
            V::Generator(id) => {
                generator::check_consumer(self, id, false, usize::MAX)?;
                None
            }
            _ => return Err(fault("type", "Math.sumPrecise requires an array, Uint8Array, native collection or cursor, or synchronous generator", usize::MAX, false)),
        };
        // Finite binary64 values are integer multiples of 2^-1074. Even
        // usize::MAX inputs require fewer than 2,176 bits in the accumulator.
        self.reserve(4096)?;
        let mut sum = BigInt::zero();
        let mut negative_zero_only = true;
        let mut special = 0.0_f64;
        let mut index = 0;
        loop {
            self.checkpoint(0, depth).await?;
            let item = match source {
                V::Array(_) => array.as_mut().and_then(Iterator::next),
                V::Collection(id) => self.collection_next(id, &mut index, depth)?,
                V::CollectionIterator(id) => self.collection_iterator_advance(id, depth)?,
                V::Generator(id) => {
                    let (value, done) = generator::advance(self, id, depth + 1, false).await?;
                    (!done).then_some(value)
                }
                _ => unreachable!(),
            };
            let Some(item) = item else { break; };
            let V::Num(value) = item else {
                let error = fault("type", "Math.sumPrecise expects numbers", usize::MAX, false);
                return Err(if let V::Generator(id) = source {
                    self.close_generator_after_error(id, depth, error).await
                } else { error });
            };
            if !value.is_finite() {
                special += value;
            } else if value != 0.0 {
                self.charge_steps(&mut self.state.lock().unwrap(), 0, depth, 34)?;
                let bits = value.abs().to_bits();
                let exponent = bits >> 52;
                let significand = (bits & ((1 << 52) - 1)) | (u64::from(exponent != 0) << 52);
                let term = BigInt::from(significand) << exponent.saturating_sub(1);
                if value.is_sign_negative() { sum -= term; } else { sum += term; }
            }
            negative_zero_only &= value.to_bits() == (-0.0_f64).to_bits();
        }
        if !special.is_finite() { return Ok(V::Num(special)); }
        if sum.is_zero() { return Ok(V::Num(if negative_zero_only { -0.0 } else { 0.0 })); }
        let sign = u64::from(sum.sign() == Sign::Minus) << 63;
        let magnitude = sum.magnitude();
        let mut shift = magnitude.bits().saturating_sub(53);
        let mut top = (magnitude >> shift).to_u64().expect("at most 53 bits");
        if shift > 0 && magnitude.bit(shift - 1)
            && (top & 1 != 0 || magnitude.trailing_zeros().is_some_and(|zeros| zeros < shift - 1))
        {
            top += 1;
            if top == 1 << 53 { top >>= 1; shift += 1; }
        }
        let bits = if top < 1 << 52 {
            top
        } else if shift >= 2046 {
            f64::INFINITY.to_bits()
        } else {
            ((shift + 1) << 52) | (top & ((1 << 52) - 1))
        };
        Ok(V::Num(f64::from_bits(sign | bits)))
    }
}