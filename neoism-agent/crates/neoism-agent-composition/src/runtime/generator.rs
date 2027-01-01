//! Sync cursors park between statements or between delegated items. Durable
//! async pulls can also park in an operand, owned by a loop or a native pull job.
use super::*;

const SLOT_BYTES: usize = 128;

#[derive(Serialize, Deserialize)]
pub(super) enum Slot {
    Ready(Cursor),
    #[serde(skip)]
    Running,
    Done,
    AsyncBusy(Cursor),
    AsyncDone,
}

#[derive(Clone, Serialize, Deserialize)]
pub(super) struct Cursor {
    pub(super) function: Arc<Function>,
    pub(super) env: usize,
    pub(super) next: usize, // Stays on the yield* instruction during delegation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) delegate: Option<Delegate>,
    // Linear generators retain their original cursor and ordinal numbering.
    // A structured cursor saves the live block scope at its instruction.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    active_env: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pending: Option<Completion>,
    // The current cleanup still uses the original pending field. Only a
    // cleanup entered from within another cleanup needs this outer stack.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    outer_pending: Vec<(usize, Completion)>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    item_loops: Vec<(usize, Delegate)>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) loop_close_origin: Option<usize>,
}

#[derive(Clone, Serialize, Deserialize)]
enum Completion {
    Normal,
    Return(V),
    Fault(Fault),
    Jump(usize), // Origin PC; target and scope are recovered from the code.
}

pub(super) enum Control { Next(usize), Done(V) }

pub(super) enum AsyncCode<'a> {
    Linear(&'a [Stmt]),
    Structured(Vec<Instruction<'a>>),
}

#[derive(Clone, Copy)]
pub(super) struct Instruction<'a> {
    pub(super) at: usize,
    pub(super) nesting: usize,
    scopes: usize,
    regions: Regions,
    pub(super) op: Op<'a>,
}

