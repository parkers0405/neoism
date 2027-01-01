//! Ordered Thompson search with cancellation points inside a single search.
//! PikeVM's public find/captures calls do not expose an interrupt callback.
use super::*;
use regex_automata::{nfa::thompson::State, util::primitives::StateID, Span};

pub(super) fn allocation() -> Fault {
    error("limit", "RegExp working storage exceeds runtime allocation budget")
}

pub(super) fn grow(engine: &Engine, output: &mut String, bytes: usize) -> R<()> {
    if output.len().saturating_add(bytes) > engine.limits.allocation_limit() {
        return Err(allocation());
    }
    output.try_reserve(bytes).map_err(|_| allocation())
}

pub(super) fn room<T>(engine: &Engine, values: &mut Vec<T>, additional: usize) -> R<()> {
    if values.len().saturating_add(additional).saturating_mul(size_of::<T>()) > engine.limits.allocation_limit() {
        return Err(allocation());
    }
    values.try_reserve(additional).map_err(|_| allocation())
}

// Charge visited states, not the size of a hypothetical failed search. Batch
// the lock acquisitions without resetting explicit host policies per match.
pub(super) struct Meter<'a> {
    pub(super) engine: &'a Engine,
    pending: usize,
}

impl<'a> Meter<'a> {
    pub(super) fn new(engine: &'a Engine) -> Self { Self { engine, pending: 0 } }

    pub(super) fn visit(&mut self, n: usize) -> R<()> {
        self.pending = self.pending.saturating_add(n);
        if self.pending >= 1024 { self.flush()?; }
        Ok(())
    }

    pub(super) fn flush(&mut self) -> R<()> {
        let steps = std::mem::take(&mut self.pending).div_ceil(64);
        self.engine.step(0, 0)?;
        if steps > 1 {
            self.engine.charge_steps(&mut self.engine.state.lock().unwrap(), 0, 0, (steps - 1) as u64)?;
        }
        Ok(())
    }
}

type Thread = (StateID, Arc<Vec<Option<usize>>>);

pub(super) fn offsets<'a>(engine: &Engine, input: &str, units: bool, spans: impl Iterator<Item = &'a (usize, usize)>) -> R<BTreeMap<usize, usize>> {
    let mut map = BTreeMap::new();
    if units { return Ok(map); }
    for &(start, end) in spans {
        map.insert(start, 0);
        map.insert(end, 0);
    }
    let (mut previous, mut offset) = (0, 0);
    for (&boundary, value) in &mut map {
        engine.step(0, 0)?;
        offset += input[previous..boundary].encode_utf16().count();
        *value = offset;
        previous = boundary;
    }
    Ok(map)
}

#[derive(Default)]
pub(super) struct Cache {
    seen: Vec<usize>,
    generation: usize,
    current: Vec<Thread>,
    next: Vec<Thread>,
}

impl Cache {
    pub(super) fn search(&mut self, engine: &Engine, re: &PikeVM, input: Input<'_>, groups: &mut [Option<Span>]) -> R<()> {
        let nfa = re.get_nfa();
        let bytes = input.haystack();
        let slots = groups.len() * 2;
        let mut meter = Meter::new(engine);
        let fresh = Arc::new(vec![None; slots]);
        self.current.clear();
        self.next.clear();
        self.seen.resize(nfa.states().len(), 0);
        groups.fill(None);
        // Earlier starts and the first branch of a union have priority. A
        // match discards only lower-priority threads, preserving greediness.
        for at in input.start()..=input.end() {
            self.generation += 1;
            let boundary = bytes.get(at).is_none_or(|b| b & 0xc0 != 0x80);
            if groups[0].is_none() && boundary && (at == input.start() || input.get_anchored() == Anchored::No) {
                self.current.push((nfa.start_anchored(), fresh.clone()));
            }
            self.current.reverse();
            while let Some((id, mut caps)) = self.current.pop() {
                meter.visit(1)?;
                if self.seen[id.as_usize()] == self.generation { continue; }
                self.seen[id.as_usize()] = self.generation;
                let target = match nfa.state(id) {
                    State::Fail => continue,
                    State::Match { .. } => {
                        if !boundary { continue; }
                        for (out, pair) in groups.iter_mut().zip(caps.chunks_exact(2)) {
                            *out = pair[0].zip(pair[1]).map(|(start,end)| Span { start,end });
                        }
                        self.current.clear();
                        break;
                    }
                    State::Capture { slot, next, .. } => {
                        if slot.as_usize() < slots {
                            if Arc::strong_count(&caps) > 1 { meter.visit(slots)?; }
                            Arc::make_mut(&mut caps)[slot.as_usize()] = Some(at);
                        }
                        self.current.push((*next, caps));
                        continue;
                    }
                    State::Look { look, next } => {
                        if nfa.look_matcher().matches(*look, bytes, at) { self.current.push((*next, caps)); }
                        continue;
                    }
                    State::BinaryUnion { alt1, alt2 } => {
                        self.current.push((*alt2, caps.clone()));
                        self.current.push((*alt1, caps));
                        continue;
                    }
                    State::Union { alternates } => {
                        room(engine, &mut self.current, alternates.len())?;
                        for &next in alternates.iter().rev() { self.current.push((next, caps.clone())); }
                        continue;
                    }
                    State::ByteRange { trans } => trans.matches(bytes, at).then_some(trans.next),
                    State::Sparse(trans) => trans.matches(bytes, at),
                    State::Dense(trans) => trans.matches(bytes, at),
                };
                if let Some(next) = target { self.next.push((next, caps)); }
            }
            if self.next.is_empty() && (groups[0].is_some() || input.get_anchored() == Anchored::Yes) { break; }
            std::mem::swap(&mut self.current, &mut self.next);
        }
        meter.flush()
    }
}