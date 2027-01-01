use super::*;
use crate::lower::BindingKey;
use std::collections::BTreeSet;

pub(super) fn parameter_args(parameters: &lower::ParameterPatterns, mut args: Vec<V>) -> VecDeque<V> {
    if parameters.rest.is_none() {
        args.truncate(parameters.items.len());
    }
    args.into()
}

pub(super) fn bind_parameter_rest(
    engine: &Engine, env: usize, name: &str, args: VecDeque<V>, depth: usize,
) -> R<()> {
    engine.step(usize::MAX, depth)?;
    {
        let mut state = engine.state.lock().unwrap();
        engine.charge_steps(&mut state, usize::MAX, depth, args.len() as u64)?;
        engine.admit(&mut state, args.len().saturating_mul(64))?;
    }
    // Move the remaining arguments into a fresh array without copying their referents.
    let value = engine.array(args.into_iter().collect())?;
    engine.bind(env, name, value, false)
}

// Each container remembers its arena handle and which child was entered, not
// the values of unread siblings. A key or default can mutate the source before
// those siblings (including rest) are read.
#[derive(Clone, Serialize, Deserialize)]
pub(super) enum Parent {
    Object { id: usize, next: usize },
    Array { id: usize, next: usize },
    Default,
    ComputedObject {
        id: usize,
        next: usize,
        // When waiting for a key, next still names that property's slot.
        pending: bool,
        // Only computed keys need to be retained; static ones remain in the AST.
        resolved: Vec<Arc<String>>,
    },
    Member(MemberPhase),
}

#[derive(Clone, Serialize, Deserialize)]
pub(super) enum MemberPhase {
    Base,
    Key(V),
    Default(Reference),
}

pub(super) fn matches_source(path: &[Parent], source: &V) -> bool {
    match (path.first(), source) {
        (Some(Parent::Array { id, .. }), V::Array(source))
        | (Some(Parent::Object { id, .. } | Parent::ComputedObject { id, .. }), V::Object(source)) => id == source,
        _ => false,
    }
}

const RESOLVED_KEY_BYTES: usize = 64;