#[derive(Clone, Copy)]
pub(super) enum Op<'a> {
    Statement(&'a Stmt),
    Test(&'a Expr, usize), // Fall through on true.
    Eval(&'a Expr),
    IterationScope(&'a Stmt, bool), // true for the first iteration
    OpenItems(&'a Expr, ItemSource),
    CloseItems(usize),
    NextItem { binding: BindingTarget<'a>, constant: bool, end: usize, await_item: bool },
    EnterBlock,
    ExitBlock,
    Catch(Option<&'a str>), // Entered only by fault routing, never by normal execution.
    FinallyRegion { cleanup: usize, after: usize },
    RunFinally,
    EndFinally(usize),
    Jump(usize),
    LoopJump { target: usize, unwind: usize },
}

#[derive(Clone, Copy)]
pub(super) enum ItemSource { Native, OwnKeys, SyncGenerator, AsyncOrSyncGenerator }

struct LoopJumps {
    pending: Vec<(usize, bool)>,
}

#[derive(Clone, Copy, Default)]
struct Regions {
    handler: Option<usize>,
    catch_scope: Option<usize>,
    protected: Option<usize>,
    cleanup: Option<usize>,
    item_loop: Option<usize>, // PC of the nearest OpenItems
}

impl<'a> AsyncCode<'a> {
    pub(super) fn new(body: &'a [Stmt]) -> Option<Self> {
        Self::for_body(body, true)
    }

    fn for_body(body: &'a [Stmt], asynchronous: bool) -> Option<Self> {
        // Preserve the original statement ordinals for linear checkpoints.
        // Structured sync turns use the same tape, but reject any operand
        // that could suspend, including in functions restored from the heap.
        if body.iter().all(|stmt| Self::leaf(stmt, asynchronous)
            && !matches!(&stmt.kind, S::Bind(items) if items.iter().any(|(name,_,_)| name.starts_with("#park:")))) {
            return Some(Self::Linear(body));
        }
        let mut out = Vec::new();
        for stmt in body {
            Self::emit(&mut out, stmt, 0, 0, Regions::default(), None, asynchronous)?;
        }
        Some(Self::Structured(out))
    }

    fn leaf(stmt: &Stmt, asynchronous: bool) -> bool {
        if asynchronous { lower::async_generator_statement(stmt) } else { lower::generator_statement(stmt, &mut |_| true) }
    }

    fn emit(out: &mut Vec<Instruction<'a>>, stmt: &'a Stmt, nesting: usize, scopes: usize,
        regions: Regions, mut loop_jumps: Option<&mut LoopJumps>, asynchronous: bool) -> Option<()> {
        if nesting >= crate::VALUE_DEPTH {
            return None;
        }
        let instruction = |op| Instruction { at: stmt.at, nesting, scopes, regions, op };
        let valid_expr = |expr: &Expr| asynchronous || lower::generator_expression(expr, &mut |_| true);
        let valid_catch_name = |name: &str| !lower::reserved(name) && !blocked(name);
        match &stmt.kind {
            S::Block(body) => {
                out.push(instruction(Op::EnterBlock));
                for child in body {
                    Self::emit(out, child, nesting + 2, scopes + 1, regions, loop_jumps.as_deref_mut(), asynchronous)?;
                }
                out.push(Instruction { scopes: scopes + 1, ..instruction(Op::ExitBlock) });
            }
            S::Try(body, name, catch) if name.as_deref().is_none_or(valid_catch_name) => {
                out.push(instruction(Op::EnterBlock));
                let first = out.len();
                for child in body {
                    Self::emit(out, child, nesting + 2, scopes + 1, regions, loop_jumps.as_deref_mut(), asynchronous)?;
                }
                let after_body = out.len();
                out.push(Instruction { scopes: scopes + 1, ..instruction(Op::ExitBlock) });
                let skip = out.len();
                out.push(instruction(Op::Jump(0)));
                let handler = out.len();
                // Nested try bodies already name a nearer handler. Nested
                // catch bodies without one still belong to this protected region.
                for entry in &mut out[first..after_body] {
                    if entry.regions.handler == regions.handler {
                        entry.regions.handler = Some(handler);
                    }
                }
                out.push(instruction(Op::Catch(name.as_deref())));
                let inside = Regions { catch_scope: Some(handler), ..regions };
                for child in catch {
                    Self::emit(out, child, nesting + 2, scopes + 1, inside, loop_jumps.as_deref_mut(), asynchronous)?;
                }
                out.push(Instruction { scopes: scopes + 1, regions: inside, ..instruction(Op::ExitBlock) });
                out[skip].op = Op::Jump(out.len());
            }
            S::TryFinally(body, catch, cleanup) => {
                let region = out.len();
                let protected = Regions { protected: Some(region), ..regions };
                let protected_op = |op| Instruction { regions: protected, ..instruction(op) };
                out.push(instruction(Op::EnterBlock));
                let first = out.len();
                for child in body {
                    Self::emit(out, child, nesting + 2, scopes + 1, protected, loop_jumps.as_deref_mut(), asynchronous)?;
                }
                let last = out.len();
                out.push(Instruction { scopes: scopes + 1, ..protected_op(Op::ExitBlock) });
                let normal = out.len();
                out.push(protected_op(Op::RunFinally));
                if let Some(catch) = catch {
                    let name = catch.name.as_deref();
                    if !name.is_none_or(valid_catch_name) { return None; }
                    let handler = out.len();
                    for entry in &mut out[first..last] {
                        if entry.regions.handler == regions.handler { entry.regions.handler = Some(handler); }
                    }
                    out.push(protected_op(Op::Catch(name)));
                    let inside = Regions { catch_scope: Some(handler), ..protected };
                    for child in &catch.body {
                        Self::emit(out, child, nesting + 2, scopes + 1, inside, loop_jumps.as_deref_mut(), asynchronous)?;
                    }
                    out.push(Instruction { scopes: scopes + 1, regions: inside, ..protected_op(Op::ExitBlock) });
                    out.push(protected_op(Op::Jump(normal)));
                }
                let cleanup_pc = out.len();
                let inside = Regions { cleanup: Some(region), ..regions };
                for child in cleanup {
                    Self::emit(out, child, nesting + 2, scopes + 1, inside, loop_jumps.as_deref_mut(), asynchronous)?;
                }
                out.push(Instruction { scopes: scopes + 1, regions: inside, ..instruction(Op::ExitBlock) });
                out.push(instruction(Op::EndFinally(region)));
                out[region].op = Op::FinallyRegion { cleanup: cleanup_pc, after: out.len() };
            }
            S::If(test, yes, no) => {
                if !valid_expr(test) { return None; }
                let start = out.len();
                out.push(instruction(Op::Test(test, 0)));
                Self::emit(out, yes, nesting + 1, scopes, regions, loop_jumps.as_deref_mut(), asynchronous)?;
                let after_yes = out.len();
                if let Some(no) = no {
                    out.push(instruction(Op::Jump(0)));
                    Self::emit(out, no, nesting + 1, scopes, regions, loop_jumps, asynchronous)?;
                    out[after_yes].op = Op::Jump(out.len());
                }
                out[start].op = Op::Test(test, after_yes + usize::from(no.is_some()));
            }
            S::While(test, body) | S::DoWhile(test, body) => {
                if !valid_expr(test) { return None; }
                let post_test = matches!(&stmt.kind, S::DoWhile(..));
                let start = out.len();
                if !post_test { out.push(instruction(Op::Test(test, 0))); }
                let mut jumps = LoopJumps { pending: Vec::new() };
                Self::emit(out, body, nesting + 1, scopes, regions, Some(&mut jumps), asynchronous)?;
                let test_at = if post_test {
                    let at = out.len();
                    out.push(instruction(Op::Test(test, 0)));
                    at
                } else { start };
                out.push(instruction(Op::Jump(start)));
                let end = out.len();
                out[test_at].op = Op::Test(test, end);
                for (at, continuing) in jumps.pending {
                    out[at].op = Op::LoopJump {
                        target: if continuing { test_at } else { end }, unwind: out[at].scopes - scopes,
                    };
                }
            }
            S::For(init, test, update, body) => {
                if !test.as_ref().is_none_or(valid_expr) || !update.as_ref().is_none_or(valid_expr) { return None; }
                out.push(instruction(Op::EnterBlock));
                let head = |op| Instruction { scopes: scopes + 1, ..instruction(op) };
                let mut declarations = init.as_deref();
                if let Some(Stmt { kind: S::GeneratorForInit(steps, shape), .. }) = declarations {
                    for step in steps {
                        Self::emit(out, step, nesting + 1, scopes + 1, regions, None, asynchronous)?;
                    }
                    declarations = Some(shape);
                } else if let Some(init) = init {
                    let valid_init = if asynchronous {
                        lower::async_generator_statement(init) && !matches!(init.kind, S::YieldBind(..) | S::YieldStarBind(..))
                    } else {
                        matches!(init.kind, S::Bind(_) | S::Expr(_)) && Self::leaf(init, false)
                    };
                    if !valid_init { return None; }
                    out.push(head(Op::Statement(init)));
                }
                let bindings = super::mutable_declarations(declarations);
                if let Some(bindings) = bindings { out.push(head(Op::IterationScope(bindings, true))); }
                let loop_scopes = scopes + 1 + usize::from(bindings.is_some());
                let header = |op| Instruction { scopes: loop_scopes, ..instruction(op) };
                let start = out.len();
                if let Some(test) = test { out.push(header(Op::Test(test, 0))); }
                let mut jumps = LoopJumps { pending: Vec::new() };
                Self::emit(out, body, nesting + 1, loop_scopes, regions, Some(&mut jumps), asynchronous)?;
                let continue_at = out.len();
                if let Some(bindings) = bindings { out.push(header(Op::IterationScope(bindings, false))); }
                if let Some(update) = update { out.push(header(Op::Eval(update))); }
                out.push(header(Op::Jump(start)));
                let exit = out.len();
                if let Some(test) = test { out[start].op = Op::Test(test, exit); }
                for (at, continuing) in jumps.pending {
                    out[at].op = Op::LoopJump {
                        target: if continuing { continue_at } else { exit },
                        unwind: out[at].scopes - loop_scopes,
                    };
                }
                if bindings.is_some() { out.push(header(Op::ExitBlock)); }
                out.push(head(Op::ExitBlock));
            }
            S::GeneratorForAwait(..) | S::GeneratorForOf(..) | S::GeneratorForPattern(..) => {
                let (binding, PatternMode::Declare(constant), source, body) = stmt.kind.item_loop()? else { return None; };
                let await_item = matches!(stmt.kind, S::GeneratorForAwait(..) | S::GeneratorForPattern(_, _, true, ..));
                let valid_binding = match binding {
                    BindingTarget::Name(name) => valid_catch_name(name),
                    BindingTarget::Pattern(pattern) => pattern.generator_loop_names(&mut |_| true)
                        && (asynchronous || !lower::generator_features(std::slice::from_ref(body)).1),
                };
                if !valid_binding || !valid_expr(source) || (await_item && !asynchronous) { return None; }
                let mode = if await_item { ItemSource::AsyncOrSyncGenerator } else { ItemSource::SyncGenerator };
                let open = out.len();
                out.push(instruction(Op::OpenItems(source, mode)));
                let region = out.len();
                let items = Regions { item_loop: Some(open), ..regions };
                out.push(Instruction { regions: items, ..instruction(Op::EnterBlock) });
                let inside = Regions { protected: Some(region), ..items };
                let next = out.len();
                let head = |op| Instruction { scopes: scopes + 1, regions: inside, ..instruction(op) };
                out.push(head(Op::NextItem { binding, constant, end: 0, await_item }));
                let mut jumps = LoopJumps { pending: Vec::new() };
                Self::emit(out, body, nesting + 1, scopes + 2, inside, Some(&mut jumps), asynchronous)?;
                out.push(Instruction { scopes: scopes + 2, ..head(Op::ExitBlock) });
                out.push(head(Op::Jump(next)));
                let exhausted = out.len();
                out.push(Instruction { scopes: scopes + 1, ..instruction(Op::ExitBlock) });
                let skip = out.len();
                out.push(instruction(Op::Jump(0)));
                let cleanup = out.len();
                let closing = Regions { cleanup: Some(region), ..items };
                out.push(Instruction { scopes: scopes + 1, regions: closing, ..instruction(Op::CloseItems(open)) });
                out.push(Instruction { scopes: scopes + 1, ..instruction(Op::ExitBlock) });
                out.push(instruction(Op::EndFinally(region)));
                let after = out.len();
                out[skip].op = Op::Jump(after);
                out[region].op = Op::FinallyRegion { cleanup, after };
                out[next].op = Op::NextItem { binding, constant, end: exhausted, await_item };
                for (pc, continuing) in jumps.pending {
                    out[pc].op = Op::LoopJump { target: if continuing { next } else { after }, unwind: 0 };
                }
            }
            S::ForOf(name, constant, source, body)
            | S::ForAwaitOf(lower::Pattern::Name(name), PatternMode::Declare(constant), source, body)
            | S::ForIn(lower::Pattern::Name(name), PatternMode::Declare(constant), source, body)
                if valid_catch_name(name) && valid_expr(source) && (asynchronous || !matches!(stmt.kind, S::ForAwaitOf(..))) => {
                let await_item = matches!(stmt.kind, S::ForAwaitOf(..));
                let binding = BindingTarget::Name(name);
                let open = out.len();
                let mode = if matches!(stmt.kind, S::ForIn(..)) { ItemSource::OwnKeys } else { ItemSource::Native };
                out.push(instruction(Op::OpenItems(source, mode)));
                let inside = Regions { item_loop: Some(open), ..regions };
                let next = out.len();
                out.push(Instruction { regions: inside, ..instruction(Op::NextItem { binding, constant: *constant, end: 0, await_item }) });
                let mut jumps = LoopJumps { pending: Vec::new() };
                Self::emit(out, body, nesting + 1, scopes + 1, inside, Some(&mut jumps), asynchronous)?;
                out.push(Instruction { regions: inside, scopes: scopes + 1, ..instruction(Op::ExitBlock) });
                out.push(Instruction { regions: inside, ..instruction(Op::Jump(next)) });
                let end = out.len();
                out[next].op = Op::NextItem { binding, constant: *constant, end, await_item };
                for (pc, continuing) in jumps.pending {
                    out[pc].op = Op::LoopJump { target: if continuing { next } else { end }, unwind: out[pc].scopes - scopes };
                }
            }
            S::Break | S::Continue => {
                let jumps = loop_jumps?;
                jumps.pending.push((out.len(), matches!(&stmt.kind, S::Continue)));
                out.push(instruction(Op::Jump(0)));
            }
            _ if Self::leaf(stmt, asynchronous) => {
                out.push(instruction(Op::Statement(stmt)));
            }
            _ => return None,
        }
        Some(())
    }

    pub(super) fn get(&self, index: usize) -> Option<Instruction<'a>> {
        match self {
            Self::Linear(body) => body.get(index).map(|stmt| Instruction {
                at: stmt.at, nesting: 0, scopes: 0, regions: Regions::default(), op: Op::Statement(stmt),
            }),
            Self::Structured(code) => code.get(index).copied(),
        }
    }

    pub(super) fn structured(&self) -> bool {
        matches!(self, Self::Structured(_))
    }

    // A parked expression owns its already evaluated operands in lexical
    // frames. A valid heap handle alone does not prove the binding belongs to
    // this cursor at this instruction. Walk backwards along its open scopes;
    // closed sibling branches and abandoned try bodies are deeper and skipped.
    fn valid_parked_operands(&self, cursor: &Cursor, envs: &[Env], busy: bool) -> bool {
        let internal = |s: &str| s.starts_with("#park:") || s.starts_with("#operand:") || s.starts_with("#yield:");
        let mut scope = cursor.scope();
        let mut level = self.get(cursor.next).map_or(0, |i| i.scopes);
        let count = |scope: usize| envs.get(scope).map(|env| env.vars.keys().filter(|name| internal(name)).count());
        let Some(mut remaining) = count(scope) else { return false; };
        for pc in (0..cursor.next).rev() {
            let Some(i) = self.get(pc) else { return false; };
            while i.scopes < level {
                if remaining != 0 { return false; }
                let Some(parent) = envs[scope].parent else { return false; };
                scope = parent;
                let Some(n) = count(scope) else { return false; };
                remaining = n;
                level -= 1;
            }
            if i.scopes != level { continue; }
            let Op::Statement(s) = i.op else { continue; };
            let expected = match &s.kind {
                S::Bind(items) if items.len() == 1 => Some((&items[0].0, items[0].1)),
                S::YieldBind(name, constant, _) if busy || pc + 1 != cursor.next => Some((name, *constant)),
                S::YieldStarBind(name, constant, _) => Some((name, *constant)),
                _ => None,
            };
            if let Some((name, constant)) = expected.filter(|(n, _)| internal(n)) {
                if remaining == 0 || !envs[scope].vars.get(name).is_some_and(|(v, c)| *c == constant && match name.rsplit(':').next() {
                    Some("spread") => matches!(v,V::Array(_)),
                    Some("string") => matches!(v,V::Str(_) | V::Str16(_)),
                    Some("first") => matches!(v,V::Bool(_)),
                    _ => true,
                }) { return false; }
                remaining -= 1;
            }
        }
        remaining == 0 && scope == cursor.env
    }

    fn valid_position(&self, cursor: &Cursor, busy: bool, envs: &[Env], objects: usize, arrays: usize,
        valid_value: &impl Fn(&V) -> bool) -> bool {
        // A busy linear cursor can retain its previous pull ordinal. Its live
        // instruction belongs to the evaluator continuation, not cursor.next.
        if (!busy || self.structured()) && !self.valid_parked_operands(cursor, envs, busy) { return false; }
        let at = self.get(cursor.next);
        let mut item_loop = at.and_then(|entry| entry.regions.item_loop);
        for (open, _) in cursor.item_loops.iter().rev() {
            if item_loop != Some(*open) { return false; }
            item_loop = self.get(*open).and_then(|entry| entry.regions.item_loop);
        }
        if item_loop.is_some() { return false; }
        let previous = cursor.next.checked_sub(1).and_then(|index| self.get(index));
        let previous = previous.and_then(|entry| match entry.op {
            Op::Statement(stmt) => Some(stmt),
            _ => None,
        });
        let parked_at_yield = previous.is_some_and(|stmt| stmt.kind.plain_yield().is_some());
        let on_delegate = matches!(at.map(|entry| entry.op), Some(Op::Statement(stmt)) if stmt.kind.delegated_yield().is_some());
        // Linear busy cursors can still point at a delegate that finished
        // before the current continuation; their saved position can be stale.
        if !busy || self.structured() {
            if let Some(Op::Statement(Stmt { kind: S::YieldStarBind(name, ..), .. })) = at.map(|entry| entry.op) {
                if envs.get(cursor.scope()).is_none_or(|scope| scope.vars.contains_key(name)) { return false; }
            }
        }
        let start = cursor.next == 0 && cursor.delegate.is_none();
        let valid_completion = |pending: &Completion, region| match pending {
            Completion::Normal => true,
            Completion::Return(value) => (!cursor.function.asynchronous || !matches!(value, V::Promise(_))) && valid_value(value),
            Completion::Fault(error) => !error.fatal && error.valid_payload(arrays, objects),
            Completion::Jump(origin) => self.get(*origin).is_some_and(|entry| {
                matches!(entry.op, Op::LoopJump { target, .. } if self.exits_protected(entry.regions, target, region))
            }),
        };
        let mut cleanup = at.and_then(|entry| entry.regions.cleanup);
        match (&cursor.pending, cleanup) {
            (None, None) => {},
            (Some(pending), Some(region)) if valid_completion(pending, region) => {
                cleanup = self.get(region).and_then(|entry| entry.regions.cleanup);
            }
            _ => return false,
        }
        for (region, pending) in cursor.outer_pending.iter().rev() {
            if cleanup != Some(*region) || !valid_completion(pending, *region) { return false; }
            cleanup = self.get(*region).and_then(|entry| entry.regions.cleanup);
        }
        if cleanup.is_some() { return false; }
        if !self.structured() {
            return cursor.active_env.is_none() && if cursor.delegate.is_some() { on_delegate } else {
                start || parked_at_yield && cursor.valid_receiver(previous, busy, envs)
            };
        }
        let Some(mut active) = cursor.active_env else { return !busy && start; };
        let awaiting_item = busy && matches!(at.map(|entry| entry.op), Some(Op::NextItem { await_item: true, .. }));
        let closing_items = busy && matches!(at.map(|entry| entry.op), Some(Op::CloseItems(_)));
        if busy && !awaiting_item && !closing_items && !matches!(at.map(|entry| entry.op), Some(Op::Statement(_) | Op::Test(..) | Op::Eval(_) | Op::OpenItems(..)))
            || cursor.delegate.is_some() && !on_delegate
            || !busy && cursor.delegate.is_none() && !parked_at_yield
        {
            return false;
        }
        let mut catch_scope = at.and_then(|entry| entry.regions.catch_scope);
        let mut item_loop = at.and_then(|entry| entry.regions.item_loop);
        if awaiting_item || closing_items {
            // The item has been pulled, but the new iteration scope does not exist yet.
            if awaiting_item && !cursor.valid_item_wait(cursor.next) && cursor.async_items().is_none() { return false; }
            item_loop = item_loop.and_then(|open| self.get(open)).and_then(|entry| entry.regions.item_loop);
        }
        for level in (1..=at.map_or(0, |entry| entry.scopes)).rev() {
            if let Some(open) = item_loop {
                let Some(head) = self.item_head(open) else { return false; };
                if level == head.scopes + 1 {
                    let Op::NextItem { binding, constant, .. } = head.op else { return false; };
                    let mut has_binding = |name: &str| envs.get(active).and_then(|scope| scope.vars.get(name)).is_some_and(|(_, flag)| *flag == constant);
                    if !match binding {
                        BindingTarget::Name(name) => has_binding(name),
                        BindingTarget::Pattern(pattern) => pattern.generator_loop_names(&mut has_binding),
                    } {
                        return false;
                    }
                    item_loop = self.get(open).and_then(|entry| entry.regions.item_loop);
                }
            }
            if let Some(catch) = catch_scope.and_then(|index| self.get(index)) {
                let Op::Catch(name) = catch.op else { return false; };
                if level == catch.scopes + 1 {
                    if let Some(name) = name {
                        if !matches!(envs.get(active).and_then(|scope| scope.vars.get(name)),
                            Some((V::Object(id), true)) if *id < objects) {
                            return false;
                        }
                    }
                    catch_scope = catch.regions.catch_scope;
                }
            }
            let Some(parent) = envs.get(active).and_then(|scope| scope.parent).filter(|parent| *parent < active) else {
                return false;
            };
            active = parent;
        }
        active == cursor.env && catch_scope.is_none() && item_loop.is_none()
            && (busy || cursor.delegate.is_some() || cursor.valid_receiver(previous, false, envs))
    }

    fn item_head(&self, open: usize) -> Option<Instruction<'a>> {
        let offset = match self.get(open)?.op { Op::OpenItems(_, ItemSource::Native | ItemSource::OwnKeys) => 1, _ => 2 };
        self.get(open + offset)
    }

    pub(super) fn align_item_loops(&self, cursor: &mut Cursor, entry: Option<Instruction<'_>>) {
        let mut target = entry.and_then(|entry| entry.regions.item_loop);
        while let Some((open, _)) = cursor.item_loops.last() {
            while let Some(pc) = target {
                if pc <= *open { break; }
                target = self.get(pc).and_then(|entry| entry.regions.item_loop);
            }
            if target == Some(*open) { break; }
            cursor.item_loops.pop();
        }
    }

    fn protected_chain(&self, region: Option<usize>) -> impl Iterator<Item = usize> + '_ {
        std::iter::successors(region, |region| self.get(*region).and_then(|entry| entry.regions.protected))
    }

    fn exits_protected(&self, source: Regions, target: usize, region: usize) -> bool {
        self.protected_chain(source.protected).any(|id| id == region)
            && !self.protected_chain(self.get(target).and_then(|entry| entry.regions.protected)).any(|id| id == region)
    }

    // Keep only the prefix of pending cleanups that still encloses the
    // destination. A new abrupt completion supersedes any cleanup it exits.
    fn leave_cleanups(&self, cursor: &mut Cursor, mut source: Option<usize>, destination: Option<usize>) {
        while let Some(region) = source {
            let mut enclosing = destination;
            while let Some(id) = enclosing {
                if id == region { return; }
                enclosing = self.get(id).and_then(|entry| entry.regions.cleanup);
            }
            cursor.pop_completion();
            source = self.get(region).and_then(|entry| entry.regions.cleanup);
        }
    }

    // Faults cross only lexically enclosing protected regions. The landing
    // scope is materialized atomically before any catch operand can suspend.
    pub(super) fn catch_fault(&self, engine: &Engine, cursor: &mut Cursor, origin: Instruction<'_>, error: Fault, depth: usize) -> R<usize> {
        if error.fatal { return Err(error); }
        let handler = origin.regions.handler.and_then(|target| self.get(target).map(|landing| (target, landing)));
        if let Some(region) = origin.regions.protected {
            if !handler.is_some_and(|(_, entry)| entry.regions.protected == Some(region)) {
                return self.start_finally(engine, cursor, origin, region, Completion::Fault(error), depth);
            }
        }
        let Some((target, landing)) = handler else { return Err(error); };
        let Op::Catch(name) = landing.op else { return Err(invalid()); };
        self.leave_cleanups(cursor, origin.regions.cleanup, landing.regions.cleanup);
        let unwind = origin.scopes.checked_sub(landing.scopes).ok_or_else(invalid)?;
        engine.step(landing.at, depth + landing.nesting + 1)?;
        let outer = unwind_scope(engine, cursor.scope(), unwind)?;
        let (scope, _) = engine.catch_env(outer, name.map(BindingTarget::Name), error)?;
        cursor.set_scope(scope);
        Ok(target + 1)
    }

    fn start_finally(&self, engine: &Engine, cursor: &mut Cursor, origin: Instruction<'_>, region: usize,
        pending: Completion, depth: usize) -> R<usize> {
        let landing = self.get(region).ok_or_else(invalid)?;
        let Op::FinallyRegion { cleanup, .. } = landing.op else { return Err(invalid()); };
        let unwind = origin.scopes.checked_sub(landing.scopes).ok_or_else(invalid)?;
        engine.step(landing.at, depth + landing.nesting + 1)?;
        cursor.set_scope(engine.env(unwind_scope(engine, cursor.scope(), unwind)?)?);
        self.leave_cleanups(cursor, origin.regions.cleanup, landing.regions.cleanup);
        if let Some(outer) = landing.regions.cleanup {
            cursor.outer_pending.push((outer, cursor.pending.take().ok_or_else(invalid)?));
        }
        cursor.pending = Some(pending);
        Ok(cleanup)
    }

    pub(super) fn return_value(&self, engine: &Engine, cursor: &mut Cursor, origin: Instruction<'_>, value: V, depth: usize) -> R<Control> {
        match origin.regions.protected {
            Some(region) => self.start_finally(engine, cursor, origin, region, Completion::Return(value), depth).map(Control::Next),
            None => Ok(Control::Done(value)),
        }
    }

    pub(super) async fn structural_turn(&self, engine: &Engine, owner: usize, cursor: &mut Cursor, index: usize,
        entry: Instruction<'_>, depth: usize) -> R<Control> {
        match entry.op {
            Op::OpenItems(expr, allow_generator) => {
                let depth = depth + entry.nesting + 1;
                engine.checkpoint(entry.at, depth).await?;
                let source = engine.eval(expr, cursor.scope(), depth + 1).await?;
                cursor.open_items(engine, owner, source, index, entry.at, depth, allow_generator).await?;
                Ok(Control::Next(index + 1))
            }
            Op::NextItem { binding, constant, end, await_item } => {
                let depth = depth + entry.nesting + 1;
                let item = if let Some(child) = cursor.async_items() {
                    park_busy(engine, owner, cursor);
                    let outcome = match scheduler::queue_item_pull(engine, owner, child, Request::Next, depth, false) {
                        Ok(promise) => engine.resolve(promise, depth + 1).await.and_then(|value| delegate_result(engine, value)),
                        Err(error) => Err(error),
                    };
                    cursor.finish_item_pull(outcome)?
                } else { cursor.pull_item(engine, owner, index, entry.at, depth).await? };
                let Some(value) = item else {
                    return Ok(Control::Next(end));
                };
                let value = if await_item && cursor.script_items().is_none() {
                    let value = scheduler::adopt_thenable(engine, value, depth + 1, false)?;
                    engine.resolve(value, depth + 1).await?
                } else { value };
                cursor.bind_item(engine, binding, constant, value, entry.at, depth + 1).await?;
                Ok(Control::Next(index + 1))
            }
            Op::CloseItems(open) => {
                let depth = depth + entry.nesting + 1;
                if cursor.has_items(open) {
                    let result = if let Some(child) = cursor.async_items() {
                        park_busy(engine, owner, cursor);
                        let request = scheduler::queue_item_pull(engine, owner, child, Request::Return(V::Undefined), depth, false);
                        match request { Ok(promise) => engine.resolve(promise, depth + 1).await, Err(error) => Err(error) }
                    } else { cursor.close_sync_items(engine, owner, entry.at, depth).await };
                    cursor.item_close_result(result)?;
                }
                Ok(Control::Next(index + 1))
            }
            Op::RunFinally => self.start_finally(engine, cursor, entry, entry.regions.protected.ok_or_else(invalid)?, Completion::Normal, depth)
                .map(Control::Next),
            Op::EndFinally(region) => {
                engine.step(entry.at, depth + entry.nesting + 1)?;
                let marker = self.get(region).ok_or_else(invalid)?;
                let Op::FinallyRegion { after, .. } = marker.op else { return Err(invalid()); };
                match cursor.pop_completion().ok_or_else(invalid)? {
                    Completion::Normal => Ok(Control::Next(after)),
                    Completion::Return(value) => self.return_value(engine, cursor, entry, value, depth),
                    Completion::Fault(error) => self.catch_fault(engine, cursor, entry, error, depth).map(Control::Next),
                    Completion::Jump(origin) => {
                        let jump = self.get(origin).ok_or_else(invalid)?;
                        let Op::LoopJump { target, .. } = jump.op else { return Err(invalid()); };
                        self.loop_jump(engine, cursor, entry, origin, target, depth)
                    }
                }
            }
            Op::LoopJump { target, .. } => self.loop_jump(engine, cursor, entry, index, target, depth),
            _ => {
                let mut next = index;
                structural_step(engine, entry, &mut next, cursor, depth).await?;
                Ok(Control::Next(next))
            }
        }
    }

    fn loop_jump(&self, engine: &Engine, cursor: &mut Cursor, entry: Instruction<'_>, origin: usize,
        target: usize, depth: usize) -> R<Control> {
        if let Some(region) = entry.regions.protected.filter(|region| self.exits_protected(entry.regions, target, *region)) {
            return self.start_finally(engine, cursor, entry, region, Completion::Jump(origin), depth).map(Control::Next);
        }
        let destination = self.get(target);
        self.leave_cleanups(cursor, entry.regions.cleanup, destination.and_then(|entry| entry.regions.cleanup));
        if matches!(entry.op, Op::LoopJump { .. }) { engine.step(entry.at, depth + entry.nesting + 1)?; }
        let target_scopes = destination.map_or(0, |entry| entry.scopes);
        cursor.set_scope(unwind_scope(engine, cursor.scope(), entry.scopes.checked_sub(target_scopes).ok_or_else(invalid)?)?);
        Ok(Control::Next(target))
    }
}

impl Instruction<'_> {
    // A test uses the existing single-statement continuation as an operand
    // evaluator. Its result is tested for truthiness, not implicitly awaited.
    pub(super) fn operand(&self) -> Option<std::borrow::Cow<'_, Stmt>> {
        use std::borrow::Cow;
        match self.op {
            Op::Statement(stmt) => Some(Cow::Borrowed(stmt)),
            Op::Test(expr, _) | Op::OpenItems(expr, _) => Some(Cow::Owned(Stmt { at: self.at, kind: S::Return(Some(expr.clone())) })),
            Op::Eval(expr) => Some(Cow::Owned(Stmt { at: self.at, kind: S::Expr(expr.clone()) })),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) enum Delegate {
    Array { id: usize, next_index: usize },
    SyncGenerator { id: usize },
    AsyncGenerator { id: usize },
    CollectionIterator { id: usize },
    Script(generator_script::Handle),
}

impl Delegate {
    pub(super) fn valid(self, slots: &[Slot], arrays: usize, iterators: &[collection::Cursor], allocated: usize, steps: u64) -> bool {
        match self {
            // An alias may shrink the array below next_index.
            Self::Script(_) => false, // Requires parsed callback metadata in valid_slots.
            Self::Array { id, next_index } => id < arrays && next_index > 0
                && next_index <= allocated / 64 && next_index as u64 <= steps,
            Self::SyncGenerator { id } => match slots.get(id) {
                Some(Slot::Done) => true, // An alias can exhaust or close it.
                Some(Slot::Ready(target)) => !target.function.asynchronous
                    && !lower::generator_needs_delegate_close(&target.function.body)
                    && (target.next > 0 || target.delegate.is_some()),
                _ => false,
            },
            Self::AsyncGenerator { id } => slots.get(id).is_some_and(Slot::is_async),
            // Aliases may advance or exhaust this cursor while the generator is parked.
            Self::CollectionIterator { id } => iterators.get(id).is_some_and(collection::Cursor::has_advanced),
        }
    }

    pub(super) fn follows(self, prior: Self) -> bool {
        match (self, prior) {
            (Self::Array { id, next_index }, Self::Array { id: prior, next_index: prev }) =>
                id == prior && prev.checked_add(1) == Some(next_index),
            _ => self == prior,
        }
    }
}

impl Cursor {
    pub(super) fn has_items(&self, open: usize) -> bool {
        self.item_loops.last().is_some_and(|(pc, _)| *pc == open)
    }
    pub(super) fn async_items(&self) -> Option<usize> {
        match self.item_loops.last() { Some((_, Delegate::AsyncGenerator { id })) => Some(*id), _ => None }
    }

    pub(super) fn script_items(&self) -> Option<generator_script::Handle> {
        match self.item_loops.last() { Some((_,Delegate::Script(h))) => Some(*h), _ => None }
    }
    pub(super) async fn close_sync_items(&self, engine: &Engine, owner: usize, at: usize, depth: usize) -> R<V> {
        if let Some(h) = self.script_items() { return h.close(engine,depth).await; }
        if let Some((_, Delegate::SyncGenerator { id })) = self.item_loops.last() {
            check_sync_item(engine, owner, *id, at)?;
            // Use the same single injected return as cleanup-aware native close.
            Box::pin(advance_impl(engine, *id, depth, false, false, at, Resume::Return(V::Undefined))).await?;
        }
        Ok(V::Undefined)
    }

    pub(super) fn drop_items(&mut self) { self.item_loops.pop(); }

    pub(super) fn finish_item_pull(&mut self, result: R<(V, bool)>) -> R<Option<V>> {
        match result {
            Ok((value, false)) => Ok(Some(value)),
            result => { self.drop_items(); result.map(|_| None) }
        }
    }

    pub(super) fn item_close_result(&mut self, result: R<V>) -> R<()> {
        self.drop_items();
        if let Err(error) = result {
            if error.fatal { return Err(error); }
            if !matches!(self.pending, Some(Completion::Fault(_))) { self.pending = Some(Completion::Fault(error)); }
        }
        Ok(())
    }
    pub(super) fn valid_item_wait(&self, index: usize) -> bool {
        self.item_loops.last().is_some_and(|(open, items)| matches!(index.checked_sub(*open), Some(1 | 2))
            && matches!(items, Delegate::Array { next_index: 1.., .. } | Delegate::CollectionIterator { .. } | Delegate::SyncGenerator { .. }))
    }

    pub(super) async fn pull_item(&mut self, engine: &Engine, owner: usize, index: usize, at: usize, depth: usize) -> R<Option<V>> {
        let (open, items) = self.item_loops.last_mut().ok_or_else(invalid)?;
        if !matches!(index.checked_sub(*open), Some(1 | 2)) { return Err(invalid()); }
        if let Delegate::Script(h) = *items { return self.finish_item_pull(h.item(engine,depth).await); }
        if let Delegate::SyncGenerator { id } = *items {
            let result = match check_sync_item(engine, owner, id, at) {
                Ok(()) => Box::pin(advance_impl(engine, id, depth, false, false, at, Resume::Next(None))).await,
                Err(error) => Err(error),
            };
            return self.finish_item_pull(result);
        }
        let (value, done) = step_delegate(engine, items, None, at, depth).await?;
        if done { self.item_loops.pop(); }
        Ok((!done).then_some(value))
    }

    pub(super) async fn bind_item(&mut self, engine: &Engine, target: BindingTarget<'_>, constant: bool, value: V, at: usize, depth: usize) -> R<()> {
        let scope = engine.env(self.scope())?;
        match target {
            BindingTarget::Name(name) => engine.bind(scope, name, value, constant)?,
            BindingTarget::Pattern(pattern) => engine.apply_pattern(pattern, scope, value, PatternMode::Declare(constant), at, depth).await?,
        }
        self.set_scope(scope);
        Ok(())
    }
    pub(super) async fn open_items(&mut self, engine: &Engine, owner: usize, source: V, index: usize, at: usize, depth: usize, mode: ItemSource) -> R<()> {
        let items = if matches!(mode, ItemSource::OwnKeys) {
            let keys = engine.for_in_snapshot(source, at, depth)?;
            delegate_from(engine, engine.array(keys)?, at, depth, false).await?
        } else if let V::Generator(id) = source {
            match (mode, is_async(engine, id)?) {
                (ItemSource::AsyncOrSyncGenerator, true) => Delegate::AsyncGenerator { id },
                (ItemSource::SyncGenerator | ItemSource::AsyncOrSyncGenerator, false) => {
                    check_sync_item(engine, owner, id, at)?;
                    Delegate::SyncGenerator { id }
                }
                _ => return Err(fault("type", "This generator loop does not accept this generator source", at, false)),
            }
        } else if matches!(mode,ItemSource::SyncGenerator | ItemSource::AsyncOrSyncGenerator) && matches!(source,V::Object(_)) {
            delegate_from(engine,source,at,depth,matches!(mode,ItemSource::AsyncOrSyncGenerator)).await?
        } else if !matches!(source, V::Array(_) | V::Str(_) | V::ByteCodec(_) | V::Collection(_) | V::SearchParams(_) | V::CollectionIterator(_)) {
            return Err(fault("type", "Generator for-of requires a native iterable", at, false));
        } else { delegate_from(engine, source, at, depth, false).await? };
        engine.reserve(64)?;
        self.item_loops.push((index, items));
        Ok(())
    }
    fn pop_completion(&mut self) -> Option<Completion> {
        let completed = self.pending.take()?;
        self.pending = self.outer_pending.pop().map(|(_, completion)| completion);
        Some(completed)
    }
    pub(super) fn instruction(&self, index: usize) -> Option<Instruction<'_>> {
        AsyncCode::for_body(&self.function.body, self.function.asynchronous)?.get(index)
    }

    pub(super) fn scope(&self) -> usize {
        self.active_env.unwrap_or(self.env)
    }

    pub(super) fn set_scope(&mut self, scope: usize) {
        self.active_env = Some(scope);
    }

    fn valid_receiver(&self, previous: Option<&Stmt>, initialized: bool, envs: &[Env]) -> bool {
        let Some(Stmt { kind: S::YieldBind(name, constant, _), .. }) = previous else { return true; };
        envs.get(self.scope()).is_some_and(|scope| match scope.vars.get(name) {
            Some((_, stored_constant)) => initialized && constant == stored_constant,
            None => !initialized,
        })
    }

    // Only a fresh pull consumes a sent value. A resumed activation has already
    // done this, even when a linear activation retains its original cursor.
    fn receive(&self, engine: &Engine, code: &AsyncCode<'_>, sent: Option<V>, depth: usize) -> R<()> {
        if self.delegate.is_some() { return Ok(()); }
        if let Some(Instruction { op: Op::Statement(Stmt { at, kind: S::YieldBind(name, constant, _) }), nesting, .. }) =
            self.next.checked_sub(1).and_then(|index| code.get(index)) {
            engine.step(*at, depth + nesting + 1)?;
            engine.bind(self.scope(), name, sent.unwrap_or(V::Undefined), *constant)?;
        }
        Ok(())
    }

    pub(super) fn resume(&mut self, engine: &Engine, code: &AsyncCode<'_>, input: Resume, depth: usize) -> R<Control> {
        let input = match input {
            Resume::Next(sent) => {
                self.receive(engine, code, sent, depth)?;
                return Ok(Control::Next(self.next));
            }
            other => other,
        };
        if self.delegate.take().is_some() {
            // The async return argument rejected before the delegate call.
            // Detach without returning into (or throwing into) the delegate.
            let Resume::RejectedReturn(error) = input else { return Err(invalid()); };
            let origin = code.get(self.next).ok_or_else(invalid)?;
            return code.catch_fault(engine, self, origin, error, depth).map(Control::Next);
        } else {
            if let Some(origin) = self.next.checked_sub(1).and_then(|index| code.get(index)) {
                if matches!(origin.op, Op::Statement(stmt) if stmt.kind.plain_yield().is_some()) {
                    let error = match input {
                        Resume::Return(value) => return code.return_value(engine, self, origin, value, depth),
                        Resume::RejectedReturn(error) => error,
                        Resume::Throw(value) => {
                            let at = if origin.regions.handler.is_some() || origin.regions.protected.is_some() { origin.at } else { usize::MAX };
                            engine.thrown(value, at).unwrap_or_else(|error| error)
                        }
                        Resume::Next(_) => unreachable!(),
                    };
                    return code.catch_fault(engine, self, origin, error, depth).map(Control::Next);
                }
            }
        }
        match input {
            Resume::Throw(value) => Err(engine.thrown(value, usize::MAX)?),
            Resume::Return(value) => Ok(Control::Done(value)),
            Resume::RejectedReturn(error) => Err(error),
            Resume::Next(_) => unreachable!(),
        }
    }

    fn has_finally_at_yield(&self) -> bool {
        self.finally_yield_origin().is_some()
    }

    fn finally_yield_origin(&self) -> Option<usize> {
        let delegated = self.delegate.is_some();
        let index = if delegated { self.next } else { self.next.checked_sub(1)? };
        let entry = self.instruction(index)?;
        (matches!(entry.op, Op::Statement(stmt) if if delegated { stmt.kind.delegated_yield().is_some() }
            else { stmt.kind.plain_yield().is_some() })
            && (entry.regions.protected.is_some() || entry.regions.cleanup.is_some())).then_some(index)
    }

    // Only when close enters the protected region can it suspend in cleanup.
    // A return injected at a yield already in cleanup completes immediately.
    pub(super) fn valid_loop_close(&self, origin: usize, active: usize) -> bool {
        let Some(code) = AsyncCode::new(&self.function.body) else { return false; };
        let (Some(start), Some(current)) = (code.get(origin), code.get(active)) else { return false; };
        let Op::Statement(stmt) = start.op else { return false; };
        let delegated = stmt.kind.delegated_yield().is_some();
        if !delegated && stmt.kind.plain_yield().is_none() { return false; }
        if delegated && origin == active && matches!(self.delegate, Some(Delegate::AsyncGenerator { .. } | Delegate::Script(_))) { return true; }
        let in_cleanup = |region| {
            if current.regions.cleanup == Some(region) { self.pending.as_ref() }
            else { self.outer_pending.iter().find(|(id, _)| *id == region).map(|(_, completion)| completion) }
        };
        if let Some(completion) = start.regions.protected.and_then(in_cleanup) {
            if matches!(completion, Completion::Return(V::Undefined))
                || delegated && matches!(completion, Completion::Return(_) | Completion::Fault(_)) {
                return true;
            }
        }
        let reachable = code.protected_chain(start.regions.protected).any(|region| {
            // A replacement completion can reach an outer cleanup, and a
            // cleanup fault can land in an enclosing catch during this pull.
            (Some(region) != start.regions.protected && in_cleanup(region).is_some())
                || code.get(region).is_some_and(|entry| {
                    entry.regions.handler.is_some() || match entry.op {
                        Op::FinallyRegion { cleanup, after } => (cleanup..after).any(|pc| {
                            matches!(code.get(pc).map(|entry| entry.op), Some(Op::LoopJump { target, .. })
                                if target < cleanup || target >= after)
                        }),
                        _ => false,
                    }
                })
        });
        reachable || (delegated && start.regions.handler.is_some())
    }

    // Only a delegate already active at the start of this pull gets its input.
    pub(super) fn split_delegate_input(&self, input: Resume) -> (Resume, Option<DelegateInput>) {
        if self.delegate.is_some() {
            match input {
                Resume::Next(Some(value)) => return (Resume::Next(None), Some(DelegateInput::Next(value))),
                Resume::Throw(value) => return (Resume::Next(None), Some(DelegateInput::Throw(value))),
                Resume::Return(value) => return (Resume::Next(None), Some(DelegateInput::Return(value))),
                _ => {}
            }
        }
        (input, None)
    }

    fn sync_delegate(&self) -> Option<usize> {
        match self.delegate {
            Some(Delegate::SyncGenerator { id }) => Some(id),
            _ => None,
        }
    }
}

fn valid_function(function: &Function) -> bool {
    function.generator && function.parameter_patterns.is_none()
}

fn invalid() -> Fault {
    fault("checkpoint", "Invalid SillyScript generator state", 0, true)
}

pub(super) fn valid_slots(slots: &[Slot], envs: &[Env], array_heap: &[Vec<V>], objects: usize, iterators: &[collection::Cursor], allocated: usize, steps: u64, callbacks: &BTreeMap<usize,Arc<Function>>, function_ids: usize,
    valid_value: impl Fn(&V) -> bool) -> bool {
    let arrays = array_heap.len();
    slots.len() <= allocated / SLOT_BYTES
        && slots.iter().all(|slot| match slot {
            Slot::Done | Slot::AsyncDone => true,
            Slot::Running => false,
            Slot::Ready(cursor) | Slot::AsyncBusy(cursor) => {
                let Cursor { function, env, next, delegate, loop_close_origin, .. } = cursor;
                let busy = matches!(slot, Slot::AsyncBusy(_));
                if loop_close_origin.is_some_and(|origin| !busy || !cursor.valid_loop_close(origin, *next)) { return false; }
                let valid_position = AsyncCode::for_body(&function.body, function.asynchronous)
                    .is_some_and(|code| code.valid_position(cursor, busy, envs, objects, arrays, &valid_value));
                valid_function(function)
                    && (!busy || function.asynchronous)
                    && envs.get(*env).is_some_and(|scope| {
                        scope.parent.is_some_and(|parent| parent < *env)
                    })
                    && valid_position
                    && cursor.item_loops.iter().all(|(open, items)| {
                        if cursor.instruction(*open).is_some_and(|entry| matches!(entry.op, Op::OpenItems(_, ItemSource::OwnKeys))) {
                            return matches!(*items, Delegate::Array { id, next_index }
                                if array_heap.get(id).is_some_and(|keys| next_index <= keys.len()
                                    && keys.iter().all(|key| matches!(key, V::Str(_)))))
                                && items.valid(slots, arrays, iterators, allocated, steps);
                        }
                         match *items {
                             Delegate::Script(h) => h.valid(&valid_value,callbacks,envs.len(),function_ids) && cursor.instruction(*open).is_some_and(|entry| match entry.op {
                                 Op::OpenItems(_,ItemSource::SyncGenerator) => h.mode == script_iterator::Mode::Sync,
                                 Op::OpenItems(_,ItemSource::AsyncOrSyncGenerator) => function.asynchronous && h.mode != script_iterator::Mode::Sync,
                                 _ => false,
                             }),
                            Delegate::SyncGenerator { id } => cursor.instruction(*open).is_some_and(|entry|
                                matches!(entry.op, Op::OpenItems(_, ItemSource::SyncGenerator | ItemSource::AsyncOrSyncGenerator)))
                                && match slots.get(id) {
                                    Some(Slot::Done) => true,
                                    Some(Slot::Ready(child)) => !child.function.asynchronous && (child.next > 0 || child.delegate.is_some()),
                                    _ => false,
                                },
                            Delegate::AsyncGenerator { .. } => function.asynchronous && cursor.instruction(*open).is_some_and(|entry|
                                matches!(entry.op, Op::OpenItems(_, ItemSource::AsyncOrSyncGenerator)))
                                && items.valid(slots, arrays, iterators, allocated, steps),
                            Delegate::Array { next_index: 1.., .. } | Delegate::CollectionIterator { .. } =>
                                items.valid(slots, arrays, iterators, allocated, steps),
                            _ => false,
                        }
                    })
                    && delegate.is_none_or(|delegate| (function.asynchronous || !matches!(delegate, Delegate::AsyncGenerator { .. }))
                        && match delegate {
                            Delegate::Script(h) => (function.asynchronous == (h.mode != script_iterator::Mode::Sync)) && h.valid(&valid_value,callbacks,envs.len(),function_ids),
                            _ => delegate.valid(slots, arrays, iterators, allocated, steps),
                        })
            }
        })
        && acyclic_delegates(slots)
}

fn edges(slot: &Slot) -> impl Iterator<Item = usize> + '_ {
    let cursor = match slot { Slot::Ready(c) | Slot::AsyncBusy(c) => Some(c), _ => None };
    cursor.into_iter().flat_map(|c| c.delegate.iter().chain(c.item_loops.iter().map(|(_, edge)| edge)))
        .filter_map(|edge| match edge {
            Delegate::SyncGenerator { id } | Delegate::AsyncGenerator { id } => Some(*id),
            _ => None,
        })
}

pub(super) fn reaches(slots: &[Slot], start: usize, target: usize) -> bool {
    let mut seen = vec![false; slots.len()];
    let mut work = vec![start];
    while let Some(id) = work.pop() {
        if id == target { return true; }
        if !std::mem::replace(&mut seen[id], true) { work.extend(edges(&slots[id])); }
    }
    false
}

fn check_sync_item(engine: &Engine, owner: usize, child: usize, at: usize) -> R<()> {
    let state = engine.state.lock().unwrap();
    if matches!(state.generators.get(child), Some(Slot::Running)) || reaches(&state.generators, child, owner) {
        return Err(fault("type", "Cyclic synchronous generator iteration", at, false));
    }
    Ok(())
}

fn acyclic_delegates(slots: &[Slot]) -> bool {
    let mut incoming = vec![0usize; slots.len()];
    for target in slots.iter().flat_map(edges) { incoming[target] += 1; }
    let mut work: Vec<_> = (0..slots.len()).filter(|&id| incoming[id] == 0).collect();
    let mut visited = 0;
    while let Some(id) = work.pop() {
        visited += 1;
        for target in edges(&slots[id]) {
            incoming[target] -= 1;
            if incoming[target] == 0 { work.push(target); }
        }
    }
    visited == slots.len()
}

pub(super) fn start(
    engine: &Engine,
    function: Arc<Function>,
    captured: usize,
    args: Vec<V>,
    depth: usize,
) -> R<V> {
    if !valid_function(&function) || captured >= engine.state.lock().unwrap().envs.len() {
        return Err(invalid());
    }
    let args = engine.bound_args(captured, args)?;
    let env = engine.function_env(&function, captured, &args, depth)?;
    let mut state = engine.state.lock().unwrap();
    let id = state.generators.len();
    // Keep the historical per-slot minimum when validating saved cursors.
    engine.admit(&mut state, SLOT_BYTES.max(std::mem::size_of::<Slot>()))?;
    state.generators.try_reserve(1).map_err(|_| fault("limit", "Generator allocation failed", 0, true))?;
    state.generators.push(Slot::Ready(Cursor {
        function,
        env,
        next: 0,
        delegate: None,
        active_env: None, pending: None, outer_pending: Vec::new(), item_loops: Vec::new(), loop_close_origin: None,
    }));
    Ok(V::Generator(id))
}

// If a plain async task is cancelled mid-turn, don't leave an alias stuck in
// Running. Only successful yield installs the next cursor. Never hold the heap
// lock over evaluation or a cooperative yield to Tokio.
struct Running<'a> {
    engine: &'a Engine,
    id: usize,
    armed: bool,
    asynchronous: bool,
    sync_delegate: Option<usize>,
}

