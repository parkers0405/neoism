//! Presence metadata is confined to array storage. Value consumers (including
//! iterators, stringify and host-boundary validation) see ordinary undefined.
use super::*;

pub(super) type Masks = BTreeMap<usize, Vec<bool>>;

impl State {
    pub(super) fn hole(&self, id: usize, index: usize) -> bool {
        self.holes.get(&id).and_then(|m| m.get(index)).copied().unwrap_or(false)
    }
}

pub(super) fn valid_mask(mask: &[bool], values: &[V]) -> bool {
    mask.len() == values.len() && mask.iter().zip(values).all(|(hole, v)| !hole || matches!(v, V::Undefined))
}

pub(super) fn valid_heap(masks: &Masks, arrays: &[Vec<V>], allocated: usize) -> bool {
    let mut bytes = 0usize;
    masks.iter().all(|(id, mask)| {
        bytes = bytes.saturating_add(32).saturating_add(mask.len());
        bytes <= allocated && arrays.get(*id).is_some_and(|a| valid_mask(mask, a))
    })
}

impl Engine {
    pub(super) fn set_array_length(&self, id: usize, value: &V) -> R<()> {
        let n = if matches!(value, V::BigInt(_)) { value.number()? } else { self.builtin_number(value, 0)? };
        if n.fract() != 0.0 || !(0.0..=u32::MAX as f64).contains(&n) { return Err(fault("range", "Invalid array length", usize::MAX, false)); }
        let len = n as usize;
        let mut state = self.state.lock().unwrap();
        state.check_write("array", id, "length", true)?;
        let old = state.arrays[id].len();
        self.charge_steps(&mut state, 0, 0, old.abs_diff(len) as u64)?;
        if len > old {
            self.admit(&mut state, (len-old).saturating_mul(std::mem::size_of::<V>() + 64).saturating_add(len).saturating_add(128))?;
            state.arrays[id].try_reserve_exact(len-old).map_err(|_| fault("limit", "Array length allocation failed", usize::MAX, true))?;
            state.holes.entry(id).or_insert_with(|| vec![false; old]).resize(len,true);
            state.arrays[id].resize(len,V::Undefined);
        } else {
            state.arrays[id].truncate(len);
            if let Some(mask) = state.holes.get_mut(&id) { mask.truncate(len); }
        }
        Ok(())
    }

    pub(super) fn delete_index(&self, id: usize, index: usize) -> R<()> {
        let mut state = self.state.lock().unwrap();
        let len = state.arrays[id].len();
        if index < len {
            if !state.hole(id, index) { state.check_delete("array", id, &index.to_string())?; }
            if !state.holes.contains_key(&id) { self.admit(&mut state, len.saturating_add(128))?; }
            state.holes.entry(id).or_insert_with(|| vec![false; len])[index] = true;
            state.arrays[id][index] = V::Undefined;
        }
        Ok(())
    }

    pub(super) fn masked_array(&self, items: Vec<V>, mask: Vec<bool>) -> R<V> {
        let result = self.array(items)?;
        if !mask.is_empty() {
            let V::Array(id) = result else { unreachable!() };
            self.state.lock().unwrap().holes.insert(id, mask);
        }
        Ok(result)
    }
}