enum Next<'a> {
    Child(&'a Pattern, V),
    Pending(&'a Expr, usize),
}

pub(super) struct Walk<'a> {
    current: &'a Pattern,
    parents: Vec<(&'a Pattern, Parent)>,
    depth: usize,
    // A bare for-of member has no containing pattern from which to extract a value.
    root_member_value: Option<V>,
}

impl<'a> Walk<'a> {
    pub(super) fn new(current: &'a Pattern, depth: usize) -> Self {
        Self { current, parents: Vec::new(), depth, root_member_value: None }
    }

    // A saved walk is stopped immediately before applying an operand result.
    pub(super) fn restore(
        root: &'a Pattern, depth: usize, path: &[Parent], state: &State, max_depth: usize,
    ) -> Option<(Self, &'a Expr, usize)> {
        Self::restore_with_root_member(root, depth, path, state, max_depth, None)
    }

    pub(super) fn restore_for_of_assignment(
        root: &'a Pattern, depth: usize, path: &[Parent], state: &State, max_depth: usize, source: &V,
    ) -> Option<(Self, &'a Expr, usize)> {
        if matches!(root, Pattern::Member(_)) {
            // The enclosing loop already checkpointed this exact iteration value.
            Self::restore_with_root_member(root, depth, path, state, max_depth, Some(source.clone()))
        } else if matches_source(path, source) {
            Self::restore(root, depth, path, state, max_depth)
        } else {
            None
        }
    }

    fn restore_with_root_member(
        root: &'a Pattern, depth: usize, path: &[Parent], state: &State, max_depth: usize, root_member_value: Option<V>,
    ) -> Option<(Self, &'a Expr, usize)> {
        let mut eval_depth = depth.checked_add(path.len())?;
        if eval_depth >= max_depth.min(crate::VALUE_DEPTH) {
            return None;
        }
        let mut walk = Self::new(root, depth);
        walk.root_member_value = root_member_value;
        let mut expression = None;
        let mut retained_bytes = 0usize;
        for (position, parent) in path.iter().enumerate() {
            let last = position + 1 == path.len();
            let pattern = walk.current;
            walk.current = match (pattern, parent) {
                (Pattern::Default(child, expr), Parent::Default) => {
                    if pattern.member_target().is_some() { return None; }
                    if last { expression = Some(expr); }
                    child
                }
                (Pattern::Object(items) | Pattern::ObjectRest(items, _), Parent::Object { id, next }) => {
                    state.objects.get(*id)?;
                    let index = next.checked_sub(1)?;
                    if index == items.len() { pattern.rest()? } else { &items.get(index)?.1 }
                }
                (Pattern::ComputedObject(items, _), Parent::ComputedObject { id, next, pending, resolved }) => {
                    state.objects.get(*id)?;
                    let seen = &items[..(*next).min(items.len())];
                    if seen.iter().filter(|(key, _)| matches!(key, BindingKey::Computed(_))).count() != resolved.len() {
                        return None;
                    }
                    for key in resolved {
                        if blocked(key) { return None; }
                        retained_bytes = retained_bytes.checked_add(RESOLVED_KEY_BYTES)?.checked_add(key.len())?;
                    }
                    if retained_bytes > state.allocated { return None; }
                    if *pending {
                        let (BindingKey::Computed(expr), _) = items.get(*next)? else { return None; };
                        if !last { return None; }
                        expression = Some(expr);
                        pattern
                    } else {
                        let index = next.checked_sub(1)?;
                        if index == items.len() { pattern.rest()? } else { &items.get(index)?.1 }
                    }
                }
                (Pattern::Array(items) | Pattern::ArrayRest(items, _), Parent::Array { id, next }) => {
                    state.arrays.get(*id)?;
                    let index = next.checked_sub(1)?;
                    if index == items.len() { pattern.rest()? } else { items.get(index)?.as_ref()? }
                }
                (_, Parent::Member(phase)) if last => {
                    if position == 0 {
                        walk.root_member_value.as_ref()?;
                    } else if !matches!(path[position - 1], Parent::Object { .. } | Parent::Array { .. }
                        | Parent::ComputedObject { pending: false, .. }) {
                        return None;
                    }
                    let (target, init) = pattern.member_target()?;
                    let E::Member(base, key) = &target.kind else { return None; };
                    expression = Some(match phase {
                        MemberPhase::Base => base.as_ref(),
                        MemberPhase::Key(value) if continuation::valid_saved_value(value, state, max_depth) => key.as_ref(),
                        MemberPhase::Default(reference) if valid_member_reference(reference, state) => init?,
                        _ => return None,
                    });
                    if !matches!(phase, MemberPhase::Default(_)) && init.is_some() {
                        eval_depth = eval_depth.checked_add(1)?;
                        if eval_depth >= max_depth.min(crate::VALUE_DEPTH) { return None; }
                    }
                    pattern
                }
                _ => return None,
            };
            walk.parents.push((pattern, parent.clone()));
        }
        Some((walk, expression?, eval_depth))
    }

    pub(super) fn save(self) -> Vec<Parent> {
        self.parents.into_iter().map(|(_, parent)| parent).collect()
    }

    pub(super) fn advance(
        &mut self, engine: &Engine, env: usize, value: V, constant: bool, at: usize,
    ) -> R<Option<(&'a Expr, usize)>> {
        self.advance_with_mode(engine, env, value, PatternMode::Declare(constant), at)
    }

    pub(super) fn advance_with_mode(
        &mut self, engine: &Engine, env: usize, value: V, mode: PatternMode, at: usize,
    ) -> R<Option<(&'a Expr, usize)>> {
        let mut next = if matches!(self.parents.last(), Some((_, Parent::Member(_)))) {
            if !matches!(mode, PatternMode::Assign) {
                return Err(fault("unsupported", "Member target in a binding declaration", at, false));
            }
            if let Some(pending) = self.resume_member(engine, value, at)? {
                return Ok(Some(pending));
            }
            self.next(engine, at)?
        } else if matches!(self.parents.last(), Some((_, Parent::ComputedObject { pending: true, .. }))) {
            engine.step(at, self.depth + self.parents.len())?;
            let Some((pattern, Parent::ComputedObject { id, next, mut resolved, .. })) = self.parents.pop() else { unreachable!() };
            let Pattern::ComputedObject(items, _) = pattern else { unreachable!() };
            let key = engine.text(&value)?;
            if blocked(&key) {
                return Err(fault("security", "Prototype access is forbidden", at, false));
            }
            // Conversion already admitted the string; now admit the Arc and vector slot.
            engine.reserve(RESOLVED_KEY_BYTES)?;
            resolved.push(Arc::new(key));
            self.parents.push((pattern, Parent::ComputedObject { id, next: next + 1, pending: false, resolved }));
            Some(self.enter_child(engine, &items[next].1, at)?)
        } else {
            Some(Next::Child(self.current, value))
        };
        while let Some(entry) = next {
            let (pattern, value) = match entry {
                Next::Child(child, value) => (child, value),
                Next::Pending(expr, depth) => return Ok(Some((expr, depth))),
            };
            self.current = pattern;
            let depth = self.depth + self.parents.len();
            engine.step(at, depth)?;
            match pattern {
                Pattern::Name(name) => match mode {
                    PatternMode::Declare(constant) => engine.bind(env, name, value, constant)?,
                    PatternMode::Assign => {
                        if lower::reserved(name) || blocked(name) {
                            return Err(fault("security", "Invalid destructuring assignment binding", at, false));
                        }
                        engine.set(env, name, value).map_err(|mut error| {
                            error.at.get_or_insert(at);
                            error
                        })?;
                    }
                },
                Pattern::Default(child, expr) => {
                    self.parents.push((pattern, Parent::Default));
                    self.current = child;
                    if matches!(value, V::Undefined) {
                        return Ok(Some((expr, depth + 1)));
                    }
                    next = Some(Next::Child(child, value));
                    continue;
                }
                Pattern::Object(_) | Pattern::ObjectRest(..) => {
                    let V::Object(id) = value else {
                        return Err(fault("type", "Object binding pattern requires an object", at, false));
                    };
                    self.parents.push((pattern, Parent::Object { id, next: 0 }));
                }
                Pattern::ComputedObject(..) => {
                    let V::Object(id) = value else {
                        return Err(fault("type", "Object binding pattern requires an object", at, false));
                    };
                    self.parents.push((pattern, Parent::ComputedObject { id, next: 0, pending: false, resolved: Vec::new() }));
                }
                Pattern::Array(_) | Pattern::ArrayRest(..) => {
                    let V::Array(id) = value else {
                        return Err(fault("type", "Array binding pattern requires an array", at, false));
                    };
                    self.parents.push((pattern, Parent::Array { id, next: 0 }));
                }
                Pattern::Member(_) if self.parents.is_empty() && matches!(mode, PatternMode::Assign) => {
                    self.root_member_value = Some(value);
                    let Next::Pending(expr, depth) = self.enter_child(engine, pattern, at)? else { unreachable!() };
                    return Ok(Some((expr, depth)));
                }
                Pattern::Member(_) => return Err(fault("unsupported", "Invalid destructuring member target", at, false)),
            }
            next = self.next(engine, at)?;
        }
        Ok(None)
    }

    fn enter_child(&mut self, engine: &Engine, child: &'a Pattern, at: usize) -> R<Next<'a>> {
        let depth = self.depth + self.parents.len();
        if let Some((target, init)) = child.member_target() {
            let E::Member(base, _) = &target.kind else {
                return Err(fault("unsupported", "Invalid destructuring member target", at, false));
            };
            // For nested targets, keep the source slot unread until both member operands have run.
            let target_depth = depth + usize::from(init.is_some());
            if init.is_some() { engine.step(at, depth)?; }
            engine.step(target.at, target_depth)?;
            engine.reserve(128)?;
            self.parents.push((child, Parent::Member(MemberPhase::Base)));
            Ok(Next::Pending(base, target_depth + 1))
        } else {
            Ok(Next::Child(child, self.extract(engine, at)?))
        }
    }

    fn resume_member(&mut self, engine: &Engine, value: V, at: usize) -> R<Option<(&'a Expr, usize)>> {
        let Some((child, Parent::Member(phase))) = self.parents.pop() else { unreachable!() };
        let (target, init) = child.member_target().expect("member pattern");
        let E::Member(_, key) = &target.kind else { unreachable!() };
        let depth = self.depth + self.parents.len();
        engine.step(target.at, depth)?;
        match phase {
            MemberPhase::Base => {
                self.parents.push((child, Parent::Member(MemberPhase::Key(value))));
                return Ok(Some((key, depth + usize::from(init.is_some()) + 1)));
            }
            MemberPhase::Key(base) => {
                let reference = engine.member_reference(target.at, base, value)?;
                let value = match self.root_member_value.take() {
                    Some(value) => value,
                    None => self.extract(engine, at)?,
                };
                if let Some(init) = init.filter(|_| matches!(value, V::Undefined)) {
                    self.parents.push((child, Parent::Member(MemberPhase::Default(reference))));
                    return Ok(Some((init, depth + 1)));
                }
                engine.put_reference(reference, value)?;
            }
            MemberPhase::Default(reference) => engine.put_reference(reference, value)?,
        }
        Ok(None)
    }

    fn extract(&self, engine: &Engine, at: usize) -> R<V> {
        let depth = self.depth + self.parents.len();
        match self.parents.last().expect("source slot") {
            (Pattern::Object(items) | Pattern::ObjectRest(items, _), Parent::Object { id, next }) => {
                if let Some((key, _)) = items.get(next - 1) {
                    object_value(engine, *id, key, at)
                } else {
                    object_rest(engine, *id, items.len(), items.iter().map(|(key, _)| key.as_str()), at, depth)
                }
            }
            (Pattern::ComputedObject(items, _), Parent::ComputedObject { id, next, resolved, .. }) => {
                match items.get(next - 1) {
                    Some((BindingKey::Static(key), _)) => object_value(engine, *id, key, at),
                    Some((BindingKey::Computed(_), _)) => object_value(engine, *id, resolved.last().expect("resolved key"), at),
                    None => {
                        let keys = items.iter().filter_map(|(key, _)| match key {
                            BindingKey::Static(key) => Some(key.as_str()),
                            BindingKey::Computed(_) => None,
                        }).chain(resolved.iter().map(|key| key.as_str()));
                        object_rest(engine, *id, items.len(), keys, at, depth)
                    }
                }
            }
            (Pattern::Array(items) | Pattern::ArrayRest(items, _), Parent::Array { id, next }) => {
                let index = next - 1;
                if index < items.len() {
                    Ok(engine.state.lock().unwrap().arrays[*id].get(index).cloned().unwrap_or(V::Undefined))
                } else {
                    array_rest(engine, *id, index, at, depth)
                }
            }
            _ => unreachable!("validated source slot"),
        }
    }

    fn next(&mut self, engine: &Engine, at: usize) -> R<Option<Next<'a>>> {
        while let Some((pattern, parent)) = self.parents.pop() {
            let depth = self.depth + self.parents.len() + 1;
            match (pattern, parent) {
                (Pattern::Object(items) | Pattern::ObjectRest(items, _), Parent::Object { id, next }) => {
                    let child = if let Some((_, child)) = items.get(next) {
                        child
                    } else if let Some(rest) = pattern.rest().filter(|_| next == items.len()) {
                        rest
                    } else {
                        continue;
                    };
                    self.parents.push((pattern, Parent::Object { id, next: next + 1 }));
                    return self.enter_child(engine, child, at).map(Some);
                }
                (Pattern::ComputedObject(items, _), Parent::ComputedObject { id, next, pending: false, resolved }) => {
                    let child = match items.get(next) {
                        Some((BindingKey::Static(_), child)) => child,
                        Some((BindingKey::Computed(expr), _)) => {
                            self.parents.push((pattern, Parent::ComputedObject { id, next, pending: true, resolved }));
                            return Ok(Some(Next::Pending(expr, depth)));
                        }
                        None => {
                            let Some(rest) = pattern.rest().filter(|_| next == items.len()) else { continue; };
                            rest
                        }
                    };
                    self.parents.push((pattern, Parent::ComputedObject { id, next: next + 1, pending: false, resolved }));
                    return self.enter_child(engine, child, at).map(Some);
                }
                (Pattern::Array(items) | Pattern::ArrayRest(items, _), Parent::Array { id, mut next }) => {
                    while matches!(items.get(next), Some(None)) {
                        engine.step(at, depth)?;
                        next += 1;
                    }
                    let child = if let Some(Some(child)) = items.get(next) {
                        child
                    } else if let Some(rest) = pattern.rest().filter(|_| next == items.len()) {
                        rest
                    } else {
                        continue;
                    };
                    self.parents.push((pattern, Parent::Array { id, next: next + 1 }));
                    return self.enter_child(engine, child, at).map(Some);
                }
                (Pattern::Default(..), Parent::Default) => {}
                _ => unreachable!("validated pattern parent"),
            }
        }
        Ok(None)
    }
}

fn valid_member_reference(reference: &Reference, state: &State) -> bool {
    match reference {
        Reference::Symbol(id,_) => *id < state.objects.len(),
        Reference::ArrayLength(id) => *id < state.arrays.len(),
        Reference::Array(id, index) => *id < state.arrays.len() && *index < u32::MAX as usize,
        Reference::Object(id, key) => state.objects.get(*id).is_some() && !blocked(key) && key.len() <= state.allocated,
        Reference::UrlProperty(id, key) => state.urls.contains(*id) && crate::members::url_setter(key),
        Reference::RegExpIndex(id) => state.regex.contains(*id),
        Reference::ByteIndex(id, _) => state.byte_codecs.elements(*id).is_some(),
        Reference::Binding(..) => false,
    }
}

fn array_rest(engine: &Engine, id: usize, start: usize, at: usize, depth: usize) -> R<V> {
    engine.step(at, depth)?;
    let values = {
        let mut state = engine.state.lock().unwrap();
        let len = state.arrays[id].len().saturating_sub(start);
        engine.charge_steps(&mut state, at, depth, len as u64)?;
        let bytes = state.arrays[id].iter().skip(start).fold(len.saturating_mul(64), |bytes, value| {
            bytes.saturating_add(literal_spread::owned_clone_bytes(value))
        });
        engine.admit(&mut state, bytes)?;
        state.arrays[id].iter().skip(start).cloned().collect()
    };
    engine.array(values)
}

fn object_value(engine: &Engine, id: usize, key: &str, at: usize) -> R<V> {
    if blocked(key) {
        return Err(fault("security", "Prototype access is forbidden", at, false));
    }
    Ok(engine.state.lock().unwrap().objects[id].get(key).cloned().unwrap_or(V::Undefined))
}

fn object_rest<'a>(
    engine: &Engine, id: usize, count: usize, keys: impl Iterator<Item = &'a str>, at: usize, depth: usize,
) -> R<V> {
    engine.step(at, depth)?;
    let values = {
        let mut state = engine.state.lock().unwrap();
        let len = state.objects[id].len();
        engine.charge_steps(&mut state, at, depth, len.saturating_add(count) as u64)?;
        engine.admit(&mut state, count.saturating_mul(64))?;
        let excluded: BTreeSet<&str> = keys.collect();
        // Charge the new container even when it has no properties.
        let mut bytes = 32usize;
        for (key, value) in &state.objects[id] {
            if blocked(key) {
                return Err(fault("security", "Prototype keys are forbidden", at, false));
            }
            if !excluded.contains(key.as_str()) {
                bytes = bytes.saturating_add(128).saturating_add(key.len())
                    .saturating_add(literal_spread::owned_clone_bytes(value));
            }
        }
        engine.admit(&mut state, bytes)?;
        state.objects[id].iter().filter(|(key, _)| state.enumerable(id,key) && !excluded.contains(key.as_str()))
            .map(|(key, value)| (key.clone(), value.clone())).collect()
    };
    engine.object(values)
}