impl Drop for Running<'_> {
    fn drop(&mut self) {
        if self.armed {
            self.finish(if self.asynchronous { Slot::AsyncDone } else { Slot::Done });
        }
    }
}

impl Running<'_> {
    fn finish(&mut self, slot: Slot) {
        let mut state = self.engine.state.lock().unwrap();
        if let Some(id) = self.sync_delegate.filter(|_| matches!(slot, Slot::Done | Slot::AsyncDone)) {
            close_sync_chain(&mut state, id);
        }
        state.generators[self.id] = slot;
        state.running_generators -= 1;
        self.armed = false;
    }
}

pub(super) fn result(engine: &Engine, value: V, done: bool) -> R<V> {
    engine.object(BTreeMap::from([
        ("value".into(), value),
        ("done".into(), V::Bool(done)),
    ]))
}

#[derive(Clone, Default, Serialize, Deserialize)]
pub(super) enum Request {
    #[default]
    Next,
    Return(V),
    Throw(V),
    // The body and its delegate are already closed, but this request still
    // owns the head of the FIFO until the original promise settles.
    AwaitReturn(usize),
    NextValue(V),
    AwaitInjectedReturn(usize),
}

// Transient turn input. Once consumed, an active pull serializes only its
// ordinary statement/value continuation and exact program counter.
pub(super) enum Resume {
    Next(Option<V>),
    Throw(V),
    Return(V),
    RejectedReturn(Fault),
}

