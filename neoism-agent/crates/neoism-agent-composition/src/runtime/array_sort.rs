//! Bottom-up stable merge sort with a checkpointable cursor at each comparison.
use super::*;

#[derive(Clone, Serialize, Deserialize)]
pub(super) struct Merge {
    width: usize,
    start: usize,
    left: usize,
    right: usize,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    numeric: bool,
}

pub(super) fn invalid() -> Fault {
    fault("checkpoint", "Invalid SillyScript toSorted progress", usize::MAX, true)
}

impl Merge {
    pub(super) fn capture_bytes(engine: &Engine, id: usize, depth: usize) -> R<(Vec<V>, Vec<V>, Self)> {
        let items = engine.byte_values(id, depth)?;
        engine.reserve(items.len().saturating_mul(64).saturating_add(64))?;
        let scratch = vec![V::Undefined; items.len()];
        let cursor = Self { width: 1, start: 0, left: 0, right: 1.min(items.len()), numeric: false };
        Ok((items, scratch, cursor))
    }

    pub(super) fn valid_byte_comparison(&self, items: &[V], scratch: &[V], in_flight: bool) -> bool {
        let byte = |v: &V| matches!(v, V::Num(n) if (0.0..=255.0).contains(n) && n.fract() == 0.0);
        if self.numeric { return false; }
        if items.len() < 2 {
            return !in_flight && self.width == 1 && self.start == 0 && self.left == 0 && self.right == items.len()
                && items.len() == scratch.len() && items.iter().all(byte) && scratch.iter().all(|v| matches!(v, V::Undefined));
        }
        let Ok((mid, end, write)) = self.position(items.len(), scratch.len()) else { return false; };
        if in_flight && (self.left == mid || self.right == end) { return false; }
        items.iter().enumerate().all(|(i, v)| {
            let moved = i < self.left || (mid..self.right).contains(&i);
            if moved { matches!(v, V::Undefined) } else { byte(v) }
        }) && scratch.iter().enumerate().all(|(i, v)| {
            if i < write { byte(v) } else { matches!(v, V::Undefined) }
        })
    }

    pub(super) fn capture(engine: &Engine, array: usize, comparator: &V, in_place: bool, depth: usize) -> R<(Vec<V>, Vec<V>, Self)> {
        if !matches!(comparator, V::Undefined | V::Function(..) | V::Builtin(_) | V::Method(..) | V::Tool(_) | V::Resolver { .. }) {
            return Err(fault("type", "toSorted comparator must be callable or undefined", usize::MAX, false));
        }
        let items = {
            let mut state = engine.state.lock().unwrap();
            let len = state.arrays[array].len();
            // Reserve both fixed-size buffers and account for owned capability clones.
            engine.charge_steps(&mut state, 0, depth, len as u64)?;
            let bytes = state.arrays[array].iter().fold(len.saturating_mul(128).saturating_add(64), |bytes, value| {
                bytes.saturating_add(literal_spread::owned_clone_bytes(value))
            });
            engine.admit(&mut state, bytes)?;
            state.arrays[array].clone()
        };
        let scratch = vec![V::Undefined; items.len()];
        let numeric = in_place && matches!(comparator, V::Undefined)
            && items.iter().all(|value| matches!(value, V::Num(_) | V::Undefined));
        let cursor = Self { width: 1, start: 0, left: 0, right: 1.min(items.len()), numeric };
        Ok((items, scratch, cursor))
    }

    fn position(&self, len: usize, scratch_len: usize) -> R<(usize, usize, usize)> {
        let stride = self.width.saturating_mul(2);
        if len != scratch_len || !self.width.is_power_of_two() || self.width >= len
            || self.start >= len || self.start % stride != 0
        {
            return Err(invalid());
        }
        let mid = self.start.saturating_add(self.width).min(len);
        let end = self.start.saturating_add(stride).min(len);
        if !(self.start..=mid).contains(&self.left) || !(mid..=end).contains(&self.right) {
            return Err(invalid());
        }
        let write = self.left + (self.right - mid);
        Ok((mid, end, write))
    }