// A one-shot input to the next delegate step, never serialized. If a step
// parks waiting on its result, the continuation stores the result instead.
pub(super) enum DelegateInput {
    Next(V),
    Throw(V),
    Return(V),
}

impl Request {
    pub(super) fn is_default_next(&self) -> bool {
        matches!(self, Self::Next)
    }

    pub(super) fn into_resume(self) -> Option<Resume> {
        match self {
            Self::Next => Some(Resume::Next(None)),
            Self::NextValue(value) => Some(Resume::Next(Some(value))),
            Self::Throw(value) => Some(Resume::Throw(value)),
            _ => None,
        }
    }
}

pub(super) async fn next(engine: &Engine, id: usize, args: Vec<V>, depth: usize, native: bool) -> R<V> {
    let sent = args.into_iter().next().filter(|value| !matches!(value, V::Undefined));
    if is_async(engine, id)? {
        return scheduler::queue_generator_pull(engine, id, sent.map_or(Request::Next, Request::NextValue), depth, native);
    }
    let (value, done) = advance_impl(engine, id, depth, false, false, 0, Resume::Next(sent)).await?;
    result(engine, value, done)
}

pub(super) async fn terminate(engine: &Engine, id: usize, method: &str, value: V, depth: usize, native: bool) -> R<V> {
    if is_async(engine, id)? {
        let request = if method == "throw" { Request::Throw(value) } else { Request::Return(value) };
        return scheduler::queue_generator_pull(engine, id, request, depth, native);
    }
    let input = if method == "throw" { Resume::Throw(value) } else { Resume::Return(value) };
    let (value, done) = advance_impl(engine, id, depth, false, false, 0, input).await?;
    result(engine, value, done)
}

pub(super) fn concurrent_pull() -> Fault {
    fault("type", "Async generator already has a pending pull from another consumer", 0, false)
}

fn unsupported_async_delegate_close() -> Fault {
    fault("unsupported", "Abrupt close of an active async generator delegate is not supported", 0, false)
}

impl Slot {
    pub(super) fn async_delegate(&self) -> Option<usize> {
        match self {
            Slot::Ready(cursor) | Slot::AsyncBusy(cursor) => match cursor.delegate {
                Some(Delegate::AsyncGenerator { id }) => Some(id),
                _ => None,
            },
            _ => None,
        }
    }
}

pub(super) fn close(engine: &Engine, id: usize) -> R<()> {
    let mut state = engine.state.lock().unwrap();
    if state.generator_pull_tails.contains_key(&id) || matches!(state.generators.get(id), Some(Slot::AsyncBusy(_))) {
        return Err(concurrent_pull());
    }
    if state.generators.get(id).and_then(Slot::async_delegate).is_some() { return Err(unsupported_async_delegate_close()); }
    if state.generators.get(id).is_some_and(Slot::return_enters_finally) {
        return Err(fault("unsupported", "This consumer cannot run generator finally cleanup; use explicit .return()", 0, false));
    }
    close_parked(&mut state, id);
    Ok(())
}