    pub(super) fn next_args(
        &mut self, engine: &Engine, items: &mut Vec<V>, scratch: &mut Vec<V>, comparator: &V, depth: usize,
    ) -> R<Option<Vec<V>>> {
        let len = items.len();
        while self.width < len {
            let (mid, end, write) = self.position(len, scratch.len())?;
            if write == end {
                // All source slots in a completed pass have been moved out, so the
                // old input is already an empty scratch buffer for the next pass.
                if end == len {
                    std::mem::swap(items, scratch);
                    self.width = self.width.saturating_mul(2);
                    self.start = 0;
                } else {
                    self.start = end;
                }
                self.left = self.start;
                self.right = self.start.saturating_add(self.width).min(len);
                continue;
            }

            // One step per moved slot, including tail copies and comparisons
            // that don't call user code. A suspended comparison is paid for here.
            engine.step(0, depth)?;
            let take_right = if self.left == mid {
                true
            } else if self.right == end || matches!(items[self.right], V::Undefined) {
                false
            } else if matches!(items[self.left], V::Undefined) {
                true
            } else if matches!(comparator, V::Undefined) {
                if self.numeric {
                    let (V::Num(left), V::Num(right)) = (&items[self.left], &items[self.right]) else { return Err(invalid()); };
                    !right.is_nan() && (left.is_nan() || left > right)
                } else {
                    default_after(engine, &items[self.left], &items[self.right], depth)?
                }
            } else {
                let a = &items[self.left];
                let b = &items[self.right];
                engine.reserve(128usize.saturating_add(literal_spread::owned_clone_bytes(a))
                    .saturating_add(literal_spread::owned_clone_bytes(b))
                    .saturating_add(literal_spread::owned_clone_bytes(comparator)))?;
                return Ok(Some(vec![a.clone(), b.clone()]));
            };
            self.move_one(items, scratch, write, take_right);
        }
        Ok(None)
    }

    pub(super) fn accept(&mut self, engine: &Engine, items: &mut [V], scratch: &mut [V], result: V, depth: usize) -> R<()> {
        let (mid, end, write) = self.position(items.len(), scratch.len())?;
        if self.left == mid || self.right == end {
            return Err(invalid());
        }
        // The usual call machinery may return a promise, but this method never
        // awaits it (not even a settled promise). Numeric conversion rejects it.
        if let V::Str(text) = &result {
            charge_text(engine, text.len(), depth)?;
        }
        let take_right = !matches!(result, V::Undefined) && result.number()? > 0.0;
        self.move_one(items, scratch, write, take_right);
        Ok(())
    }

    fn move_one(&mut self, items: &mut [V], scratch: &mut [V], write: usize, take_right: bool) {
        // Left wins ties, including NaN, signed zero, and identical default keys.
        let index = if take_right { &mut self.right } else { &mut self.left };
        scratch[write] = std::mem::replace(&mut items[*index], V::Undefined);
        *index += 1;
    }
}

fn charge_text(engine: &Engine, bytes: usize, depth: usize) -> R<()> {
    engine.charge_steps(&mut engine.state.lock().unwrap(), 0, depth, bytes.div_ceil(64) as u64)
}

fn default_after(engine: &Engine, left: &V, right: &V, depth: usize) -> R<bool> {
    fn key<'a>(engine: &Engine, value: &'a V) -> R<Cow<'a, str>> {
        match value {
            V::Str(s) => Ok(Cow::Borrowed(s.as_str())),
            _ => engine.text(value).map(Cow::Owned),
        }
    }

    let left = key(engine, left)?;
    let right = key(engine, right)?;
    charge_text(engine, left.len().min(right.len()), depth)?;
    Ok(left.encode_utf16().cmp(right.encode_utf16()).is_gt())
}