fn close_parked(state: &mut State, id: usize) {
    if let Some(Slot::Ready(cursor)) = state.generators.get(id) {
        if cursor.function.asynchronous {
            let delegate = cursor.sync_delegate();
            state.generators[id] = Slot::AsyncDone;
            if let Some(delegate) = delegate {
                close_sync_chain(state, delegate);
            }
        } else {
            close_sync_chain(state, id);
        }
    }
}

pub(super) fn close_direct(engine: &Engine, id: usize, depth: usize) -> R<()> {
    engine.step(0, depth)?;
    let mut state = engine.state.lock().unwrap();
    match state.generators.get(id) {
        Some(Slot::Ready(cursor)) if cursor.function.asynchronous => close_parked(&mut state, id),
        Some(Slot::AsyncDone) => {},
        Some(Slot::AsyncBusy(_)) => return Err(concurrent_pull()),
        _ => return Err(invalid()),
    }
    Ok(())
}

pub(super) fn close_delegate(engine: &Engine, delegate: Option<Delegate>) {
    if let Some(Delegate::SyncGenerator { id }) = delegate {
        close_sync_chain(&mut engine.state.lock().unwrap(), id);
    }
}

// No script runs during close. Mark each parked slot done before following its
// edge; never touch a running target or follow an edge into an async slot.
fn close_sync_chain(state: &mut State, mut id: usize) {
    while let Some(Slot::Ready(cursor)) = state.generators.get(id) {
        if cursor.function.asynchronous {
            break;
        }
        let next = cursor.sync_delegate();
        state.generators[id] = Slot::Done;
        let Some(next) = next else { break; };
        id = next;
    }
}

impl Slot {
    pub(super) fn return_needs_injection(&self) -> bool {
        matches!(self, Self::Ready(cursor) if cursor.function.asynchronous
            && (cursor.delegate.is_some() || cursor.has_finally_at_yield()))
    }

    pub(super) fn return_enters_finally(&self) -> bool {
        matches!(self, Self::Ready(cursor) if cursor.has_finally_at_yield() || matches!(cursor.delegate,Some(Delegate::SyncGenerator { .. } | Delegate::Script(_))))
    }
    pub(super) fn is_async(&self) -> bool {
        match self {
            Self::Ready(cursor) => cursor.function.asynchronous,
            Self::AsyncBusy(_) | Self::AsyncDone => true,
            _ => false,
        }
    }
}

pub(super) fn return_needs_injection(engine: &Engine, id: usize) -> bool {
    engine.state.lock().unwrap().generators.get(id).is_some_and(Slot::return_needs_injection)
}

pub(super) fn loop_return_origin(engine: &Engine, id: usize) -> Option<usize> {
    let state = engine.state.lock().unwrap();
    let Slot::Ready(cursor) = state.generators.get(id)? else { return None; };
    if !cursor.function.asynchronous { return None; }
    if matches!(cursor.delegate, Some(Delegate::AsyncGenerator { .. } | Delegate::SyncGenerator { .. } | Delegate::Script(_))) { Some(cursor.next) }
    else { cursor.finally_yield_origin() }
}

pub(super) async fn close_loop(engine: &Engine, id: usize, depth: usize, prior: R<Flow>) -> R<Flow> {
    if let Some(result) = close_sync_loop(engine, id, depth, &prior).await { return result; }
    if loop_return_origin(engine, id).is_none() {
        // Keep the old synchronous and non-finally close paths unchanged.
        let closed = close(engine, id);
        return prior.and_then(|flow| { closed?; Ok(flow) });
    }
    if matches!(&prior, Err(error) if error.fatal) { return prior; }
    let closed = advance_impl(engine, id, depth, true, false, 0, Resume::Return(V::Undefined)).await.map(|_| ());
    complete_loop_close(prior, closed)
}

pub(super) async fn close_sync_loop(engine: &Engine, id: usize, depth: usize, prior: &R<Flow>) -> Option<R<Flow>> {
    let needs_cleanup = matches!(engine.state.lock().unwrap().generators.get(id),
        Some(slot @ Slot::Ready(cursor)) if !cursor.function.asynchronous && slot.return_enters_finally());
    if !needs_cleanup { return None; }
    if matches!(prior, Err(error) if error.fatal) { return Some(prior.clone()); }
    let closed = advance_impl(engine, id, depth, false, false, 0, Resume::Return(V::Undefined)).await.map(|_| ());
    Some(complete_loop_close(prior.clone(), closed))
}

pub(super) fn complete_loop_close(prior: R<Flow>, result: R<()>) -> R<Flow> {
    match result {
        Err(error) if error.fatal => Err(error),
        result => prior.and_then(|flow| { result?; Ok(flow) }),
    }
}

pub(super) fn is_async(engine: &Engine, id: usize) -> R<bool> {
    engine.state.lock().unwrap().generators.get(id).map(Slot::is_async).ok_or_else(invalid)
}

pub(super) fn check_consumer(engine: &Engine, id: usize, await_items: bool, at: usize) -> R<bool> {
    let asynchronous = is_async(engine, id)?;
    if asynchronous && !await_items {
        return Err(fault("type", "Async generators require for await", at, false));
    }
    Ok(asynchronous)
}

pub(super) fn begin_async(engine: &Engine, id: usize, depth: usize, direct: bool) -> R<Option<Cursor>> {
    engine.step(0, depth)?;
    let mut state = engine.state.lock().unwrap();
    if !direct && state.generator_pull_tails.contains_key(&id) {
        return Err(concurrent_pull());
    }
    let slot = state.generators.get_mut(id).ok_or_else(invalid)?;
    match slot {
        Slot::Ready(cursor) if cursor.function.asynchronous => {
            let cursor = cursor.clone();
            *slot = Slot::AsyncBusy(cursor.clone());
            Ok(Some(cursor))
        }
        Slot::AsyncDone => Ok(None),
        Slot::AsyncBusy(_) => Err(fault("type", "Async generator is already running", 0, false)),
        _ => Err(invalid()),
    }
}

pub(super) fn finish_async(engine: &Engine, id: usize, cursor: Option<Cursor>) {
    engine.state.lock().unwrap().generators[id] = cursor.map_or(Slot::AsyncDone, Slot::Ready);
}

pub(super) fn busy_cursor(engine: &Engine, id: usize) -> R<Cursor> {
    match engine.state.lock().unwrap().generators.get(id) {
        Some(Slot::AsyncBusy(cursor)) => Ok(cursor.clone()),
        _ => Err(invalid()),
    }
}

pub(super) fn park_busy(engine: &Engine, id: usize, cursor: &Cursor) {
    engine.state.lock().unwrap().generators[id] = Slot::AsyncBusy(cursor.clone());
}

fn unwind_scope(engine: &Engine, mut scope: usize, count: usize) -> R<usize> {
    let state = engine.state.lock().unwrap();
    for _ in 0..count {
        scope = state.envs.get(scope).and_then(|env| env.parent).ok_or_else(invalid)?;
    }
    Ok(scope)
}

pub(super) async fn structural_step(engine: &Engine, entry: Instruction<'_>, index: &mut usize, cursor: &mut Cursor, depth: usize) -> R<()> {
    engine.checkpoint(entry.at, depth + entry.nesting + 1).await?;
    match entry.op {
        Op::EnterBlock | Op::FinallyRegion { .. } => cursor.set_scope(engine.env(cursor.scope())?),
        Op::IterationScope(init, first) => {
            let current = cursor.scope();
            let parent = if first { current } else {
                engine.state.lock().unwrap().envs.get(current).and_then(|env| env.parent).ok_or_else(invalid)?
            };
            cursor.set_scope(engine.iteration_env(parent, current, init, depth + entry.nesting + 1)?);
        }
        Op::ExitBlock => {
            let parent = engine.state.lock().unwrap().envs.get(cursor.scope()).and_then(|env| env.parent).ok_or_else(invalid)?;
            cursor.set_scope(parent);
        }
        Op::Jump(target) => {
            *index = target;
            return Ok(());
        }
        Op::LoopJump { target, unwind } => {
            cursor.set_scope(unwind_scope(engine, cursor.scope(), unwind)?);
            *index = target;
            return Ok(());
        }
        _ => return Err(invalid()),
    }
    *index += 1;
    Ok(())
}

pub(super) async fn advance(engine: &Engine, id: usize, depth: usize, asynchronous: bool) -> R<(V, bool)> {
    advance_impl(engine, id, depth, asynchronous, false, 0, Resume::Next(None)).await
}

pub(super) async fn advance_direct(engine: &Engine, id: usize, slot: usize, request: Request, depth: usize) -> R<V> {
    match request {
        Request::Next | Request::NextValue(_) | Request::Throw(_) => {
            let input = request.into_resume().ok_or_else(invalid)?;
            let (value, done) = advance_impl(engine, id, depth, true, true, 0, input).await?;
            result(engine, value, done)
        }
        Request::Return(value) => {
            if !return_needs_injection(engine, id) {
                close_direct(engine, id, depth)?;
                let value = scheduler::adopt_async_return(engine, slot, value, depth, false)?;
                return result(engine, engine.resolve(value, depth).await?, true);
            }
            let value = scheduler::adopt_async_return(engine, slot, value, depth, false)?;
            let input = return_input(engine.resolve(value, depth).await);
            let (value, done) = advance_impl(engine, id, depth, true, true, 0, input).await?;
            result(engine, value, done)
        }
        Request::AwaitReturn(_) | Request::AwaitInjectedReturn(_) => Err(invalid()),
    }
}

pub(super) fn return_input(outcome: R<V>) -> Resume {
    match outcome { Ok(value) => Resume::Return(value), Err(error) => Resume::RejectedReturn(error) }
}

pub(super) async fn delegate_from(engine: &Engine, value: V, at: usize, depth: usize, asynchronous: bool) -> R<Delegate> {
    if let Some((mode,open)) = engine.script_factory(&value,asynchronous) {
        return generator_script::Handle::open(engine,mode,open,depth).await.map(Delegate::Script);
    }
    match value {
        V::Array(id) => Ok(Delegate::Array { id, next_index: 0 }),
        V::Str(text) => {
            let V::Array(id) = engine.array(engine.characters(&text, at, depth)?)? else { unreachable!() };
            Ok(Delegate::Array { id, next_index: 0 })
        }
        V::Generator(id) if !is_async(engine, id)? => {
            if matches!(engine.state.lock().unwrap().generators.get(id), Some(Slot::Ready(cursor))
                if lower::generator_needs_delegate_close(&cursor.function.body)) {
                return Err(fault("unsupported", "yield* cannot delegate to a synchronous generator with cleanup-capable loops", at, false));
            }
            Ok(Delegate::SyncGenerator { id })
        }
        V::Generator(id) if asynchronous => Ok(Delegate::AsyncGenerator { id }),
        V::Collection(id) => Ok(Delegate::CollectionIterator { id: engine.collection_default_iterator(id, depth)? }),
        V::SearchParams(id) => Ok(Delegate::CollectionIterator { id: engine.params_iterator(id, collection::Projection::Entries, depth)? }),
        V::ByteCodec(id) => {
            if engine.state.lock().unwrap().byte_codecs.elements(id).is_none() {
                return Err(fault("type", "yield* requires an iterable byte value, not a codec", at, false));
            }
            let V::CollectionIterator(id) = engine.bytes_iterator(id, collection::Projection::Values, depth)? else { unreachable!() };
            Ok(Delegate::CollectionIterator { id })
        }
        V::CollectionIterator(id) => Ok(Delegate::CollectionIterator { id }),
        _ => Err(fault("type", "yield* requires a native array, string, Map, Set, URLSearchParams, Uint8Array, collection iterator, or synchronous generator", at, false)),
    }
}

// One live iterator step; the caller decides whether to await the returned
// value and whether to keep the edge. Native non-generator iterators ignore inputs.
pub(super) async fn step_delegate(engine: &Engine, delegate: &mut Delegate, input: Option<DelegateInput>, at: usize, depth: usize) -> R<(V, bool)> {
    match delegate {
        Delegate::Script(h) => h.forward(engine,input,at,depth).await,
        Delegate::SyncGenerator { id } => {
            let input = match input {
                Some(DelegateInput::Next(value)) => Resume::Next(Some(value)),
                Some(DelegateInput::Throw(value)) => Resume::Throw(value),
                Some(DelegateInput::Return(_)) => return Err(invalid()),
                None => Resume::Next(None),
            };
            Box::pin(advance_impl(engine, *id, depth, false, false, at, input)).await
        }
        Delegate::AsyncGenerator { .. } => Err(invalid()),
        _ if matches!(input, Some(DelegateInput::Throw(_))) => {
            // These native iterators have neither throw nor a close hook. Drop
            // the edge without advancing or exhausting any aliased cursor.
            Err(fault("type", "The delegated iterator does not provide a throw() method.", at, false))
        }
        Delegate::Array { id, next_index } => {
            engine.checkpoint(at, depth).await?;
            let state = engine.state.lock().unwrap();
            match state.arrays.get(*id).ok_or_else(invalid)?.get(*next_index).cloned() {
                Some(item) => {
                    *next_index += 1;
                    Ok((item, false))
                }
                None => Ok((V::Undefined, true)),
            }
        }
        Delegate::CollectionIterator { id } => Ok(match engine.collection_iterator_advance(*id, depth)? {
            Some(item) => (item, false),
            None => (V::Undefined, true),
        }),
    }
}

pub(super) fn async_delegate_request(input: Option<DelegateInput>) -> R<Request> {
    match input {
        None => Ok(Request::Next),
        Some(DelegateInput::Next(value)) => Ok(Request::NextValue(value)),
        Some(DelegateInput::Return(value)) => Ok(Request::Return(value)),
        Some(DelegateInput::Throw(value)) => Ok(Request::Throw(value)),
    }
}

pub(super) fn delegate_result(engine: &Engine, value: V) -> R<(V, bool)> {
    let V::Object(id) = value else { return Err(invalid()); };
    engine.state.lock().unwrap().objects.get(id).and_then(super::array_from_async::pull_record)
        .map(|(value, done)| (value.clone(), done)).ok_or_else(invalid)
}

// Even a finally-free sync generator may be forwarding return to a script
// iterator which answers done:false. Keep every edge in that case.
// Native iterators have no return hook; dropping their edge leaves aliases alone.
pub(super) async fn return_from_delegate(engine: &Engine, delegate: Delegate, value: V, at: usize, depth: usize) -> R<(V,bool)> {
    let Delegate::SyncGenerator { id } = delegate else { return Ok((value,true)); };
    Box::pin(advance_impl(engine, id, depth, false, false, at, Resume::Return(value))).await
}

pub(super) fn complete_delegate(engine: &Engine, cursor: &mut Cursor, stmt: &Stmt, value: V, depth: usize) -> R<()> {
    cursor.delegate = None;
    if let S::YieldStarBind(name, constant, _) = &stmt.kind {
        engine.step(stmt.at, depth)?;
        engine.bind(cursor.scope(), name, value, *constant)?;
    }
    Ok(())
}

async fn advance_impl(engine: &Engine, id: usize, depth: usize, asynchronous: bool, direct: bool, at: usize, input: Resume) -> R<(V, bool)> {
    // Restriction belongs to this call tree, not shared state or the caller.
    let scoped;
    let engine = if !asynchronous && !engine.sync_turn {
        scoped = Engine { sync_turn: true, ..engine.clone() };
        &scoped
    } else { engine };
    engine.step(at, depth)?;
    let cursor = {
        let mut state = engine.state.lock().unwrap();
        if !direct && state.generator_pull_tails.contains_key(&id) {
            return Err(concurrent_pull());
        }
        let slot = state.generators.get_mut(id).ok_or_else(invalid)?;
        match slot {
            Slot::Running | Slot::AsyncBusy(_) => {
                return Err(fault("type", "Generator is already running", at, false));
            }
            Slot::Done | Slot::AsyncDone => None,
            Slot::Ready(cursor) => {
                let cursor = cursor.clone();
                *slot = if asynchronous { Slot::AsyncBusy(cursor.clone()) } else { Slot::Running };
                state.running_generators += 1;
                Some(cursor)
            }
        }
    };
    let Some(mut cursor) = cursor else {
        return match input {
            Resume::Next(_) => Ok((V::Undefined, true)),
            Resume::Throw(value) => Err(engine.thrown(value, usize::MAX)?),
            Resume::Return(value) => Ok((value, true)),
            Resume::RejectedReturn(error) => Err(error),
        };
    };
    let mut running = Running {
        engine,
        id,
        armed: true,
        asynchronous,
        sync_delegate: cursor.sync_delegate(),
    };
    let function = Arc::clone(&cursor.function);
    let code = AsyncCode::for_body(&function.body, function.asynchronous).ok_or_else(invalid)?;
    if code.structured() {
        cursor.set_scope(cursor.scope());
    }
    let (input, mut delegate_input) = cursor.split_delegate_input(input);
    if matches!(input, Resume::RejectedReturn(_)) { running.sync_delegate = None; }
    cursor.next = match cursor.resume(engine, &code, input, depth)? {
        Control::Next(next) => next,
        Control::Done(value) => return Ok((value, true)),
    };
    loop {
        let origin = code.get(cursor.next);
        code.align_item_loops(&mut cursor, origin);
        if let Some(entry) = origin {
            if !matches!(entry.op, Op::Statement(_) | Op::Test(..) | Op::Eval(_)) {
                let index = cursor.next;
                match code.structural_turn(engine, id, &mut cursor, index, entry, depth).await {
                    Ok(Control::Next(next)) => { cursor.next = next; continue; }
                    Ok(Control::Done(value)) => return Ok((value, true)),
                    Err(error) if matches!(entry.op, Op::OpenItems(..) | Op::NextItem { .. }) => {
                        cursor.next = code.catch_fault(engine, &mut cursor, entry, error, depth)?;
                        continue;
                    }
                    Err(error) => return Err(error),
                }
            }
        }
        match ordinary_turn(engine, origin, &mut cursor, &mut running, delegate_input.take(), depth).await {
            Ok(None) => {}
            Ok(Some((value, done))) => {
                if let (true, Some(origin)) = (done, origin) {
                    match code.return_value(engine, &mut cursor, origin, value, depth)? {
                        Control::Next(next) => { cursor.next = next; continue; }
                        Control::Done(value) => return Ok((value, true)),
                    }
                }
                if !done { running.finish(Slot::Ready(cursor)); }
                return Ok((value, done));
            }
            Err(error) => {
                let Some(origin) = origin else { return Err(error); };
                cursor.next = code.catch_fault(engine, &mut cursor, origin, error, depth)?;
                close_delegate(engine, cursor.delegate.take());
                running.sync_delegate = None;
            }
        }
    }
}

async fn ordinary_turn(
    engine: &Engine, origin: Option<Instruction<'_>>,
    cursor: &mut Cursor, running: &mut Running<'_>, input: Option<DelegateInput>, depth: usize,
) -> R<Option<(V, bool)>> {
    let asynchronous = running.asynchronous;
    {
        let (stmt, depth) = if let Some(entry) = origin {
            match entry.op {
                Op::Statement(stmt) => (stmt, depth + entry.nesting),
                Op::Test(test, otherwise) => {
                    engine.checkpoint(entry.at, depth + entry.nesting + 1).await?;
                    let condition = engine.eval(test, cursor.scope(), depth + entry.nesting + 2).await?;
                    cursor.next = if condition.truthy() { cursor.next + 1 } else { otherwise };
                    return Ok(None);
                }
                Op::Eval(expr) => {
                    engine.checkpoint(entry.at, depth + entry.nesting + 1).await?;
                    engine.eval(expr, cursor.scope(), depth + entry.nesting + 2).await?;
                    cursor.next += 1;
                    return Ok(None);
                }
                _ => return Err(invalid()),
            }
        } else {
            return Ok(Some((V::Undefined, true)));
        };
        if let Some(delegate) = cursor.delegate.as_mut() {
            let returning = matches!(input, Some(DelegateInput::Return(_)));
            let (value, done) = if let Delegate::AsyncGenerator { id } = *delegate {
                let pull = scheduler::queue_delegate_pull(engine, running.id, id, async_delegate_request(input)?, depth + 1, false)?;
                delegate_result(engine, engine.resolve(pull, depth + 2).await?)?
            } else if let Delegate::Script(h) = *delegate {
                h.forward(engine,input,stmt.at,depth+1).await?
            } else if let Some(DelegateInput::Return(value)) = input {
                return_from_delegate(engine, *delegate, value, stmt.at, depth + 1).await?
            } else {
                step_delegate(engine, delegate, input, stmt.at, depth + 1).await?
            };
            let adopt_delegated = !matches!(delegate, Delegate::AsyncGenerator { .. }) && !returning;
            let script = matches!(delegate,Delegate::Script(_));
            running.sync_delegate = if done { None } else { cursor.sync_delegate() };
            let value = if asynchronous && !script {
                let value = if adopt_delegated {
                    scheduler::adopt_thenable(engine, value, depth + 2, false)?
                } else { value };
                engine.resolve(value, depth + 2).await?
            } else { value };
            if !done {
                return Ok(Some((value, false)));
            }
            if returning {
                cursor.delegate = None;
                return Ok(Some((value, true)));
            }
            complete_delegate(engine, cursor, stmt, value, depth + 1)?;
            cursor.next += 1;
            return Ok(None);
        }

        // Function values are also serialized by the existing runtime. Keep
        // the no-suspension guarantee even for a generator called after restore.
        let mut stopped = None;
        let valid = if asynchronous {
            lower::async_generator_statement(stmt)
        } else {
            lower::generator_statement(stmt, &mut |at| match engine.step(at, depth + 1) {
                Ok(()) => true,
                Err(error) => {
                    stopped = Some(error);
                    false
                }
            })
        };
        if !valid {
            return Err(stopped.unwrap_or_else(invalid));
        }
        if let Some(expr) = stmt.kind.delegated_yield() {
            engine.checkpoint(stmt.at, depth + 1).await?;
            cursor.delegate = Some(delegate_from(engine, engine.eval(expr, cursor.scope(), depth + 2).await?, stmt.at, depth + 1, asynchronous).await?);
            return Ok(None);
        }
        cursor.next += 1;
        if let Some(expr) = stmt.kind.plain_yield() {
            engine.checkpoint(stmt.at, depth + 1).await?;
            let value = match expr {
                Some(expr) => engine.eval(expr, cursor.scope(), depth + 2).await?,
                None => V::Undefined,
            };
            let value = if asynchronous {
                let value = scheduler::adopt_thenable(engine, value, depth + 2, false)?;
                engine.resolve(value, depth + 2).await?
            } else { value };
            return Ok(Some((value, false)));
        }
        match engine.stmt(stmt, cursor.scope(), depth + 1).await? {
            Flow::Next(_) => {}
            Flow::Return(value) => {
                let value = if asynchronous {
                    let value = scheduler::adopt_thenable(engine, value, depth + 2, false)?;
                    engine.resolve(value, depth + 2).await?
                } else { value };
                return Ok(Some((value, true)));
            }
            _ => return Err(invalid()),
        }
        Ok(None)
    }
}
