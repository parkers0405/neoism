//! Serializable statement and expression continuations over the bounded evaluator.
use super::*;
use std::collections::BTreeSet;

struct Program<'a> {
    lists: Vec<Vec<usize>>,
    nodes: Vec<(&'a Stmt, [usize; 3])>,
    switch_lists: Vec<Vec<usize>>,
}

impl<'a> Program<'a> {
    fn new(body: &'a [Stmt]) -> Self {
        let mut program = Self { lists: vec![], nodes: vec![], switch_lists: vec![] };
        program.list(body);
        // Append initializer nodes after the original index so existing snapshots keep their IDs.
        for id in 0..program.nodes.len() {
            if let S::For(Some(init), ..) = &program.nodes[id].0.kind {
                program.nodes[id].1[1] = program.node(init);
            }
        }
        program
    }

    fn list(&mut self, body: &'a [Stmt]) -> usize {
        let id = self.lists.len();
        self.lists.push(Vec::new());
        self.lists[id] = body.iter().map(|stmt| self.node(stmt)).collect();
        id
    }

    fn node(&mut self, stmt: &'a Stmt) -> usize {
        // Keep the traversal order (and thus saved IDs) for pre-finally programs.
        let extra = match &stmt.kind {
            S::Block(body) => [self.list(body), 0, 0],
            S::If(_, yes, no) => [self.node(yes), no.as_ref().map_or(0, |s| self.node(s)), 0],
            S::While(_, body) | S::For(_, _, _, body) | S::ForOf(_, _, _, body)
            | S::ForOfPattern(_, _, _, body) | S::ForOfAssign(_, _, body)
            | S::ForAwaitOf(_, _, _, body) | S::ForIn(_, _, _, body)
            | S::DoWhile(_, body) | S::Label(body) => [self.node(body), 0, 0],
            S::Switch(_, cases) => {
                let lists = cases.iter().map(|case| self.list(&case.body)).collect();
                let id = self.switch_lists.len();
                self.switch_lists.push(lists);
                [id, 0, 0]
            }
            S::Try(body, _, catch) => [self.list(body), self.list(catch), 0],
            S::TryFinally(body, catch, cleanup) => [
                self.list(body), catch.as_ref().map_or(0, |h| self.list(&h.body)), self.list(cleanup),
            ],
            S::TryPattern(body, _, catch, cleanup) => [
                self.list(body), self.list(catch), cleanup.as_ref().map_or(0, |body| self.list(body)),
            ],
            _ => [0, 0, 0],
        };
        let id = self.nodes.len();
        self.nodes.push((stmt, extra));
        id
    }
}

#[derive(Clone, Serialize, Deserialize)]
pub(super) enum Frame {
    ScriptLoop { id: usize, env: usize, depth: usize, #[serde(default)] mode: script_iterator::Mode, phase: script_iterator::Phase, pending: Option<ScriptPending>, close: Option<R<Flow>> },
    List { id: usize, next: usize, env: usize, depth: usize },
    Loop { id: usize, initial: usize, env: usize, depth: usize, items: Option<usize>, index: usize },
    Catch { id: usize, env: usize, depth: usize },
    BindResume { id: usize, env: usize },
    Expression { id: usize, env: usize, depth: usize, stack: Vec<Operand> },
    Enter { id: usize, env: usize, depth: usize },
    Binding {
        id: usize, env: usize, depth: usize, index: usize, stack: Option<Vec<Operand>>,
        // Older Binding frames suspend in the initializer and have no pattern path.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pattern: Option<Vec<binding::Parent>>,
    },
    LoopHeader { id: usize, initial: usize, env: usize, depth: usize, index: usize, phase: Header, stack: Option<Vec<Operand>> },
    Finally { id: usize, env: usize, depth: usize, phase: FinallyPhase },
    // Declaration or assignment in an item loop; retain the existing wire tag.
    // The Loop below holds the snapshot and next index.
    ForOfBinding {
        id: usize, env: usize, depth: usize, pattern: Vec<binding::Parent>, stack: Vec<Operand>,
        // Only an awaited promise in an assignment head differs from the snapshot item.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        resolved: Option<V>,
    },
    // The function body has not started. Only arguments after the current
    // parameter remain; the environment and walk already hold prior bindings.
    Parameters { env: usize, depth: usize, index: usize, args: VecDeque<V>, pending: Option<ParameterBinding> },
    // The catch scope and caught object already exist; only a default is pending.
    CatchBinding { id: usize, env: usize, depth: usize, pattern: Vec<binding::Parent>, stack: Vec<Operand> },
    // Before binding. The original item is still in the preceding Loop's snapshot.
    ForOfItem { id: usize, depth: usize, #[serde(default, skip_serializing_if = "Option::is_none")] adopted: Option<usize> },
    Switch { id: usize, env: usize, depth: usize, phase: SwitchPhase },
    Label { id: usize },
    GeneratorLoop { id: usize, env: usize, depth: usize, generator: usize, item: Option<V> },
    CollectionLoop { id: usize, env: usize, depth: usize, collection: usize, index: usize, item: Option<V> },
    CollectionIteratorLoop {
        id: usize, env: usize, depth: usize,
        #[serde(deserialize_with = "web_url::saved_iterator")]
        iterator: usize,
        item: Option<V>,
    },
    AsyncGeneratorPull {
        generator: usize, index: usize, phase: Option<AsyncPullPhase>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        closing: Option<LoopClose>,
    },
}

#[derive(Clone, Serialize, Deserialize)]
pub(super) enum ScriptPending { Running(Vec<Frame>), Ready(V), Waiting(usize) }

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct LoopClose {
    origin: usize,
    prior: R<Flow>,
}

impl LoopClose {
    fn valid(&self, cursor: &generator::Cursor, index: usize, program: &Program<'_>, outer: &[Frame],
        arrays: usize, objects: usize, valid_value: &dyn Fn(&V) -> bool) -> bool {
        cursor.valid_loop_close(self.origin, index) && valid_close_prior(&self.prior,program,outer,arrays,objects,valid_value)
    }
}

fn valid_close_prior(prior: &R<Flow>, program: &Program<'_>, outer: &[Frame], arrays: usize, objects: usize, valid_value: &dyn Fn(&V)->bool) -> bool {
        match prior {
            Err(error) => !error.fatal && error.valid_payload(arrays, objects),
            Ok(Flow::Break) => true,
            Ok(Flow::Return(value)) => valid_value(value),
            Ok(Flow::BreakTo(at) | Flow::ContinueTo(at)) => outer.iter().any(|frame| {
                let id = match (prior, frame) {
                    (Ok(Flow::BreakTo(_)), Frame::Label { id }) => *id,
                    (Ok(Flow::ContinueTo(_)), Frame::Loop { id, .. } | Frame::ScriptLoop { id, .. } | Frame::GeneratorLoop { id, .. }
                        | Frame::CollectionLoop { id, .. } | Frame::CollectionIteratorLoop { id, .. }) => *id,
                    _ => return false,
                };
                program.nodes.get(id).is_some_and(|(stmt, _)| stmt.at == *at)
            }),
            Ok(Flow::Next(_) | Flow::Continue) => false,
        }
}

fn finish_loop_close(prior: R<Flow>, result: R<()>) -> R<Flow> {
    generator::complete_loop_close(prior, result).map(|flow| {
        if matches!(flow, Flow::Break) { Flow::Next(V::Undefined) } else { flow }
    })
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) enum AsyncPullPhase {
    AsyncDelegate(usize),
    AsyncDelegateReturn(usize),
    CollectionDelegate { cursor: usize, promise: usize },
    ItemAwait(usize),
    GeneratorItemPull(usize),
    GeneratorItemClose(usize),
    Statement(Vec<Frame>),
    Value(V),
    // The iterator has already stepped. Never re-read the array or pull the
    // synchronous generator again to recover the pending value.
    Delegated { promise: usize, delegate: generator::Delegate, done: bool },
}

#[derive(Clone, Serialize, Deserialize)]
pub(super) enum SwitchPhase {
    // The discriminant runs in the surrounding environment.
    Discriminant(Option<Vec<Operand>>),
    // The switch scope already exists, and all earlier tests have failed.
    Case { index: usize, discriminant: V, stack: Option<Vec<Operand>> },
    // Only case bodies run from this point onward, in the same switch scope.
    Body { next: usize },
}

#[derive(Clone, Serialize, Deserialize)]
pub(super) struct ParameterBinding {
    pattern: Vec<binding::Parent>,
    stack: Vec<Operand>,
}

#[derive(Clone, Serialize, Deserialize)]
pub(super) enum FinallyPhase {
    Try,
    Catch,
    // A suspension inside cleanup must keep the prior completion, not run cleanup again.
    Cleanup(R<Flow>),
}

#[derive(Clone, Copy, Serialize, Deserialize)]
pub(super) enum Header { Init, Update, Test, Source }

impl Header {
    fn expr(self, stmt: &Stmt) -> Option<&Expr> {
        match (self, &stmt.kind) {
            (Self::Update, S::For(_, _, expr, _)) => expr.as_ref(),
            (Self::Test, S::For(_, expr, _, _)) => expr.as_ref(),
            (Self::Test, S::While(expr, _) | S::DoWhile(expr, _)) => Some(expr),
            (Self::Source, _) => stmt.kind.item_loop().map(|(_, _, source, _)| source),
            _ => None,
        }
    }
}

#[derive(Clone, Serialize, Deserialize)]
pub(super) struct Operand {
    path: Vec<usize>,
    values: Vec<V>,
    #[serde(default)]
    reference: Option<Reference>,
    // Keep the original direct-function activation field readable by new runtimes.
    #[serde(default)]
    activation: Option<Activation>,
    #[serde(default)]
    waiting: Option<V>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    completed: Option<V>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    array: Option<Box<ArrayActivation>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    json_reviver: Option<Box<ReviverActivation>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    json_replacer: Option<Box<ReplacerActivation>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    regex_replacement: Option<Box<RegexReplacementActivation>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    promise_try: Option<Box<CallState>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    promise_executor: Option<Box<ExecutorActivation>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    spread: Option<SpreadDraft>,
    // Present only while child 1 (a pattern key or default) is running.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    assignment: Option<Vec<binding::Parent>>,
}

#[derive(Clone, Serialize, Deserialize)]
pub(super) struct Activation {
    function: Arc<Function>,
    frames: Vec<Frame>,
}

#[derive(Clone, Serialize, Deserialize)]
pub(super) struct ArrayActivation {
    iteration: array_callbacks::Iteration,
    // None means parked between callbacks; otherwise resume the current item or comparison.
    callback: Option<Box<CallState>>,
}

#[derive(Clone, Serialize, Deserialize)]
pub(super) enum CallState {
    Function(Activation),
    Array(Box<ArrayActivation>),
    JsonReviver(Box<ReviverActivation>),
    JsonReplacer(Box<ReplacerActivation>),
    PromiseTry(Box<CallState>),
    PromiseExecutor(Box<ExecutorActivation>),
    RegexReplacement(Box<RegexReplacementActivation>),
}

type ReviverActivation = ClosureActivation<json_reviver::Iteration>;
type ReplacerActivation = ClosureActivation<json_stringify::Iteration>;
type RegexReplacementActivation = ClosureActivation<regex::Replacement>;

#[derive(Clone, Serialize, Deserialize)]
pub(super) struct ClosureActivation<I> {
    iteration: I,
    // The closure is already saved in iteration; only its in-flight frames are needed.
    frames: Option<Vec<Frame>>,
}

#[derive(Clone, Serialize, Deserialize)]
pub(super) struct ExecutorActivation {
    slot: usize,
    callback: CallState,
}

pub(super) enum Call {
    Value(V),
    Suspend { state: CallState, at: usize, depth: usize, stop: scheduler::Stop },
}

fn function_call(function: Arc<Function>, result: Drive) -> R<Call> {
    match result {
        Drive::Finished(flow) => function_value(flow).map(Call::Value),
        Drive::Suspended { frames, at, depth, stop } => Ok(Call::Suspend {
            state: CallState::Function(Activation { function, frames }), at, depth, stop,
        }),
    }
}

async fn start_call(
    engine: &Engine, callee: V, args: Vec<V>, at: usize, depth: usize,
    pause: &PauseHandle, root_turn: bool,
) -> R<Call> {
    let (callee, args) = match engine.prepare_function_helper(callee, args)? {
        function_surface::Dispatch::Bound(v) => return Ok(Call::Value(v)),
        function_surface::Dispatch::Call(f, args) => (f, args),
    };
    if let V::Function(function, captured, _) = callee {
        if function.generator {
            engine.step(at, depth)?;
            return generator::start(engine, function, captured, args, depth + 1).map(Call::Value);
        }
        if function.asynchronous {
            return scheduler::start(engine, function, captured, args, depth, pause).await.map(Call::Value);
        }
        engine.step(at, depth)?;
        let result = start_function(engine, &function, captured, args, depth + 1, pause, root_turn).await?;
        return function_call(function, result);
    }
    if let V::Builtin(name) = &callee {
        if name == "JSON.parse" {
            engine.step(0, depth)?;
            let mut args = args.into_iter();
            let first = args.next().unwrap_or(V::Undefined);
            let iteration = match json_reviver::prepare(engine, first, args.next().as_ref(), depth + 1)? {
                json_reviver::Parse::Value(value) => return Ok(Call::Value(value)),
                json_reviver::Parse::Revive(iteration) => iteration,
            };
            let state = ReviverActivation { iteration, frames: None };
            return drive_closure(engine, state, &Value::Null, depth + 1, pause, root_turn).await;
        }
        if name == "JSON.stringify" {
            engine.step(0, depth)?;
            engine.step(0, depth + 1)?;
            let mut args = args.into_iter();
            let first = args.next().unwrap_or(V::Undefined);
            let replacer = args.next();
            let space = args.next();
            let iteration = match json_stringify::prepare(engine, first, replacer.as_ref(), space.as_ref(), depth + 1)? {
                json_stringify::Stringify::Value(value) => return Ok(Call::Value(value)),
                json_stringify::Stringify::Replace(iteration) => iteration,
            };
            let state = ReplacerActivation { iteration, frames: None };
            return drive_closure(engine, state, &Value::Null, depth + 1, pause, root_turn).await;
        }
        if crate::members::Wide::from_static(name).is_some() || matches!(name.as_str(), "Object.groupBy" | "Map.groupBy" | "Array.from" | "Uint8Array.from") {
            engine.step(0, depth)?;
            engine.step(0, depth + 1)?;
            let iteration = if crate::members::Wide::from_static(name).is_some() || matches!(name.as_str(), "Array.from" | "Uint8Array.from") {
                match array_callbacks::Iteration::from_source(engine, args, depth + 1, name)? {
                    array_callbacks::ArrayFrom::Copy(value) => return Ok(Call::Value(value)),
                    array_callbacks::ArrayFrom::Map(iteration) => iteration,
                }
            } else { array_callbacks::Iteration::group_by(engine, args, depth + 1, name == "Map.groupBy")? };
            return drive_array(engine, ArrayActivation { iteration, callback: None }, &Value::Null, depth + 1, pause, root_turn).await;
        }
    }
    if matches!(&callee, V::Builtin(name) if name == "Promise.try") {
        engine.step(at, depth)?;
        let mut args = args.into_iter();
        let callback = args.next().unwrap_or(V::Undefined);
        let result = Box::pin(start_call(engine, callback, args.collect(), at, depth + 2, pause, root_turn)).await;
        return finish_promise_try(engine, result, depth);
    }
    if let V::Method(receiver, name) = &callee {
        if let (V::Str(input), Some(search), Some(callback)) = (receiver.as_ref(), args.first(), args.get(1)) {
            if matches!(name.as_str(), "replace" | "replaceAll") && regex::replacement_callable(callback) {
                engine.step(0, depth)?;
                engine.step(0, depth + 1)?;
                let all = name == "replaceAll";
                let iteration = if let V::RegExp(id) = search {
                    engine.regexp_replacement(*id, input.clone(), callback, all, depth + 1)?
                } else { engine.literal_replacement(input.clone(), search, callback, all, depth + 1)? };
                let Some(iteration) = iteration else {
                    return Ok(Call::Value(V::Str(input.clone())));
                };
                let state = RegexReplacementActivation { iteration, frames: None };
                return drive_closure(engine, state, &Value::Null, depth + 1, pause, root_turn).await;
            }
        }
        if let V::Collection(map) = receiver.as_ref() {
            if name == "getOrInsertComputed" {
                let iteration = match array_callbacks::Iteration::map_compute(engine, *map, args, depth + 1)? {
                    Ok(value) => return Ok(Call::Value(value)),
                    Err(iteration) => iteration,
                };
                return drive_array(engine, ArrayActivation { iteration, callback: None }, &Value::Null, depth + 1, pause, root_turn).await;
            }
        }
        if matches!(receiver.as_ref(), V::Collection(_) | V::SearchParams(_)) && name == "forEach" {
            engine.step(0, depth)?;
            let iteration = array_callbacks::Iteration::collection_for_each(engine, receiver.as_ref().clone(), args, depth + 1)?;
            let state = ArrayActivation { iteration, callback: None };
            return drive_array(engine, state, &Value::Null, depth + 1, pause, root_turn).await;
        }
        if let (V::Array(array), Some(method)) = (receiver.as_ref(), array_callbacks::Method::named(name)) {
            engine.step(0, depth)?;
            engine.step(0, depth + 1)?;
            let iteration = array_callbacks::Iteration::new(engine, method, *array, args, depth + 1)?;
            let state = ArrayActivation { iteration, callback: None };
            return drive_array(engine, state, &Value::Null, depth + 1, pause, root_turn).await;
        }
        if let V::ByteCodec(id) = receiver.as_ref() {
            if engine.uint8_iteration(*id, name, args.first()) {
                engine.step(0, depth)?;
                let iteration = array_callbacks::Iteration::uint8(engine, *id, name, &args, depth + 1)?;
                return drive_array(engine, ArrayActivation { iteration, callback: None }, &Value::Null, depth + 1, pause, root_turn).await;
            }
        }
        if let (V::ByteCodec(id), "toSorted", Some(callback)) = (receiver.as_ref(), name.as_str(), args.first()) {
            if !matches!(callback, V::Undefined) {
                engine.step(0, depth)?;
                let iteration = array_callbacks::Iteration::sort_bytes(engine, *id, callback.clone(), depth + 1)?;
                return drive_array(engine, ArrayActivation { iteration, callback: None }, &Value::Null, depth + 1, pause, root_turn).await;
            }
        }
    }
    engine.call_impl(callee, args, depth, Some(pause)).await.map(Call::Value)
}

// A script callback runs in the reaction's job, even if declared async. It
// does not need an intermediate promise slot just to return to that job.
pub(super) async fn start_reaction_call(
    engine: &Engine, callee: V, args: Vec<V>, depth: usize, pause: &PauseHandle,
) -> R<Call> {
    if let V::Function(function, captured, _) = callee {
        engine.step(0, depth)?;
        if function.generator {
            return generator::start(engine, function, captured, args, depth + 1).map(Call::Value);
        }
        let result = start_function(engine, &function, captured, args, depth + 1, pause, false).await?;
        return function_call(function, result);
    }
    start_call(engine, callee, args, 0, depth, pause, false).await
}

pub(super) async fn resume_call(
    engine: &Engine, state: CallState, value: &Value, depth: usize,
    pause: &PauseHandle, root_turn: bool,
) -> R<Call> {
    match state {
        CallState::Function(Activation { function, frames }) => {
            let result = resume_function(engine, &function, frames, depth + 1, value, pause, root_turn).await?;
            function_call(function, result)
        }
        CallState::Array(state) => drive_array(engine, *state, value, depth + 1, pause, root_turn).await,
        CallState::JsonReviver(state) => drive_closure(engine, *state, value, depth + 1, pause, root_turn).await,
        CallState::JsonReplacer(state) => drive_closure(engine, *state, value, depth + 1, pause, root_turn).await,
        CallState::RegexReplacement(state) => drive_closure(engine, *state, value, depth + 1, pause, root_turn).await,
        CallState::PromiseTry(callback) => {
            let result = Box::pin(resume_call(engine, *callback, value, depth + 2, pause, root_turn)).await;
            finish_promise_try(engine, result, depth)
        }
        CallState::PromiseExecutor(executor) => {
            let ExecutorActivation { slot, callback } = *executor;
            let result = Box::pin(resume_call(engine, callback, value, depth + 1, pause, root_turn)).await;
            finish_promise_executor(engine, slot, result)
        }
    }
}

fn finish_promise_try(engine: &Engine, result: R<Call>, depth: usize) -> R<Call> {
    match result {
        Ok(Call::Suspend { state, at, depth, stop }) => Ok(Call::Suspend {
            state: CallState::PromiseTry(Box::new(state)), at, depth, stop,
        }),
        Ok(Call::Value(value)) => engine.finish_promise_try(Ok(value), depth + 1, true).map(Call::Value),
        Err(error) => engine.finish_promise_try(Err(error), depth + 1, true).map(Call::Value),
    }
}

fn finish_promise_executor(engine: &Engine, slot: usize, result: R<Call>) -> R<Call> {
    match result {
        Ok(Call::Suspend { state: callback, at, depth, stop }) => Ok(Call::Suspend {
            state: CallState::PromiseExecutor(Box::new(ExecutorActivation { slot, callback })), at, depth, stop,
        }),
        outcome => scheduler::finish_executor(engine, slot, outcome.map(drop)).map(Call::Value),
    }
}

fn drive_array<'a>(
    engine: &'a Engine, mut state: ArrayActivation, resume_value: &'a Value, depth: usize,
    pause: &'a PauseHandle, root_turn: bool,
) -> BoxFuture<'a, R<Call>> {
    async move {
        if !state.iteration.valid_collection_cursor(&engine.state.lock().unwrap(), state.callback.is_some()) {
            return Err(fault("checkpoint", "Invalid SillyScript collection callback cursor", 0, true));
        }
        let starts_async = matches!(&state.iteration.callback, V::Function(function, ..) if function.asynchronous);
        let mut resume = state.callback.take();
        loop {
            let call = if let Some(callback) = resume.take() {
                resume_call(engine, *callback, resume_value, depth + 1, pause, root_turn).await
            } else {
                // Direct async callbacks still form the array of promises eagerly.
                // The scheduler parks new jobs if another branch owns the resume value.
                if !starts_async {
                    if let Some((at, depth)) = scheduler::owner_site(engine) {
                        return Ok(Call::Suspend { state: CallState::Array(Box::new(state)), at, depth, stop: scheduler::Stop::Parked });
                    }
                }
                let Some(args) = state.iteration.next_args(engine, depth).await? else {
                    return state.iteration.finish(engine, depth).map(Call::Value);
                };
                if state.iteration.copies_generator() {
                    Ok(Call::Value(args.into_iter().next().expect("generator supplied item")))
                } else {
                    start_call(engine, state.iteration.callback.clone(), args, 0, depth + 1, pause, root_turn).await
                }
            };
            let call = match call {
                Ok(call) => call,
                Err(error) => {
                    return Err(state.iteration.close_source(engine, depth, error).await);
                }
            };
            match call {
                Call::Value(value) => {
                    match state.iteration.accept(engine, value, depth) {
                        Ok(Some(value)) => return Ok(Call::Value(value)),
                        Ok(None) => {},
                        Err(error) => {
                            return Err(state.iteration.close_source(engine, depth, error).await);
                        }
                    }
                }
                Call::Suspend { state: callback, at, depth, stop } => {
                    state.callback = Some(Box::new(callback));
                    return Ok(Call::Suspend { state: CallState::Array(Box::new(state)), at, depth, stop });
                }
            }
        }
    }.boxed()
}

trait ClosureCursor: Sized + Send + 'static {
    fn callback(&self) -> &V;
    fn next_args(&mut self, engine: &Engine, depth: usize) -> R<Vec<V>>;
    fn accept(&mut self, engine: &Engine, value: V, depth: usize) -> R<Option<V>>;
    fn save(state: ClosureActivation<Self>) -> CallState;
}

impl ClosureCursor for json_reviver::Iteration {
    fn callback(&self) -> &V { &self.callback }
    fn next_args(&mut self, engine: &Engine, depth: usize) -> R<Vec<V>> { self.next_args(engine, depth) }
    fn accept(&mut self, engine: &Engine, value: V, _: usize) -> R<Option<V>> { self.accept(engine, value) }
    fn save(state: ReviverActivation) -> CallState { CallState::JsonReviver(Box::new(state)) }
}

impl ClosureCursor for json_stringify::Iteration {
    fn callback(&self) -> &V { &self.callback }
    fn next_args(&mut self, engine: &Engine, depth: usize) -> R<Vec<V>> { self.next_args(engine, depth) }
    fn accept(&mut self, engine: &Engine, value: V, depth: usize) -> R<Option<V>> { self.accept(engine, value, depth) }
    fn save(state: ReplacerActivation) -> CallState { CallState::JsonReplacer(Box::new(state)) }
}

impl ClosureCursor for regex::Replacement {
    fn callback(&self) -> &V { &self.callback }
    fn next_args(&mut self, engine: &Engine, _: usize) -> R<Vec<V>> { self.next_args(engine) }
    fn accept(&mut self, engine: &Engine, value: V, depth: usize) -> R<Option<V>> { self.accept(engine, value, depth) }
    fn save(state: RegexReplacementActivation) -> CallState { CallState::RegexReplacement(Box::new(state)) }
}

fn drive_closure<'a, I: ClosureCursor>(
    engine: &'a Engine, mut state: ClosureActivation<I>, resume_value: &'a Value, depth: usize,
    pause: &'a PauseHandle, root_turn: bool,
) -> BoxFuture<'a, R<Call>> {
    async move {
        loop {
            let call = if let Some(frames) = state.frames.take() {
                let V::Function(function, ..) = state.iteration.callback() else { unreachable!() };
                let activation = CallState::Function(Activation { function: function.clone(), frames });
                resume_call(engine, activation, resume_value, depth + 1, pause, root_turn).await?
            } else {
                if let Some((at, depth)) = scheduler::owner_site(engine) {
                    return Ok(Call::Suspend { state: I::save(state), at, depth, stop: scheduler::Stop::Parked });
                }
                let args = state.iteration.next_args(engine, depth)?;
                start_call(engine, state.iteration.callback().clone(), args, 0, depth + 1, pause, root_turn).await?
            };
            match call {
                Call::Value(value) => {
                    if let Some(value) = state.iteration.accept(engine, value, depth)? {
                        return Ok(Call::Value(value));
                    }
                }
                Call::Suspend { state: CallState::Function(activation), at, depth, stop } => {
                    state.frames = Some(activation.frames);
                    return Ok(Call::Suspend { state: I::save(state), at, depth, stop });
                }
                Call::Suspend { .. } => unreachable!("callback is a synchronous script closure"),
            }
        }
    }.boxed()
}

impl Operand {
    fn valid_class_construct(&self,envs:&[Env])->bool {
        let ([V::Function(marker,env,n)],Some(a))=(self.values.as_slice(),&self.activation) else{return false};
        let (Some(site),Some(scope))=(marker.body.first().map(|s|s.at),envs.get(*env)) else{return false};
        if !matches!(scope.vars.get(&format!("#decl:{site}")),Some((V::Function(_,e,id),true)) if e==env && id==n){return false;}
        if !matches!(a.frames.first(),Some(Frame::List{id:0,env:active,..}) if envs.get(*active).is_some_and(|s|s.parent==Some(*env))){return false;}
        scope.vars.iter().any(|(key,v)|key.strip_prefix("#class:").is_some_and(|name|matches!(v,(V::Function(_,e,id),true) if e==env && id==n) &&
            matches!(scope.vars.get(&format!("#new:{name}")),Some((V::Function(f,e,_),true)) if e==env && bounded_json(f,MAX_CHECKPOINT_BYTES).ok().zip(bounded_json(&a.function,MAX_CHECKPOINT_BYTES).ok()).is_some_and(|(x,y)|x==y))))
    }
    fn new(path: Vec<usize>) -> Self {
        Self { path, values: vec![], reference: None, activation: None, waiting: None, completed: None, array: None, json_reviver: None, json_replacer: None, regex_replacement: None, promise_try: None, promise_executor: None, spread: None, assignment: None }
    }

    fn has_closure_callback(&self) -> bool {
        self.json_reviver.is_some() || self.json_replacer.is_some() || self.regex_replacement.is_some()
    }

    fn valid_accessor(&self, symbols:&BTreeMap<usize,usize>, links: &prototype::Links, objects: &[BTreeMap<String, V>], descriptors: &getters::Descriptors, scopes: &[Env], write: bool) -> bool {
        let [receiver @ (V::Object(id) | V::GetterRecord(id)), raw, tail @ ..] = self.values.as_slice() else { return false; };
        let (holder,key)=if let Some(s)=getters::symbol(raw){(getters::symbol_store(links,symbols,objects,*id,s),getters::symbol_name(s))}else if let V::Str(k)=raw{(prototype::owner(links,objects,*id,k),k.as_str())}else{return false};
        let Some(holder)=holder else{return false};
        if tail.len() != usize::from(write) { return false; }
        if self.reference.is_some() || self.waiting.is_some() || self.array.is_some() || self.has_closure_callback()
            || self.promise_try.is_some() || self.promise_executor.is_some() || self.spread.is_some() || self.assignment.is_some()
            || !descriptors.get(&holder).is_some_and(|keys| keys.contains(key)) { return false; }
        let Some((function, captured, _)) = objects[holder].get(key).and_then(|slot| getters::callback(slot,write)) else { return false; };
        let Some(active) = &self.activation else { return self.completed.is_some(); };
        let Some(Frame::List { id: 0, env, .. }) = active.frames.first() else { return false; };
        self.completed.is_none() && scopes.get(*env).is_some_and(|scope| scope.parent == Some(captured)
            && matches!(scope.vars.get("this"), Some((v, _)) if equal(v,receiver)))
            && bounded_json(function, MAX_CHECKPOINT_BYTES).is_ok_and(|expected| bounded_json(&active.function, expected.len()) == Ok(expected))
    }

    fn exclusive_closure_callback(&self) -> bool {
        self.values.is_empty() && self.reference.is_none() && self.activation.is_none()
            && self.waiting.is_none() && self.completed.is_none() && self.array.is_none()
            && self.promise_try.is_none() && self.promise_executor.is_none()
            && self.spread.is_none() && self.assignment.is_none()
            && [self.json_reviver.is_some(), self.json_replacer.is_some(), self.regex_replacement.is_some()]
                .into_iter().filter(|present| *present).count() == 1
    }

    fn next_child(&self) -> usize {
        // A spread call keeps the callee in values, like an ordinary call. Its
        // draft counts source operands rather than the expanded argument count.
        self.spread.as_ref().map_or(self.values.len(), |draft| self.values.len().saturating_add(draft.next()))
    }

    fn save_call(&mut self, state: CallState) {
        match state {
            CallState::Function(activation) => self.activation = Some(activation),
            CallState::Array(array) => self.array = Some(array),
            CallState::JsonReviver(reviver) => self.json_reviver = Some(reviver),
            CallState::JsonReplacer(replacer) => self.json_replacer = Some(replacer),
            CallState::RegexReplacement(replacement) => self.regex_replacement = Some(replacement),
            CallState::PromiseTry(callback) => self.promise_try = Some(callback),
            CallState::PromiseExecutor(executor) => self.promise_executor = Some(executor),
        }
    }
}

fn resumable_expr(stmt: &Stmt, producer: bool) -> Option<&Expr> {
    match &stmt.kind {
        S::Expr(expr) | S::Return(Some(expr)) | S::If(expr, ..) | S::Throw(expr) => Some(expr),
        S::Yield(Some(expr)) | S::YieldBind(_, _, Some(expr)) | S::YieldStar(expr) | S::YieldStarBind(_, _, expr) if producer => Some(expr),
        S::Bind(_) | S::Destructure(..) if stmt.kind.declaration(1).is_none() =>
            stmt.kind.declaration(0).and_then(|(_, _, expr)| expr),
        _ => None,
    }
}

fn child(expr: &Expr, index: usize) -> Option<&Expr> {
    match &expr.kind {
        E::Array(items) | E::KeyedGetterObject(items) | E::Sequence(items) | E::Template { substitutions: items, .. } => items.get(index),
        E::Object(items) | E::GetterObject(items) => items.get(index).map(|(_, value)| value),
        E::SpreadArray(_) | E::SpreadObject(_) | E::ComputedObject(_) => expr.kind.draft_child(index),
        E::Call(callee, _) | E::ChainCall(callee, _, _) | E::SpreadCall(callee, _, _) | E::Construct(callee, _) | E::SpreadConstruct(callee, _) if index == 0 => Some(callee),
        E::Construct(..) | E::SpreadConstruct(..) | E::Call(..) | E::ChainCall(..) | E::SpreadCall(..) => expr.kind.call_argument(index - 1).map(|(_, arg)| arg),
        E::Await(value) | E::Unary(_, value) | E::Chain(value) if index == 0 => Some(value),
        E::Assign(_, _, value) if index == 0 => Some(value),
        E::DestructureAssign(_, value) if index == 0 => Some(value),
        E::Assign(target, _, _) if index == 1 || index == 2 => member_part(target, index - 1),
        E::Update(target, ..) => member_part(target, index),
        E::Binary(_, a, b) | E::Member(a, b) | E::ChainMember(a, b, _) | E::Delete(a, b) => {
            [a.as_ref(), b.as_ref()].get(index).copied()
        }
        E::Conditional(test, a, b) => [test.as_ref(), a.as_ref(), b.as_ref()].get(index).copied(),
        _ => None,
    }
}

fn member_part(target: &Expr, index: usize) -> Option<&Expr> {
    let E::Member(base, key) = &target.kind else { return None; };
    [base.as_ref(), key.as_ref()].get(index).copied()
}

fn needs_continuation(expr: &Expr) -> bool {
    // Chain steps must return a short-circuit outcome, not the fallback
    // evaluator's already-normalized undefined.
    expr.kind.is_chain_step() || expr.kind.is_call() || expr.kind.is_construct() || matches!(expr.kind, E::Member(..) | E::Await(..) | E::DestructureAssign(..))
        || matches!(&expr.kind, E::Assign(target,..) | E::Update(target,..) if matches!(target.kind,E::Member(..)))
        || (0..).map_while(|index| child(expr, index)).any(needs_continuation)
}

struct OperandSite<'a> {
    expr: &'a Expr,
    depth: usize,
    assignment: Option<binding::Walk<'a>>,
}

impl<'a> OperandSite<'a> {
    fn new(expr: &'a Expr, depth: usize) -> Self {
        Self { expr, depth, assignment: None }
    }
}

fn restore_operands<'a>(
    mut expr: &'a Expr, stack: &[Operand], mut depth: usize, state: &State, max_depth: usize,
) -> Option<Vec<OperandSite<'a>>> {
    if stack.is_empty() || stack.len() > max_depth.saturating_add(1) { return None; }
    let mut sites = Vec::with_capacity(stack.len());
    for (level, frame) in stack.iter().enumerate() {
        let next_child = stack.get(level + 1).and_then(|next| next.path.get(level)).copied();
        if depth >= max_depth.min(crate::VALUE_DEPTH) || frame.path.len() != level
            || (level != 0 && !frame.path.starts_with(&stack[level - 1].path))
            || (matches!(expr.kind, E::Template { .. })
                && (next_child != Some(frame.values.len()) || !frame.values.iter().all(|v| matches!(v, V::Str(_)))))
            || ((expr.kind.is_chain_step() || matches!(expr.kind, E::Chain(..)))
                && next_child.is_some_and(|index| index != frame.next_child()
                    || (expr.kind.is_optional_step() && matches!(frame.values.first(), Some(V::Null | V::Undefined)))))
        {
            return None;
        }
        let valid_spread = match (&expr.kind, &frame.spread) {
            (E::SpreadArray(_) | E::SpreadObject(_) | E::ComputedObject(_), Some(draft)) => {
                frame.values.is_empty() && next_child == Some(draft.next()) && draft.valid(&expr.kind, state)
            }
            (E::SpreadCall(..) | E::SpreadConstruct(..), Some(draft)) => {
                frame.values.len() == 1 && next_child == Some(frame.next_child()) && draft.valid(&expr.kind, state)
            }
            (E::SpreadConstruct(..),None) if next_child.is_none() && frame.activation.is_some() => frame.valid_class_construct(&state.envs),
            (E::SpreadCall(..) | E::SpreadConstruct(..), None) => frame.values.is_empty() && matches!(next_child, Some(0) | None),
            (E::SpreadArray(_) | E::SpreadObject(_) | E::ComputedObject(_), None) | (_, Some(_)) => false,
            _ => true,
        };
        if !valid_spread { return None; }

        // A suspended member mutation is either collecting its LHS, reading
        // the captured accessor, evaluating the RHS, or finishing the setter.
        // Do not let a malformed child path reinterpret a value as a reference.
        if matches!(&expr.kind, E::Assign(t,..) | E::Update(t,..) if matches!(t.kind,E::Member(..))) {
            if !valid_parameter_operand(frame, state, max_depth) { return None; }
            if let Some(index) = next_child {
                if frame.activation.is_some() || frame.completed.is_some() || frame.waiting.is_some()
                    || frame.array.is_some() || frame.has_closure_callback() { return None; }
                let valid = match (&expr.kind, index) {
                    (E::Assign(_,op,_), 0) => frame.reference.is_some() && frame.values.len() == usize::from(op != "=")
                        && !frame.values.first().is_some_and(|old| skips_assignment(op,old)),
                    (E::Assign(..), 1 | 2) => frame.reference.is_none() && frame.values.len() == index - 1,
                    (E::Update(..), 0 | 1) => frame.reference.is_none() && frame.values.len() == index,
                    // Checked against the actual child and descriptor below.
                    (E::Assign(..), 3) | (E::Update(..), 2) => true,
                    _ => false,
                };
                if !valid || matches!(frame.reference,Some(Reference::Binding(..))) { return None; }
            }
        }

        let mut site = OperandSite::new(expr, depth);
        if frame.array.as_ref().is_some_and(|array| !array.iteration.valid_collection_cursor(state, array.callback.is_some())) {
            return None;
        }
        if frame.has_closure_callback() && (!expr.kind.is_call() || next_child.is_some() || !frame.exclusive_closure_callback()) {
            return None;
        }
        if frame.promise_try.is_some()
            && (!expr.kind.is_call() || next_child.is_some() || frame.activation.is_some()
                || frame.array.is_some() || frame.completed.is_some() || frame.waiting.is_some())
        {
            return None;
        }
        if let Some(executor) = &frame.promise_executor {
            if !expr.kind.is_construct() || next_child.is_some()
                || executor.slot >= state.promises.len() || !frame.values.is_empty()
                || frame.reference.is_some() || frame.activation.is_some() || frame.array.is_some()
                || frame.completed.is_some() || frame.waiting.is_some()
            {
                return None;
            }
        }
        if matches!(expr.kind, E::Delete(..))
            && (next_child != Some(frame.values.len()) || frame.reference.is_some()
                || frame.activation.is_some() || frame.array.is_some() || frame.completed.is_some()
                || frame.waiting.is_some() || !frame.values.iter().all(|v| valid_saved_value(v, state, max_depth)))
        {
            return None;
        }
        if matches!(expr.kind, E::DestructureAssign(..))
            && (frame.reference.is_some() || frame.activation.is_some() || frame.array.is_some()
                || frame.completed.is_some() || frame.waiting.is_some())
        {
            return None;
        }
        match (&expr.kind, &frame.assignment, next_child) {
            (E::DestructureAssign(pattern, _), Some(path), Some(1)) => {
                let [rhs] = frame.values.as_slice() else { return None; };
                if !valid_saved_value(rhs, state, max_depth) { return None; }
                let (walk, pending, eval_depth) = binding::Walk::restore(pattern, depth + 1, path, state, max_depth)?;
                // The outermost container must still refer to the saved RHS.
                if !binding::matches_source(path, rhs) { return None; }
                site.assignment = Some(walk);
                expr = pending;
                depth = eval_depth;
            }
            (E::DestructureAssign(..), None, Some(0)) if frame.values.is_empty() => {
                expr = child(expr, 0)?;
                depth += 1;
            }
            (E::DestructureAssign(..), ..) | (_, Some(_), _) => return None,
            // A captured accessor read uses the target's ordinary member-call
            // continuation, not another evaluation of its receiver and key.
            (E::Assign(target, _, _), None, Some(3)) | (E::Update(target, ..), None, Some(2)) => {
                let reference=frame.reference.as_ref()?;
                let read = stack.get(level + 1)?;
                if !frame.values.is_empty() || !matches!(target.kind,E::Member(..))
                    || matches!(&expr.kind,E::Assign(_,op,_) if op == "=")
                    || !matches!(read.values.as_slice(), [V::Object(r) | V::GetterRecord(r),k] if match reference { Reference::Object(id,key)=>id==r && matches!(k,V::Str(s) if s.as_str()==key),Reference::Symbol(id,s)=>id==r && getters::symbol(k)==Some(*s),_=>false })
                    || !read.valid_accessor(&state.symbol_records,&state.prototypes,&state.objects,&state.getters,&state.envs,false) { return None; }
                expr = target;
                depth += 1;
            }
            (_, None, Some(index)) => {
                expr = child(expr, index)?;
                depth += 1;
            }
            (_, None, None) => {
                if level + 1 != stack.len() || !(checkpoint::is_suspend(expr)
                    || ((frame.activation.is_some() || frame.array.is_some() || frame.has_closure_callback() || frame.promise_try.is_some() || frame.completed.is_some()) && expr.kind.is_call())
                    || (matches!(expr.kind, E::Member(..) | E::ChainMember(..)) && frame.valid_accessor(&state.symbol_records,&state.prototypes,&state.objects, &state.getters, &state.envs,false))
                    || (matches!(&expr.kind, E::Assign(t,..) | E::Update(t,..) if matches!(t.kind,E::Member(..)))
                        && frame.valid_accessor(&state.symbol_records,&state.prototypes,&state.objects, &state.getters, &state.envs,true) && valid_saved_value(&frame.values[2],state,max_depth))
                    || (expr.kind.is_construct() && (frame.promise_executor.is_some()
                        || frame.valid_class_construct(&state.envs)
                        || matches!(frame.completed, Some(V::Promise(slot)) if slot < state.promises.len())))
                    || (matches!(frame.waiting, Some(V::Promise(_))) && matches!(expr.kind, E::Await(..))))
                {
                    return None;
                }
            }
        }
        sites.push(site);
    }
    Some(sites)
}

enum Expression {
    Value(V),
    Suspend { at: usize, stack: Vec<Operand>, stop: scheduler::Stop },
}

fn suspend_expression(at: usize, mut stack: Vec<Operand>, sites: Vec<OperandSite<'_>>, stop: scheduler::Stop) -> Expression {
    for (frame, site) in stack.iter_mut().zip(sites) {
        frame.assignment = site.assignment.map(binding::Walk::save);
    }
    Expression::Suspend { at, stack, stop }
}

struct PatternSuspension {
    at: usize,
    stack: Vec<Operand>,
    stop: scheduler::Stop,
    pattern: Vec<binding::Parent>,
}

#[allow(clippy::too_many_arguments)]
async fn apply_pattern(
    engine: &Engine, mut walk: binding::Walk<'_>, env: usize, mode: PatternMode, at: usize,
    mut evaluated: Expression, pause: &PauseHandle, root_turn: bool,
) -> R<Option<PatternSuspension>> {
    loop {
        let value = match evaluated {
            Expression::Value(value) => value,
            Expression::Suspend { at, stack, stop } => {
                return Ok(Some(PatternSuspension { at, stack, stop, pattern: walk.save() }));
            }
        };
        let Some((expr, depth)) = walk.advance_with_mode(engine, env, value, mode, at)? else { return Ok(None); };
        evaluated = expression(engine, expr, env, depth, None, pause, root_turn).await?;
    }
}

fn for_of_item<'a>(previous: &'a Frame, id: usize, depth: usize, state: &'a State) -> Option<(usize, &'a V)> {
    match previous {
        Frame::Loop { id: loop_id, env, depth: loop_depth, items: Some(items), index, .. }
            if *loop_id == id && *loop_depth == depth => {
                Some((*env, state.arrays.get(*items)?.get(index.checked_sub(1)?)?))
            }
        Frame::GeneratorLoop { id: loop_id, env, depth: loop_depth, item: Some(item), .. }
        | Frame::ScriptLoop { id: loop_id, env, depth: loop_depth, phase: script_iterator::Phase::Body(_,_,item), .. }
        | Frame::CollectionLoop { id: loop_id, env, depth: loop_depth, item: Some(item), .. }
        | Frame::CollectionIteratorLoop { id: loop_id, env, depth: loop_depth, item: Some(item), .. }
            if *loop_id == id && *loop_depth == depth => Some((*env, item)),
        _ => None,
    }
}

#[allow(clippy::too_many_arguments)]
fn restore_for_of_binding<'a>(
    stmt: &'a Stmt, id: usize, env: usize, depth: usize, path: &[binding::Parent], resolved: Option<&V>,
    previous: &Frame, state: &State, max_depth: usize,
) -> Option<(PatternMode, binding::Walk<'a>, &'a Expr, usize)> {
    let (BindingTarget::Pattern(root), mode, _, _) = stmt.kind.item_loop()? else { return None; };
    let (outer, item) = for_of_item(previous, id, depth, state)?;
    let (walk, root, eval_depth) = match mode {
        PatternMode::Declare(_) if resolved.is_none() && state.envs.get(env)?.parent == Some(outer) => {
            binding::Walk::restore(root, depth + 1, path, state, max_depth)?
        }
        PatternMode::Assign if env == outer => {
            let value = if !matches!(previous,Frame::ScriptLoop { .. }) && matches!(stmt.kind, S::ForAwaitOf(..))
                && (matches!(item, V::Promise(_)) || (matches!(item, V::Object(_)) && resolved.is_some())) {
                resolved.filter(|value| !matches!(value, V::Promise(_)) && valid_saved_value(value, state, max_depth))?
            } else if resolved.is_none() {
                item
            } else {
                return None;
            };
            binding::Walk::restore_for_of_assignment(root, depth + 1, path, state, max_depth, value)?
        }
        _ => return None,
    };
    Some((mode, walk, root, eval_depth))
}

pub(super) async fn start_function(
    engine: &Engine, function: &Function, captured: usize, args: Vec<V>, depth: usize,
    pause: &PauseHandle, root_turn: bool,
) -> R<Drive> {
    if function.generator {
        return Err(fault("checkpoint", "Invalid SillyScript generator activation", 0, true));
    }
    let args = engine.bound_args(captured, args)?;
    let env = engine.function_env(function, captured, &args, depth)?;
    // Async callbacks can keep forming a promise array while another branch
    // owns the resume value, but must not start effectful parameter bindings yet.
    let parked = function.asynchronous && scheduler::has_owner(engine);
    if let Some(parameters) = &function.parameter_patterns {
        let args = binding::parameter_args(parameters, args);
        if parked {
            return Ok(Drive::Suspended {
                frames: vec![Frame::Parameters { env, depth, index: 0, args, pending: None }],
                at: 0, depth, stop: scheduler::Stop::Parked,
            });
        }
        return run_parameters(engine, function, parameters, env, depth, 0, args, None, &Value::Null, pause, root_turn).await;
    }
    if parked {
        engine.step(0, depth + 1)?;
        return Ok(Drive::Suspended {
            frames: vec![Frame::List { id: 0, next: 0, env, depth: depth + 1 }],
            at: 0, depth: depth + 1, stop: scheduler::Stop::Parked,
        });
    }
    drive(engine, &function.body, Some((0, env, depth + 1)), None, &Value::Null, pause, root_turn).await
}

pub(super) async fn resume_function(
    engine: &Engine, function: &Function, mut frames: Vec<Frame>, expected_depth: usize,
    value: &Value, pause: &PauseHandle, root_turn: bool,
) -> R<Drive> {
    if function.generator {
        return Err(fault("checkpoint", "Invalid SillyScript generator activation", 0, true));
    }
    if matches!(frames.as_slice(), [Frame::Parameters { .. }]) {
        let Some(Frame::Parameters { env, depth, index, args, pending }) = frames.pop() else { unreachable!() };
        let invalid = || fault("checkpoint", "Invalid SillyScript parameter continuation", 0, true);
        let parameters = function.parameter_patterns.as_ref().ok_or_else(invalid)?;
        let max_depth = engine.limits.value_depth();
        if !function.params.is_empty() || depth != expected_depth || depth >= max_depth {
            return Err(invalid());
        }
        let restored = {
            let state = engine.state.lock().unwrap();
            let scope = state.envs.get(env).filter(|scope| scope.parent.is_some_and(|parent| parent < env))
                .ok_or_else(invalid)?;
            let remaining = parameters.items.len().checked_sub(index)
                .and_then(|count| count.checked_sub(usize::from(pending.is_some())))
                .ok_or_else(invalid)?;
            if (parameters.rest.is_none() && args.len() > remaining)
                || args.len() > engine.limits.allocation_limit() / 64
                || !args.iter().all(|arg| valid_saved_value(arg, &state, max_depth))
            {
                return Err(invalid());
            }
            if let Some(ParameterBinding { pattern, stack }) = pending {
                let root = parameters.items.get(index).ok_or_else(invalid)?;
                let (walk, expr, eval_depth) = binding::Walk::restore(root, depth, &pattern, &state, max_depth)
                    .ok_or_else(invalid)?;
                if eval_depth.saturating_add(stack.len().saturating_sub(1)) >= max_depth
                    || restore_operands(expr, &stack, eval_depth, &state, max_depth).is_none()
                    || !stack.iter().all(|operand| valid_parameter_operand(operand, &state, max_depth))
                {
                    return Err(invalid());
                }
                Some((walk, expr, eval_depth, stack))
            } else {
                if !function.asynchronous || index != 0 || !scope.vars.is_empty() {
                    return Err(invalid());
                }
                None
            }
        };
        return run_parameters(engine, function, parameters, env, depth, index, args, restored, value, pause, root_turn).await;
    }
    drive(engine, &function.body, None, Some(frames), value, pause, root_turn).await
}

pub(super) fn valid_saved_value(mut value: &V, state: &State, max_depth: usize) -> bool {
    for _ in 0..max_depth {
        match value {
            V::Method(receiver, name) if matches!(receiver.as_ref(), V::CollectionIterator(_)) && !matches!(name.as_str(),"next" | realm_surface::SELF) => return false,
            V::Method(receiver, name) if matches!(receiver.as_ref(), V::Url(_)) && !crate::members::url_method(name) => return false,
            V::Method(receiver, name) if !blocked(name) => value = receiver,
            V::Method(..) => return false,
            V::Array(id) => return *id < state.arrays.len(),
            V::Object(id) => return *id < state.objects.len() && !state.getters.contains_key(id),
            V::GetterRecord(id) => return state.getters.contains_key(id),
            V::Promise(id) => return *id < state.promises.len(),
            V::Resolver { slot, .. } => return *slot < state.promises.len(),
            V::Generator(id) => return *id < state.generators.len(),
            V::RegExp(id) => return state.regex.contains(*id),
            V::Date(date) => return date.valid_identity(state.function_ids),
            V::Url(id) => return state.urls.contains(*id),
            V::Collection(id) => return state.collections.contains(*id),
            V::CollectionIterator(id) => return *id < state.collection_iterators.len(),
            V::Function(_, env, id) => return *env < state.envs.len() && *id < state.function_ids,
            _ => return true,
        }
    }
    false
}

fn valid_parameter_operand(operand: &Operand, state: &State, max_depth: usize) -> bool {
    let valid_reference = match &operand.reference {
        Some(Reference::ArrayLength(id)) => *id < state.arrays.len(),
        None => true,
        Some(Reference::Binding(env, name)) => *env < state.envs.len() && !lower::reserved(name) && !blocked(name),
        Some(Reference::Array(id, index)) => *id < state.arrays.len() && *index < u32::MAX as usize,
        Some(Reference::Object(id, key)) => *id < state.objects.len() && !blocked(key),
        Some(Reference::Symbol(id,_)) => *id < state.objects.len(),
        Some(Reference::UrlProperty(id, key)) => state.urls.contains(*id) && crate::members::url_setter(key),
        Some(Reference::RegExpIndex(id)) => state.regex.contains(*id),
        Some(Reference::ByteIndex(id, _)) => state.byte_codecs.elements(*id).is_some(),
    };
    valid_reference && operand.values.iter().chain(&operand.waiting).chain(&operand.completed)
        .all(|value| valid_saved_value(value, state, max_depth))
}

type RestoredBinding<'a> = (binding::Walk<'a>, &'a Expr, usize, Vec<Operand>);

#[allow(clippy::too_many_arguments)]
fn run_parameters<'a>(
    engine: &'a Engine, function: &'a Function, parameters: &'a lower::ParameterPatterns, env: usize,
    depth: usize, mut index: usize, mut args: VecDeque<V>, mut restored: Option<RestoredBinding<'a>>,
    value: &'a Value, pause: &'a PauseHandle, root_turn: bool,
) -> BoxFuture<'a, R<Drive>> {
    async move {
        while let Some(pattern) = parameters.items.get(index) {
            let (walk, evaluated) = if let Some((walk, expr, eval_depth, stack)) = restored.take() {
                let evaluated = expression(engine, expr, env, eval_depth, Some((stack, value)), pause, root_turn).await?;
                (walk, evaluated)
            } else {
                let arg = args.pop_front().unwrap_or(V::Undefined);
                (binding::Walk::new(pattern, depth), Expression::Value(arg))
            };
            if let Some(PatternSuspension { at, stack, stop, pattern }) =
                apply_pattern(engine, walk, env, PatternMode::Declare(false), usize::MAX, evaluated, pause, root_turn).await?
            {
                let pending = Some(ParameterBinding { pattern, stack });
                return Ok(Drive::Suspended {
                    frames: vec![Frame::Parameters { env, depth, index, args, pending }], at, depth, stop,
                });
            }
            index += 1;
        }
        if let Some(name) = &parameters.rest {
            binding::bind_parameter_rest(engine, env, name, args, depth)?;
        }
        drive(engine, &function.body, Some((0, env, depth + 1)), None, value, pause, root_turn).await
    }.boxed()
}

fn await_ready(engine: &Engine, value: &V, depth: usize, pause: &PauseHandle, root_turn: bool) -> Option<R<V>> {
    if root_turn && matches!(value, V::Promise(_)) && pause.is_requested()
        && checkpoint::ready_to_pause(engine)
    {
        return None;
    }
    scheduler::resolve_ready(engine, value, depth)
}

async fn expression(
    engine: &Engine, root: &Expr, env: usize, depth: usize,
    saved: Option<(Vec<Operand>, &Value)>,
    pause: &PauseHandle,
    root_turn: bool,
) -> R<Expression> {
    let (mut stack, mut sites, mut result) = if let Some((mut stack, value)) = saved {
        let mut sites = restore_operands(root, &stack, depth, &engine.state.lock().unwrap(), engine.limits.max_depth)
            .ok_or_else(|| fault("checkpoint", "Invalid SillyScript expression frame", root.at, true))?;
        let site = sites.last().unwrap();
        let leaf = stack.last_mut().unwrap();
        let at = site.expr.at;
        let value = if let Some(completed) = leaf.completed.take() {
            completed
        } else if let Some(state) = leaf.activation.take().map(CallState::Function)
            .or_else(|| leaf.array.take().map(CallState::Array))
            .or_else(|| leaf.json_reviver.take().map(CallState::JsonReviver))
            .or_else(|| leaf.json_replacer.take().map(CallState::JsonReplacer))
            .or_else(|| leaf.regex_replacement.take().map(CallState::RegexReplacement))
            .or_else(|| leaf.promise_try.take().map(CallState::PromiseTry))
            .or_else(|| leaf.promise_executor.take().map(CallState::PromiseExecutor))
        {
            let call_depth = site.depth + 1;
            match resume_call(engine, state, value, call_depth, pause, root_turn).await
                .map_err(|mut error| { error.at.get_or_insert(at); error })?
            {
                Call::Value(value) if scheduler::has_owner(engine) => {
                    leaf.completed = Some(value);
                    return Ok(suspend_expression(at, stack, sites, scheduler::Stop::Parked));
                }
                Call::Value(value) => value,
                Call::Suspend { state, at, stop, .. } => {
                    leaf.save_call(state);
                    return Ok(suspend_expression(at, stack, sites, stop));
                }
            }
        } else if let Some(waiting) = leaf.waiting.clone() {
            let wait_depth = site.depth + 1;
            match await_ready(engine, &waiting, wait_depth, pause, root_turn) {
                Some(value) => value?,
                None => return Ok(suspend_expression(at, stack, sites, scheduler::Stop::Wait(waiting, wait_depth))),
            }
        } else {
            // Match declaration bindings: import a resumed value at the
            // innermost pending pattern expression's root depth.
            let import_depth = sites.windows(2).rev().find_map(|pair| {
                pair[0].assignment.as_ref().map(|_| pair[1].depth)
            }).unwrap_or(depth);
            engine.from_json(value, import_depth)?
        };
        let value = if matches!(site.expr.kind, E::Assign(..) | E::Update(..)) { leaf.values.pop().expect("validated setter result") } else { value };
        stack.pop();
        sites.pop();
        (stack, sites, Some(Some(value)))
    } else if !needs_continuation(root) {
        // The root would immediately delegate to eval and pop both stacks.
        // Keep eval's normal checkpoints without allocating transient frames.
        return engine.eval(root, env, depth).await.map(Expression::Value);
    } else {
        (vec![Operand::new(vec![])], vec![OperandSite::new(root, depth)], None)
    };
    while let Some(frame) = stack.last_mut() {
        let member_callee = frame.path.last() == Some(&0) && sites.iter().rev().nth(1).is_some_and(|parent| parent.expr.kind.is_call());
        let site = sites.last_mut().unwrap();
        let expr = site.expr;
        let depth = site.depth;
        // Some(None) means the child short-circuited. Propagate it immediately
        // through the spine; only ordinary values ever enter saved frames.
        if let Some(outcome) = result.take() {
            let value = match outcome {
                Some(value) => value,
                None if expr.kind.is_chain_step() => {
                    stack.pop();
                    sites.pop();
                    result = Some(None);
                    continue;
                }
                None => V::Undefined,
            };
            if let E::DestructureAssign(pattern, _) = &expr.kind {
                // Keep the walk live between operands. Only a suspension needs
                // to serialize its cursor and the already-resolved keys.
                let mut walk = if let Some(walk) = site.assignment.take() {
                    walk
                } else {
                    engine.reserve(literal_spread::owned_clone_bytes(&value))?;
                    frame.values.push(value.clone());
                    binding::Walk::new(pattern, depth + 1)
                };
                if let Some((pending, eval_depth)) = walk.advance_with_mode(engine, env, value, PatternMode::Assign, expr.at)? {
                    site.assignment = Some(walk);
                    let mut path = frame.path.clone();
                    path.push(1);
                    stack.push(Operand::new(path));
                    sites.push(OperandSite::new(pending, eval_depth));
                } else {
                    result = Some(Some(frame.values.pop().unwrap()));
                    stack.pop();
                    sites.pop();
                }
                continue;
            } else if let Some(draft) = &mut frame.spread {
                let operand = expr.kind.draft_child(draft.next()).expect("active draft operand");
                draft.accept(engine, &expr.kind, value, operand.at, depth)?;
            } else if matches!(expr.kind, E::Template { .. }) {
                // Save cooked substitutions in the operand frame, not raw mutable values.
                frame.values.push(engine.template_substitution(value).map_err(|mut error| {
                    error.at.get_or_insert(expr.at);
                    error
                })?);
            } else {
                frame.values.push(value);
            }
        } else if checkpoint::is_suspend(expr) {
            engine.step(expr.at, depth)?;
            return Ok(suspend_expression(expr.at, stack, sites, scheduler::Stop::Explicit));
        } else if !needs_continuation(expr) {
            result = Some(Some(engine.eval(expr, env, depth).await?));
            stack.pop();
            sites.pop();
            continue;
        } else {
            engine.checkpoint(expr.at, depth).await?;
            // Admit only the base slot until this chain step is known to run.
            let slots: usize = if expr.kind.is_chain_step() { 1 } else {
                (0..).map_while(|index| child(expr, index)).count()
            };
            engine.reserve(slots.saturating_mul(128).saturating_add(64))?;
            if !matches!(expr.kind, E::SpreadCall(..) | E::SpreadConstruct(..)) {
                frame.spread = SpreadDraft::new(&expr.kind);
            }
            if let E::Assign(target, op, _) = &expr.kind {
                if matches!(target.kind, E::Member(..)) {
                    engine.checkpoint(target.at, depth + 1).await?;
                } else {
                    let reference = engine.reference(target, env, depth + 1).await?;
                    if op != "=" {
                        frame.values.push(engine.read_reference(&reference)?);
                    }
                    frame.reference = Some(reference);
                }
            }
        }
        if let E::Assign(target, ..) | E::Update(target, ..) = &expr.kind {
            if frame.reference.is_none() && frame.values.len() == 2 {
                let key = frame.values.pop().unwrap();
                let base = frame.values.pop().unwrap();
                let reference = engine.member_reference(target.at, base, key)?;
                if !matches!(&expr.kind,E::Assign(_,op,_) if op == "=") {
                    if let Some((base,key)) = engine.accessor_target(&reference)? {
                        frame.reference = Some(reference);
                        let mut path = frame.path.clone();
                        path.push(if matches!(expr.kind,E::Update(..)) { 2 } else { 3 });
                        let mut read = Operand::new(path);
                        read.values.push(base);
                        engine.step(target.at, depth + 1)?;
                        stack.push(read);
                        sites.push(OperandSite::new(target, depth + 1));
                        result = Some(Some(key));
                        continue;
                    }
                    frame.values.push(engine.read_reference(&reference)?);
                }
                frame.reference = Some(reference);
            }
        }
        let count = frame.next_child();
        if expr.kind.is_chain_step() && count == 1 {
            if expr.kind.is_optional_step() && matches!(frame.values[0], V::Null | V::Undefined) {
                stack.pop();
                sites.pop();
                result = Some(None);
                continue;
            }
            let remaining = (1..).map_while(|index| child(expr, index)).count();
            engine.reserve(remaining.saturating_mul(128))?;
        }
        if count == 1 && matches!(expr.kind, E::SpreadCall(..) | E::SpreadConstruct(..)) && frame.spread.is_none() {
            frame.spread = SpreadDraft::new(&expr.kind);
        }
        let next = match &expr.kind {
            E::Conditional(..) if count == 1 => Some(if frame.values[0].truthy() { 1 } else { 2 }),
            E::Conditional(..) if count > 1 => None,
            E::Assign(..) if frame.reference.is_none() => Some(count + 1),
            E::Assign(_, op, _) if count == 1 && skips_assignment(op, &frame.values[0]) => None,
            E::Assign(_, op, _) => (count == usize::from(op != "=")).then_some(0),
            E::Update(..) if frame.reference.is_some() => None,
            E::Binary(op, ..) if count == 1 && ((op == "&&" && !frame.values[0].truthy())
                || (op == "||" && frame.values[0].truthy())
                || (op == "??" && !matches!(frame.values[0], V::Null | V::Undefined))) => None,
            _ => child(expr, count).map(|_| count),
        };
        if let Some(index) = next {
            let mut path = frame.path.clone();
            path.push(index);
            stack.push(Operand::new(path));
            sites.push(OperandSite::new(child(expr, index).expect("active operand"), depth + 1));
            continue;
        }
        let values = std::mem::take(&mut frame.values);
        let mut values = values.into_iter();
        let value = match &expr.kind {
            E::Template { quasis, .. } => engine.finish_template(quasis, values.as_slice()),
            E::Conditional(..) => Ok(values.nth(1).unwrap()),
            E::Sequence(_) => Ok(values.last().unwrap_or(V::Undefined)),
            E::Binary(op, ..) => {
                let left = values.next().unwrap();
                match values.next() {
                    None => Ok(left),
                    Some(right) if matches!(op.as_str(), "&&" | "||" | "??") => Ok(right),
                    Some(right) => engine.binary(op, left, right),
                }
            }
            E::Chain(..) => Ok(values.next().unwrap()),
            E::Member(..) | E::ChainMember(..) => {
                let base = values.next().unwrap();
                let raw = values.next().unwrap();
                let sym=getters::symbol(&raw);
                let key=if let Some(s)=sym{getters::symbol_name(s).to_owned()}else{engine.text(&raw)?};
                let receiver=if sym.is_some(){base.clone()}else{engine.accessor_base(&base,&key)};
                let holder=match sym{Some(s)=>engine.symbol_holder(&base,s),None=>Some(receiver.clone())};
                let getter=holder.map(|h|engine.own_getter(&h,&key)).transpose()?.flatten();
                if let Some(getter) = getter {
                        let base=receiver;
                        match start_call(engine, getter, vec![base.clone()], expr.at, depth + 1, pause, root_turn).await? {
                            Call::Value(value) if scheduler::has_owner(engine) => {
                                frame.values = vec![base, if sym.is_some(){raw}else{engine.string(key)?}];
                                frame.completed = Some(value);
                                return Ok(suspend_expression(expr.at, stack, sites, scheduler::Stop::Parked));
                            }
                            Call::Value(value) => Ok(value),
                            Call::Suspend { state, at, stop, .. } => {
                                frame.values = vec![base, if sym.is_some(){raw}else{engine.string(key)?}];
                                frame.save_call(state);
                                return Ok(suspend_expression(at, stack, sites, stop));
                            }
                        }
                } else if let Some(s)=sym {engine.iterator_member(&base,member_callee,s)}else{ engine.class_member(base, key, member_callee) }
            }
            E::Construct(..) | E::SpreadConstruct(..) | E::Call(..) | E::ChainCall(..) | E::SpreadCall(..) => {
                let callee = values.next().unwrap();
                if let Some(draft) = frame.spread.take() { values = draft.finish_arguments().into_iter(); }
                let factory = expr.kind.is_construct().then(||engine.class_factory(&callee)).flatten();
                let call = if let Some(f)=factory {
                    let result=start_call(engine,f,values.collect(),expr.at,depth+1,pause,root_turn).await;
                    if matches!(&result,Ok(Call::Suspend{..})){ frame.values.push(callee); }
                    result
                } else if expr.kind.is_construct() && matches!(&callee, V::Builtin(name) if name == "Date") {
                    engine.date_construct(values.as_slice(), depth + 1).map(Call::Value)
                } else if expr.kind.is_construct() && matches!(&callee, V::Builtin(name) if name == "Array") {
                    engine.array_construct(values.collect(), depth + 1).map(Call::Value)
                } else if expr.kind.is_construct() {
                    let argc = values.len();
                    let first = values.next().unwrap_or(V::Undefined);
                    let generator_kind = match &callee {
                        V::Builtin(name) if matches!(first, V::Generator(_)) => crate::members::Wide::named(name),
                        _ => None,
                    };
                    if let Some(kind) = generator_kind {
                        start_call(engine, V::Builtin(format!("{}.from", kind.name())), vec![first], expr.at, depth + 1, pause, root_turn).await
                    } else if matches!(&callee, V::Builtin(name) if name == "Promise") {
                        match engine.prepare_promise_executor(&expr.kind, &first, depth + 1) {
                            Ok((slot, args)) => {
                                let outcome = start_call(engine, first, Vec::from(args), expr.at, depth + 2, pause, root_turn).await;
                                finish_promise_executor(engine, slot, outcome)
                            }
                            Err(error) => Err(error),
                        }
                    } else {
                        // Other native constructors cannot suspend a script turn.
                        engine.construct(callee, first, values.next().unwrap_or(V::Undefined), values.next().unwrap_or(V::Undefined), argc, depth + 1).await.map(Call::Value)
                    }
                } else {
                    start_call(engine, callee, values.collect(), expr.at, depth + 1, pause, root_turn).await
                };
                match call {
                    Ok(Call::Value(value)) => Ok(value),
                    Ok(Call::Suspend { state, at, stop, .. }) => {
                        frame.save_call(state);
                        return Ok(suspend_expression(at, stack, sites, stop));
                    }
                    Err(error) => Err(error),
                }
            }
            E::Await(..) => {
                match scheduler::adopt_thenable(engine, values.next().unwrap(), depth + 1, true) {
                    Ok(value) => match await_ready(engine, &value, depth + 1, pause, root_turn) {
                        Some(value) => value,
                        None => {
                            frame.waiting = Some(value.clone());
                            return Ok(suspend_expression(expr.at, stack, sites, scheduler::Stop::Wait(value, depth + 1)));
                        }
                    },
                    Err(error) => Err(error),
                }
            }
            E::Unary(op, _) => engine.unary(op, values.next().unwrap()),
            E::Delete(..) => engine.delete_member(expr.at, depth, values.next().unwrap(), values.next().unwrap()),
            E::Array(_) => engine.array(values.collect()),
            E::KeyedGetterObject(_) => engine.keyed_getter_record(values),
            E::Object(pairs) => engine.object(pairs.iter().map(|(key, _)| key.clone()).zip(values).collect()),
            E::GetterObject(pairs) => engine.getter_record(pairs.iter().map(|(key, _)| key.clone()).zip(values)),
            E::SpreadArray(_) | E::SpreadObject(_) | E::ComputedObject(_) => {
                frame.spread.take().expect("active literal draft").finish(engine)
            }
            E::Assign(..) | E::Update(..) => {
                let first = values.next().unwrap();
                if matches!(&expr.kind,E::Assign(_,op,_) if skips_assignment(op,&first)) {
                    Ok(first)
                } else {
                    let (value, returned) = match &expr.kind {
                        E::Update(_,increment,prefix) => engine.update_values(first,*increment,*prefix)?,
                        E::Assign(_,op,_) => {
                            let value = if op == "=" { first } else { engine.assignment_value(op, first, values.next().unwrap())? };
                            (value.clone(),value)
                        }
                        _ => unreachable!(),
                    };
                    let reference = frame.reference.take().ok_or_else(|| fault("checkpoint", "Missing SillyScript assignment reference", expr.at, true))?;
                    if let Some((setter, base)) = engine.setter_for(&reference)? {
                        let key=match reference{Reference::Object(_,k)=>engine.string(k)?,Reference::Symbol(_,s)=>getters::symbol_value(s),_=>unreachable!()};
                        match start_call(engine, setter, vec![base.clone(),value], expr.at, depth + 1, pause, root_turn).await? {
                            Call::Value(_) if !scheduler::has_owner(engine) => (),
                            call => {
                                frame.values = vec![base,key,returned];
                                let (at, stop) = match call {
                                    Call::Value(_) => { frame.completed = Some(V::Undefined); (expr.at,scheduler::Stop::Parked) },
                                    Call::Suspend { state, at, stop, .. } => { frame.save_call(state); (at,stop) },
                                };
                                return Ok(suspend_expression(at, stack, sites, stop));
                            }
                        }
                    } else { engine.put_reference(reference, value)?; }
                    Ok(returned)
                }
            }
            _ => unreachable!(),
        };
        let value = value.map_err(|mut error| { error.at.get_or_insert(expr.at); error })?;
        if (expr.kind.is_call() || (expr.kind.is_construct() && matches!(value, V::Promise(_))))
            && scheduler::has_owner(engine)
        {
            frame.completed = Some(value);
            return Ok(suspend_expression(expr.at, stack, sites, scheduler::Stop::Parked));
        }
        result = Some(Some(value));
        stack.pop();
        sites.pop();
    }
    Ok(Expression::Value(result.unwrap().unwrap_or(V::Undefined)))
}

fn function_value(flow: Flow) -> R<V> {
    match flow {
        Flow::Return(value) => Ok(value),
        Flow::Next(_) => Ok(V::Undefined),
        _ => Err(fault("syntax", "break/continue outside loop", usize::MAX, false)),
    }
}

pub(super) enum Drive {
    Finished(Flow),
    Suspended { frames: Vec<Frame>, at: usize, depth: usize, stop: scheduler::Stop },
}

fn empty() -> R<Flow> {
    Ok(Flow::Next(V::Undefined))
}

pub(super) async fn run(
    engine: &Engine,
    body: &[Stmt],
    next: usize,
    saved: Option<Vec<Frame>>,
    resume_value: &Value,
    pause: &PauseHandle,
    output: &mut Option<Vec<u8>>,
) -> R<Flow> {
    let mut frames = saved;
    let branch_owned = scheduler::has_owner(engine);
    if branch_owned {
        scheduler::resume_owner(engine, resume_value, pause).await?;
        // Other branches, including async array callbacks parked before their
        // first statement, may now make progress. They never get this value.
        scheduler::pump(engine, pause).await?;
        if let Some((at, depth)) = scheduler::owner_site(engine) {
            *output = checkpoint::capture(engine, frames.as_deref().expect("branch owner has a saved root"), at, depth, false)?;
            return empty();
        }
    }
    let mut value = if branch_owned { &Value::Null } else { resume_value };
    'run: loop {
        match drive(engine, body, Some((next, 0, 0)), frames.take(), value, pause, true).await? {
            Drive::Finished(flow) => return Ok(flow),
            Drive::Suspended { frames: saved, at, depth, stop } => {
                if let scheduler::Stop::Wait(ref waiting, wait_depth) = stop {
                    loop {
                        engine.step(at, depth)?;
                        if scheduler::has_owner(engine) {
                            break;
                        }
                        if pause.is_requested() && checkpoint::ready_to_pause(engine) {
                            if let Some(bytes) = checkpoint::capture(engine, &saved, at, depth, true)? {
                                pause.requested.store(false, Ordering::Release);
                                *output = Some(bytes);
                                return empty();
                            }
                        }
                        scheduler::pump(engine, pause).await?;
                        if scheduler::has_owner(engine) {
                            break;
                        }
                        if scheduler::is_ready(engine, waiting, wait_depth) {
                            frames = Some(saved);
                            value = &Value::Null;
                            continue 'run;
                        }
                        tokio::select! {
                            _ = pause.notify.notified() => {},
                            _ = tokio::time::sleep(Duration::from_millis(5)) => {},
                        }
                    }
                }
                let owner = scheduler::owner_site(engine);
                let requested = owner.is_none() && matches!(stop, scheduler::Stop::Parked);
                let (at, depth) = owner.unwrap_or((at, depth));
                if let Some(bytes) = checkpoint::capture(engine, &saved, at, depth, requested)? {
                    if requested {
                        pause.requested.store(false, Ordering::Release);
                    }
                    *output = Some(bytes);
                    return empty();
                }
                // Dispatch beat a statement-boundary pause to the gate. Resume
                // at the saved boundary without clearing the pause request.
                frames = Some(saved);
                value = &Value::Null;
            }
        }
    }
}

pub(super) enum AsyncPull {
    Yield(V, generator::Cursor),
    Done(V),
    Suspended { index: usize, phase: AsyncPullPhase, at: usize, depth: usize, stop: scheduler::Stop },
}

pub(super) async fn pull_async_generator(
    engine: &Engine, id: usize, pull: Option<usize>, mut cursor: generator::Cursor, mut index: usize, mut phase: Option<AsyncPullPhase>,
    depth: usize, resume_value: &Value, pause: &PauseHandle, root_turn: bool, input: generator::Resume,
) -> R<AsyncPull> {
    use generator::{AsyncCode, Control};
    let function = Arc::clone(&cursor.function);
    let code = AsyncCode::new(&function.body)
        .ok_or_else(|| fault("checkpoint", "Invalid async generator body", 0, true))?;
    let structured = code.structured();
    if structured {
        cursor.set_scope(cursor.scope());
    } else if index > cursor.next {
        // The saved origin may still point at an already exhausted delegate.
        cursor.delegate = None;
    }
    let mut delegate_input = None;
    if phase.is_none() {
        // A saved phase has already consumed or discarded this pull's input.
        let (input, forwarded) = cursor.split_delegate_input(input);
        delegate_input = forwarded;
        index = match cursor.resume(engine, &code, input, depth)? {
            Control::Next(next) => next,
            Control::Done(value) => return Ok(AsyncPull::Done(value)),
        };
    }
    while let Some(entry) = code.get(index) {
        code.align_item_loops(&mut cursor, Some(entry));
        if let generator::Op::CloseItems(open) = entry.op {
            if cursor.has_items(open) {
                let result = if let Some(child) = cursor.async_items() {
                    match await_item_request(engine, id, child, &mut cursor, index, entry, depth, phase.take(), true, pause, root_turn) {
                        Ok(result) => result,
                        Err(suspended) => return Ok(suspended),
                    }
                } else { cursor.close_sync_items(engine, id, entry.at, depth + entry.nesting + 1).await };
                cursor.item_close_result(result)?;
            }
            index += 1;
            continue;
        }
        if let generator::Op::NextItem { binding, constant, end, await_item: true } = entry.op {
            let site_depth = depth + entry.nesting + 1;
            let wait_depth = site_depth + 1;
            let item = if let Some(child) = cursor.async_items() {
                match await_item_request(engine, id, child, &mut cursor, index, entry, depth, phase.take(), false, pause, root_turn) {
                    Ok(result) => cursor.finish_item_pull(result.and_then(|value| generator::delegate_result(engine, value))),
                    Err(suspended) => return Ok(suspended),
                }
            } else { match phase.take() {
                Some(AsyncPullPhase::ItemAwait(id)) => Ok(Some(V::Promise(id))),
                None => match cursor.pull_item(engine, id, index, entry.at, site_depth).await {
                    Ok(Some(item)) if cursor.script_items().is_some() => Ok(Some(item)),
                    Ok(Some(item)) => scheduler::adopt_thenable(engine, item, wait_depth, true).map(Some),
                    other => other,
                },
                _ => return Err(fault("checkpoint", "Invalid generator item continuation", entry.at, true)),
            } };
            let result = match item {
                Ok(None) => { index = end; continue; }
                Ok(Some(item)) => {
                    let Some(result) = (if cursor.script_items().is_some() { Some(Ok(item.clone())) } else { await_ready(engine, &item, wait_depth, pause, root_turn) }) else {
                        let V::Promise(slot) = item else { unreachable!("only promises can wait") };
                        cursor.next = index;
                        generator::park_busy(engine, id, &cursor);
                        return Ok(AsyncPull::Suspended { index, phase: AsyncPullPhase::ItemAwait(slot),
                            at: entry.at, depth: site_depth, stop: scheduler::Stop::Wait(item, wait_depth) });
                    };
                    match result {
                        Ok(value) => cursor.bind_item(engine, binding, constant, value, entry.at, site_depth).await,
                        Err(error) => Err(error),
                    }
                }
                Err(error) => Err(error),
            };
            index = match result {
                Ok(()) => index + 1,
                Err(mut error) => {
                    error.at.get_or_insert(entry.at);
                    code.catch_fault(engine, &mut cursor, entry, error, depth)?
                }
            };
            continue;
        }
        let Some(stmt) = entry.operand() else {
            match code.structural_turn(engine, id, &mut cursor, index, entry, depth).await {
                Ok(Control::Next(next)) => { index = next; continue; }
                Ok(Control::Done(value)) => return Ok(AsyncPull::Done(value)),
                Err(error) if matches!(entry.op, generator::Op::NextItem { .. }) => {
                    index = code.catch_fault(engine, &mut cursor, entry, error, depth)?;
                    continue;
                }
                Err(error) => return Err(error),
            }
        };
        match async_producer_turn(engine, id, pull, entry, stmt.as_ref(), &mut cursor, &mut index, phase.take(), delegate_input.take(),
            depth, resume_value, pause, root_turn, structured).await {
            Ok(Some(AsyncPull::Done(value))) => match code.return_value(engine, &mut cursor, entry, value, depth)? {
                Control::Next(next) => index = next,
                Control::Done(value) => return Ok(AsyncPull::Done(value)),
            },
            Ok(Some(outcome)) => return Ok(outcome),
            Ok(None) => {}
            Err(error) => {
                cursor.delegate = None; // Delegate errors close their edge in the producer turn.
                index = code.catch_fault(engine, &mut cursor, entry, error, depth)?;
            }
        }
    }
    Ok(AsyncPull::Done(V::Undefined))
}

fn await_item_request(engine: &Engine, owner: usize, child: usize, cursor: &mut generator::Cursor,
    index: usize, entry: generator::Instruction<'_>, depth: usize, saved: Option<AsyncPullPhase>,
    closing: bool, pause: &PauseHandle, root_turn: bool) -> Result<R<V>, AsyncPull> {
    let depth = depth + entry.nesting + 1;
    let promise = match saved {
        Some(AsyncPullPhase::GeneratorItemClose(slot)) if closing => V::Promise(slot),
        Some(AsyncPullPhase::GeneratorItemPull(slot)) if !closing => V::Promise(slot),
        None => {
            cursor.next = index;
            generator::park_busy(engine, owner, cursor);
            let request = if closing { generator::Request::Return(V::Undefined) } else { generator::Request::Next };
            match scheduler::queue_item_pull(engine, owner, child, request, depth, true) {
                Ok(value) => value,
                Err(error) => return Ok(Err(error)),
            }
        }
        _ => return Ok(Err(fault("checkpoint", "Invalid generator loop request", entry.at, true))),
    };
    if let Some(result) = await_ready(engine, &promise, depth + 1, pause, root_turn) { return Ok(result); }
    let V::Promise(slot) = promise else { unreachable!() };
    let phase = if closing { AsyncPullPhase::GeneratorItemClose(slot) } else { AsyncPullPhase::GeneratorItemPull(slot) };
    Err(AsyncPull::Suspended { index, phase, at: entry.at, depth, stop: scheduler::Stop::Wait(promise, depth + 1) })
}

async fn async_producer_turn(
    engine: &Engine, id: usize, pull: Option<usize>, entry: generator::Instruction<'_>, stmt: &Stmt, cursor: &mut generator::Cursor,
    next: &mut usize, saved: Option<AsyncPullPhase>, input: Option<generator::DelegateInput>, depth: usize,
    resume_value: &Value, pause: &PauseHandle, root_turn: bool, structured: bool,
) -> R<Option<AsyncPull>> {
    use generator::Op;
    let index = *next;
    {
        let depth = depth + entry.nesting;
        let returning = matches!(input, Some(generator::DelegateInput::Return(_))) || matches!(saved, Some(AsyncPullPhase::AsyncDelegateReturn(_)));
        let input = match input {
        Some(generator::DelegateInput::Return(value)) if !matches!(cursor.delegate, Some(generator::Delegate::AsyncGenerator { .. } | generator::Delegate::Script(_))) => {
            // The scheduler has already awaited the argument. Sync delegates
            // propagate that value unchanged and cannot suspend on return.
            let delegate = cursor.delegate.ok_or_else(|| fault("checkpoint", "Missing return delegate", stmt.at, true))?;
            let result = generator::return_from_delegate(engine, delegate, value, stmt.at, depth + 1).await;
            if let Ok((value,false)) = result { return Ok(Some(AsyncPull::Yield(value,cursor.clone()))); }
            if result.is_err() { generator::close_delegate(engine, Some(delegate)); }
            cursor.delegate = None;
            return result.map(|(value,_)| Some(AsyncPull::Done(value)));
        }
        input => input,
        };
        // Legacy pulls keep their original parked cursor as the origin.
        // Structured pulls can take a backedge and must save the exact PC and
        // scope before publishing their operand/await continuation.
        let park = |cursor: &mut generator::Cursor| {
            if structured {
                cursor.next = index;
                generator::park_busy(engine, id, cursor);
            }
        };
        let saved_async_delegate = match &saved {
            Some(AsyncPullPhase::AsyncDelegate(slot) | AsyncPullPhase::AsyncDelegateReturn(slot)) => Some(*slot),
            _ => None,
        };
        let stepped = match &saved {
            Some(AsyncPullPhase::Delegated { promise, delegate, done }) => Some((*promise, *delegate, *done)),
            Some(AsyncPullPhase::CollectionDelegate { cursor: shared, promise }) => {
                let delegate = generator::Delegate::CollectionIterator { id: *shared };
                let link = collection::DelegateWait { pull, index, promise: *promise };
                if cursor.delegate != Some(delegate) || engine.state.lock().unwrap().collection_iterators
                    .get(*shared).and_then(|c| c.delegate_waits.get(&id)) != Some(&link) {
                    return Err(fault("checkpoint", "Invalid collection delegate wait", stmt.at, true));
                }
                Some((*promise, delegate, false))
            }
            _ => None,
        };
        let value = match saved {
            Some(AsyncPullPhase::Value(value)) => value,
            Some(AsyncPullPhase::Delegated { .. } | AsyncPullPhase::CollectionDelegate { .. } | AsyncPullPhase::AsyncDelegate(_) | AsyncPullPhase::AsyncDelegateReturn(_)) => V::Undefined,
            None if cursor.delegate.is_some() => V::Undefined,
            saved => {
                let saved = saved.map(|phase| match phase {
                    AsyncPullPhase::Statement(frames) => frames,
                    _ => unreachable!(),
                });
                // Run exactly one statement. A producer yield completes this
                // local drive like a return, but only the pull advances the cursor.
                match drive_statements(engine, std::slice::from_ref(stmt), Some((0, cursor.scope(), depth)),
                    saved, resume_value, pause, root_turn, true).await? {
                    Drive::Finished(Flow::Next(_)) => {
                        *next = index + 1;
                        return Ok(None);
                    }
                    Drive::Finished(Flow::Return(value)) => value,
                    Drive::Finished(_) => return Err(fault("checkpoint", "Invalid async generator completion", stmt.at, true)),
                    Drive::Suspended { frames, at, depth, stop } => {
                        park(cursor);
                        return Ok(Some(AsyncPull::Suspended { index, phase: AsyncPullPhase::Statement(frames), at, depth, stop }));
                    }
                }
            }
        };
        if let Op::Test(_, otherwise) = entry.op {
            *next = if value.truthy() { index + 1 } else { otherwise };
            return Ok(None);
        }
        if let Op::OpenItems(_, allow_generator) = entry.op {
            // Ordinary for-of never implicitly awaits the source or items.
            // Explicit await in the source is handled by the operand frames.
            cursor.open_items(engine, id, value, index, stmt.at, depth + 1, allow_generator).await?;
            *next = index + 1;
            return Ok(None);
        }
        let wait_depth = depth + 2;
        if stmt.kind.delegated_yield().is_some() {
            let delegate = match (stepped, cursor.delegate, &saved_async_delegate) {
                (None, None, None) => Some(generator::delegate_from(engine, value.clone(), stmt.at, depth + 1, true).await?),
                (_, delegate, _) => delegate,
            };
            if let Some(generator::Delegate::Script(h)) = delegate {
                let (value,done) = h.forward(engine,input,stmt.at,depth+1).await?;
                if !done { cursor.next=index; cursor.delegate=delegate; return Ok(Some(AsyncPull::Yield(value,cursor.clone()))); }
                if returning { cursor.delegate=None; return Ok(Some(AsyncPull::Done(value))); }
                generator::complete_delegate(engine,cursor,stmt,value,depth+1)?;
                *next=index+1;
                return Ok(None);
            }
            if let Some(generator::Delegate::AsyncGenerator { id: child }) = delegate {
                let promise = if let Some(slot) = saved_async_delegate {
                    V::Promise(slot)
                } else {
                    let prior = cursor.delegate;
                    cursor.next = index;
                    generator::park_busy(engine, id, cursor);
                    let promise = scheduler::queue_delegate_pull(engine, id, child, generator::async_delegate_request(input)?, depth + 1, true)?;
                    debug_assert!(prior.is_none() || prior == delegate);
                    cursor.delegate = delegate;
                    promise
                };
                let Some(result) = await_ready(engine, &promise, wait_depth, pause, root_turn) else {
                    let V::Promise(slot) = promise else { unreachable!() };
                    let phase = if returning { AsyncPullPhase::AsyncDelegateReturn(slot) } else { AsyncPullPhase::AsyncDelegate(slot) };
                    return Ok(Some(AsyncPull::Suspended { index, phase,
                        at: stmt.at, depth: depth + 1, stop: scheduler::Stop::Wait(promise, wait_depth) }));
                };
                let (value, done) = generator::delegate_result(engine, result?)?;
                if !done { return Ok(Some(AsyncPull::Yield(value, cursor.clone()))); }
                if returning {
                    cursor.delegate = None;
                    return Ok(Some(AsyncPull::Done(value)));
                }
                generator::complete_delegate(engine, cursor, stmt, value, depth + 1)?;
                *next = index + 1;
                return Ok(None);
            }
            let (value, delegate, done) = match stepped {
                Some((promise, delegate, done)) => (V::Promise(promise), delegate, done),
                None => {
                    let mut delegate = delegate.ok_or_else(|| fault("checkpoint", "Missing delegation operand", stmt.at, true))?;
                    match generator::step_delegate(engine, &mut delegate, input, stmt.at, depth + 1).await {
                        Ok((value, done)) => match scheduler::adopt_thenable(engine, value, wait_depth, true) {
                            Ok(value) => (value, delegate, done),
                            Err(error) => {
                                if !done { generator::close_delegate(engine, Some(delegate)); }
                                return Err(error);
                            }
                        },
                        Err(error) => {
                            generator::close_delegate(engine, cursor.delegate);
                            return Err(error);
                        }
                    }
                }
            };
            let Some(result) = await_ready(engine, &value, wait_depth, pause, root_turn) else {
                let V::Promise(promise) = value else { unreachable!("only promises can wait") };
                let phase = if let generator::Delegate::CollectionIterator { id: shared } = delegate {
                    debug_assert!(!done);
                    if stepped.is_none() {
                        engine.reserve(128)?;
                        engine.state.lock().unwrap().collection_iterators[shared].delegate_waits
                            .insert(id, collection::DelegateWait { pull, index, promise });
                    }
                    cursor.next = index;
                    cursor.delegate = Some(delegate);
                    generator::park_busy(engine, id, cursor);
                    AsyncPullPhase::CollectionDelegate { cursor: shared, promise }
                } else {
                    park(cursor);
                    AsyncPullPhase::Delegated { promise, delegate, done }
                };
                return Ok(Some(AsyncPull::Suspended {
                    index, phase,
                    at: stmt.at, depth: depth + 1, stop: scheduler::Stop::Wait(value, wait_depth),
                }));
            };
            if let (Some(_), generator::Delegate::CollectionIterator { id: shared }) = (stepped, delegate) {
                engine.state.lock().unwrap().collection_iterators[shared].delegate_waits.remove(&id);
            }
            let value = result.map_err(|mut error| {
                if !done { generator::close_delegate(engine, Some(delegate)); }
                error.at.get_or_insert(stmt.at);
                error
            })?;
            if !done {
                cursor.next = index;
                cursor.delegate = Some(delegate);
                return Ok(Some(AsyncPull::Yield(value, cursor.clone())));
            }
            generator::complete_delegate(engine, cursor, stmt, value, depth + 1)?;
            *next = index + 1;
            return Ok(None);
        }
        // A resumed operand already holds the adopted promise.
        let value = scheduler::adopt_thenable(engine, value, wait_depth, true)?;
        let Some(value_result) = await_ready(engine, &value, wait_depth, pause, root_turn) else {
            park(cursor);
            return Ok(Some(AsyncPull::Suspended {
                index, phase: AsyncPullPhase::Value(value.clone()), at: stmt.at, depth: depth + 1,
                stop: scheduler::Stop::Wait(value, wait_depth),
            }));
        };
        let value = value_result.map_err(|mut error| { error.at.get_or_insert(stmt.at); error })?;
        if stmt.kind.plain_yield().is_some() {
            cursor.next = index + 1;
            Ok(Some(AsyncPull::Yield(value, cursor.clone())))
        } else {
            Ok(Some(AsyncPull::Done(value)))
        }
    }
}

pub(super) struct PullHeap<'a> {
    pub(super) slots: &'a [generator::Slot],
    pub(super) arrays: usize,
    pub(super) iterators: &'a [collection::Cursor],
    pub(super) promises: usize,
    pub(super) allocated: usize,
    pub(super) steps: u64,
    pub(super) max_depth: usize,
}

impl AsyncPullPhase {
    pub(super) fn waiting_promise(&self) -> Option<usize> {
        match self {
            Self::Value(V::Promise(id)) | Self::Delegated { promise: id, .. } | Self::AsyncDelegate(id)
            | Self::CollectionDelegate { promise: id, .. }
            | Self::AsyncDelegateReturn(id) | Self::ItemAwait(id) | Self::GeneratorItemPull(id) | Self::GeneratorItemClose(id) => Some(*id),
            _ => None,
        }
    }
}

pub(super) fn valid_async_pull(cursor: &generator::Cursor, index: usize, phase: &AsyncPullPhase, depth: usize, heap: &PullHeap<'_>) -> bool {
    let Some(code) = generator::AsyncCode::new(&cursor.function.body) else { return false; };
    let Some(entry) = code.get(index) else { return false; };
    let depth = depth + entry.nesting;
    if let AsyncPullPhase::GeneratorItemPull(slot) | AsyncPullPhase::GeneratorItemClose(slot) = phase {
        let op_matches = match phase {
            AsyncPullPhase::GeneratorItemPull(_) => matches!(entry.op, generator::Op::NextItem { await_item: true, .. }),
            _ => matches!(entry.op, generator::Op::CloseItems(open) if cursor.has_items(open)),
        };
        return op_matches && cursor.async_items().is_some() && cursor.next == index && cursor.delegate.is_none()
            && *slot < heap.promises && depth + 2 < heap.max_depth;
    }
    if let AsyncPullPhase::ItemAwait(slot) = phase {
        return matches!(entry.op, generator::Op::NextItem { await_item: true, .. })
            && cursor.next == index && cursor.delegate.is_none() && cursor.valid_item_wait(index)
            && *slot < heap.promises && depth + 2 < heap.max_depth;
    }
    let Some(stmt) = entry.operand() else { return false; };
    let prior = (cursor.next == index).then_some(cursor.delegate).flatten();
    if index > cursor.next {
        match cursor.delegate {
            Some(generator::Delegate::SyncGenerator { id }) if !matches!(heap.slots.get(id), Some(generator::Slot::Done)) => return false,
            Some(generator::Delegate::AsyncGenerator { id }) if !matches!(heap.slots.get(id), Some(generator::Slot::AsyncDone)) => return false,
            Some(generator::Delegate::CollectionIterator { id }) if !heap.iterators.get(id).is_some_and(collection::Cursor::exhausted) => return false,
            _ => {}
        }
    }
    let valid_path = if code.structured() {
        cursor.next == index
    } else {
        cursor.function.body.get(cursor.next..index).is_some_and(|prior| {
            !prior.iter().any(|stmt| stmt.kind.plain_yield().is_some() || matches!(stmt.kind, S::Return(_) | S::Throw(_)))
        })
    };
    valid_path && match phase {
        AsyncPullPhase::Statement(frames) => depth + 1 < heap.max_depth && prior.is_none()
            && valid_producer_frames(frames, cursor.scope(), depth)
            && match frames.last() {
                Some(Frame::Expression { .. }) => resumable_expr(&stmt, true).is_some_and(needs_continuation),
                Some(Frame::Binding { index, .. }) => stmt.kind.declaration(*index).is_some(),
                Some(Frame::Enter { .. }) => true,
                _ => false,
            },
        AsyncPullPhase::Value(V::Promise(id)) => *id < heap.promises && depth + 2 < heap.max_depth
            && matches!(entry.op, generator::Op::Statement(_))
            && matches!(stmt.kind, S::Yield(Some(_)) | S::YieldBind(_, _, Some(_)) | S::Return(Some(_))),
        AsyncPullPhase::Delegated { promise, delegate, done } => {
            use generator::Delegate;
            stmt.kind.delegated_yield().is_some() && *promise < heap.promises && depth + 2 < heap.max_depth
                && if *done {
                    matches!(*delegate, Delegate::SyncGenerator { id } if matches!(heap.slots.get(id), Some(generator::Slot::Done)))
                        && prior.is_none_or(|prior| prior == *delegate)
                } else {
                    !matches!(delegate, Delegate::CollectionIterator { .. } | Delegate::AsyncGenerator { .. })
                        && delegate.valid(heap.slots, heap.arrays, heap.iterators, heap.allocated, heap.steps)
                        && prior.map_or(!matches!(delegate, Delegate::Array { next_index, .. } if *next_index != 1),
                            |prior| delegate.follows(prior))
                }
        }
        AsyncPullPhase::CollectionDelegate { cursor: shared, promise } => stmt.kind.delegated_yield().is_some()
            && matches!(prior, Some(generator::Delegate::CollectionIterator { id }) if id == *shared)
            && heap.iterators.get(*shared).is_some_and(collection::Cursor::has_advanced)
            && *promise < heap.promises && depth + 2 < heap.max_depth,
        AsyncPullPhase::AsyncDelegate(promise) | AsyncPullPhase::AsyncDelegateReturn(promise) => stmt.kind.delegated_yield().is_some()
            && matches!(prior, Some(generator::Delegate::AsyncGenerator { .. }))
            && *promise < heap.promises && depth + 2 < heap.max_depth,
        _ => false,
    }
}

pub(super) fn valid_producer_frames(frames: &[Frame], env: usize, depth: usize) -> bool {
    matches!(frames, [Frame::List { id: 0, next: 1, env: list_env, depth: list_depth },
        Frame::Enter { id: 0, env: stmt_env, depth: stmt_depth }
        | Frame::Expression { id: 0, env: stmt_env, depth: stmt_depth, .. }
        | Frame::Binding { id: 0, env: stmt_env, depth: stmt_depth, .. }]
        if *list_env == env && *list_depth == depth && *stmt_env == env && *stmt_depth == depth + 1)
}

// Walk saved call stacks without restoring them or attaching host work. A busy
// producer must have exactly one owner, including loops inside nested calls.
pub(super) struct PullOwners<'a> {
    pub(super) symbols: &'a BTreeMap<usize,usize>,
    pub(super) methods: &'a lower::MethodDefs,
    pub(super) iterator_methods: &'a BTreeMap<usize,literal_spread::ScriptSlot>,
    pub(super) async_iterator_methods: &'a BTreeMap<usize,literal_spread::ScriptSlot>,
    pub(super) heap: PullHeap<'a>,
    pub(super) envs: usize,
    pub(super) function_ids: usize,
    pub(super) arrays: &'a [Vec<V>],
    pub(super) objects: &'a [BTreeMap<String, V>],
    pub(super) getter_keys: &'a getters::Descriptors,
    pub(super) prototypes: &'a prototype::Links,
    pub(super) scopes: &'a [Env],
    pub(super) regex: Option<&'a regex::Heap>,
    pub(super) valid_value: &'a dyn Fn(&V) -> bool,
    pub(super) claimed: BTreeSet<usize>,
    pub(super) async_pulls: BTreeMap<usize, (usize, usize, usize, bool)>, // promise -> (owner, child, depth, return)
    pub(super) collection_waits: std::collections::BTreeSet<(usize, usize)>, // (cursor, generator)
}

impl PullOwners<'_> {
    fn script_phase(&mut self, mode: script_iterator::Mode, p: &script_iterator::Phase, pending: Option<&ScriptPending>, closing: bool, depth: usize) -> bool {
        use script_iterator::Phase::*;
        if matches!(p,ReturnMethod(_) | Return(..) | CloseDone(_) | CloseValue(_) | RejectReturnMethod(_) | RejectReturn(..)) != closing { return false; }
        let record = |v: &V| matches!(v,V::Object(id) | V::GetterRecord(id) if *id < self.objects.len());
        let method = |slot: &literal_spread::ScriptSlot| slot.valid(&self.methods.callbacks,self.envs,self.function_ids)
            && self.methods.callbacks.get(&slot.at).is_some_and(|f| (!f.asynchronous || mode == script_iterator::Mode::Async) && !getters::script(f) && !getters::setter(f));
        let (receiver, call, key) = match p {
            Open(r @ V::Object(id),s) if prototype::chain(self.prototypes,*id).find_map(|i| (if mode == script_iterator::Mode::Async {self.async_iterator_methods} else {self.iterator_methods}).get(&i)).is_some_and(|f| (f.at,f.env,f.id)==(s.at,s.env,s.id)) && (mode != script_iterator::Mode::Adapt || !prototype::chain(self.prototypes,*id).any(|i| self.async_iterator_methods.contains_key(&i))) && method(s) => (r,Some(s),None),
            Next(r,s) | Return(r,s) if record(r) && method(s) => (r,Some(s),None),
            RejectReturn(r,s) if mode == script_iterator::Mode::Adapt && record(r) && method(s) => (r,Some(s),None),
            RejectReturnMethod(r) if mode == script_iterator::Mode::Adapt && record(r) => (r,None,Some("return")),
            NextMethod(r) if record(r) => (r,None,Some("next")), ReturnMethod(r) if record(r) => (r,None,Some("return")),
            CloseDone(r) | EndValue(r) | CloseValue(r) if mode == script_iterator::Mode::Adapt && record(r) => (r,None,Some(if matches!(p,CloseDone(_)) {"done"} else {"value"})),
            Done(r,s,v) | Value(r,s,v) if record(r) && method(s) && record(v) => (v,None,Some(if matches!(p,Done(..)) { "done" } else { "value" })),
            Body(r,s,v) => return record(r) && method(s) && (self.valid_value)(v) && pending.is_none(),
            _ => return false,
        };
        let frames = match pending { Some(ScriptPending::Running(f)) => f, Some(ScriptPending::Ready(v)) => return (self.valid_value)(v), Some(ScriptPending::Waiting(slot)) => return mode.awaits(p) && *slot < self.heap.promises, None => return false };
        let (f,captured,getter) = if let Some(s)=call { (self.methods.callbacks[&s.at].clone(),s.env,false) } else {
            let (V::GetterRecord(id) | V::Object(id))=receiver else { return false; };
            let k=key.unwrap();
            let Some(holder)=prototype::owner(self.prototypes,self.objects,*id,k) else { return false; };
            let Some((f,e,_))=self.objects[holder].get(k).and_then(|v| getters::callback(v,false)) else { return false; };
            if !self.getter_keys.get(&holder).is_some_and(|keys| keys.contains(k)) { return false; }
            (f.clone(),e,true)
        };
        if f.asynchronous { return false; } // async calls own scheduler activations
        let env = match frames.first() { Some(Frame::List { id:0,env,depth:d,.. }) if *d==depth+3 => *env,
            Some(Frame::Parameters { env,depth:d,.. }) if *d==depth+2 => *env, _ => return false };
        let Some(scope)=self.scopes.get(env) else { return false; };
        if classes::method(&f) {
            if !scope.parent.and_then(|e| self.scopes.get(e)).is_some_and(|e| e.parent==Some(captured) && matches!(e.vars.get("#receiver"),Some((v,true)) if equal(v,receiver))) { return false; }
        } else if scope.parent != Some(captured) || (getter && !matches!(scope.vars.get("this"),Some((v,_)) if equal(v,receiver))) { return false; }
        self.frames(&f.body,frames)
    }
    pub(super) fn claim_delegate(&mut self, owner: usize, pull: Option<usize>, cursor: &generator::Cursor, index: usize,
        phase: &AsyncPullPhase, depth: usize) -> bool {
        if let AsyncPullPhase::CollectionDelegate { cursor: shared, promise } = *phase {
            let expected = collection::DelegateWait { pull, index, promise };
            return self.heap.iterators.get(shared).and_then(|c| c.delegate_waits.get(&owner)) == Some(&expected)
                && self.collection_waits.insert((shared, owner));
        }
        let child_delegate = || match cursor.delegate {
            Some(generator::Delegate::AsyncGenerator { id }) => Some(id),
            _ => None,
        };
        let (slot, returning, child) = match phase {
            AsyncPullPhase::AsyncDelegate(slot) => (*slot, false, child_delegate()),
            AsyncPullPhase::AsyncDelegateReturn(slot) => (*slot, true, child_delegate()),
            AsyncPullPhase::GeneratorItemPull(slot) => (*slot, false, cursor.async_items()),
            AsyncPullPhase::GeneratorItemClose(slot) => (*slot, true, cursor.async_items()),
            _ => return true,
        };
        let Some(id) = child else { return false; };
        let Some(entry) = cursor.instruction(index) else { return false; };
        self.async_pulls.insert(slot, (owner, id, depth + entry.nesting + 1, returning)).is_none()
    }

    pub(super) fn frames(&mut self, body: &[Stmt], frames: &[Frame]) -> bool {
        // Most stacks have no producer frame. Build node IDs only when needed.
        if frames.iter().any(|frame| matches!(frame, Frame::AsyncGeneratorPull { .. })) {
            let program = Program::new(body);
            for (position, frame) in frames.iter().enumerate() {
                let Frame::AsyncGeneratorPull { generator, index, phase: Some(phase), closing } = frame else {
                    if matches!(frame, Frame::AsyncGeneratorPull { .. }) { return false; }
                    continue;
                };
                let Some(Frame::GeneratorLoop { id, generator: owner, depth, env, item: None }) =
                    position.checked_sub(1).and_then(|prev| frames.get(prev)) else { return false; };
                let Some(generator::Slot::AsyncBusy(cursor)) = self.heap.slots.get(*generator) else { return false; };
                if position + 1 != frames.len() || generator != owner || *env >= self.envs
                    || *depth >= self.heap.max_depth
                    || !program.nodes.get(*id).is_some_and(|(stmt, _)| matches!(stmt.kind, S::ForAwaitOf(..)))
                    || !valid_async_pull(cursor, *index, phase, depth + 1, &self.heap)
                    || cursor.loop_close_origin != closing.as_ref().map(|close| close.origin)
                    || (matches!(phase, AsyncPullPhase::AsyncDelegateReturn(_)) && !closing.as_ref().is_some_and(|close| close.origin == *index))
                    || !closing.as_ref().is_none_or(|close| close.valid(cursor, *index, &program, &frames[..position - 1],
                        self.arrays.len(), self.objects.len(), self.valid_value))
                    || !self.claimed.insert(*generator)
                     || !self.claim_delegate(*generator, None, cursor, *index, phase, depth + 1)
                {
                    return false;
                }
            }
        }
        frames.iter().enumerate().all(|(pos,frame)| match frame {
            Frame::ScriptLoop { id, env, depth, mode, phase, pending, close } => {
                let program = Program::new(body);
                program.nodes.get(*id).is_some_and(|(stmt,_)| script_iterator::eligible(stmt) && (matches!(stmt.kind,S::ForAwaitOf(..)) == (*mode != script_iterator::Mode::Sync))) && *env < self.envs && *depth < self.heap.max_depth
                    && (matches!(phase,script_iterator::Phase::Body(..)) == (pos+1 < frames.len()))
                    && (!matches!(phase,script_iterator::Phase::RejectReturnMethod(_) | script_iterator::Phase::RejectReturn(..)) || matches!(close,Some(Err(_))))
                    && close.as_ref().is_none_or(|prior| valid_close_prior(prior,&program,&frames[..pos],self.arrays.len(),self.objects.len(),self.valid_value))
                    && self.script_phase(*mode,phase,pending.as_ref(),close.is_some(),*depth)
            }
            Frame::AsyncGeneratorPull { generator, index, phase: Some(AsyncPullPhase::Statement(frames)), .. } => {
                let generator::Slot::AsyncBusy(cursor) = &self.heap.slots[*generator] else { unreachable!() };
                self.producer(cursor, *index, frames)
            }
            Frame::Expression { stack, .. } | Frame::Binding { stack: Some(stack), .. }
            | Frame::LoopHeader { stack: Some(stack), .. } | Frame::ForOfBinding { stack, .. }
            | Frame::CatchBinding { stack, .. }
            | Frame::Parameters { pending: Some(ParameterBinding { stack, .. }), .. }
            | Frame::Switch { phase: SwitchPhase::Discriminant(Some(stack)) | SwitchPhase::Case { stack: Some(stack), .. }, .. } => {
                stack.iter().enumerate().all(|(index, operand)| {
                    operand.activation.as_ref().is_none_or(|a| {
                        if matches!(operand.values.as_slice(),[V::Function(marker,env,_) ] if marker.body.first().is_some_and(|s|self.scopes.get(*env).is_some_and(|scope|scope.vars.contains_key(&format!("#decl:{}",s.at))))) && !operand.valid_class_construct(self.scopes){return false;}
                        let write = getters::setter(&a.function);
                        ((!getters::script(&a.function) && !write) || (operand.valid_accessor(self.symbols,self.prototypes,self.objects, self.getter_keys, self.scopes,write)
                            && (!write || (self.valid_value)(&operand.values[2])))) && self.frames(&a.function.body, &a.frames)
                    })
                        && operand.array.as_ref().and_then(|a| a.callback.as_deref()).is_none_or(|call| self.call(call))
                        && (!operand.has_closure_callback() || (index + 1 == stack.len() && operand.exclusive_closure_callback()))
                        && operand.json_reviver.as_ref().is_none_or(|a| self.reviver(a))
                        && operand.json_replacer.as_ref().is_none_or(|a| self.replacer(a))
                        && operand.regex_replacement.as_ref().is_none_or(|a| self.regex_replacement(a))
                        && operand.promise_try.as_deref().is_none_or(|call| self.call(call))
                        && operand.promise_executor.as_ref().is_none_or(|a| self.call(&a.callback))
                })
            }
            _ => true,
        })
    }

    pub(super) fn producer(&mut self, cursor: &generator::Cursor, index: usize, frames: &[Frame]) -> bool {
        cursor.instruction(index).is_some_and(|entry| entry.operand().is_some_and(|stmt| {
            self.frames(std::slice::from_ref(stmt.as_ref()), frames)
        }))
    }

    pub(super) fn call(&mut self, call: &CallState) -> bool {
        match call {
            CallState::Function(a) => self.frames(&a.function.body, &a.frames),
            CallState::Array(a) => a.callback.as_deref().is_none_or(|call| self.call(call)),
            CallState::JsonReviver(a) => self.reviver(a),
            CallState::JsonReplacer(a) => self.replacer(a),
            CallState::RegexReplacement(a) => self.regex_replacement(a),
            CallState::PromiseTry(call) => self.call(call),
            CallState::PromiseExecutor(a) => self.call(&a.callback),
        }
    }

    pub(super) fn thenable_call(&mut self, call: &CallState) -> bool {
        matches!(call, CallState::Function(a) if !a.function.asynchronous && !a.function.generator
            && !a.frames.is_empty() && self.frames(&a.function.body, &a.frames))
    }

    pub(super) fn thenable_getter(&mut self, call: &CallState, receiver: &V, getter: &V, scopes: &[Env]) -> bool {
        let CallState::Function(a) = call else { return false; };
        let V::Function(function, captured, _) = getter else { return false; };
        let Some(Frame::List { id: 0, env, .. }) = a.frames.first() else { return false; };
        // Compare with the captured getter, not the current descriptor: the
        // getter may already have changed it before suspending.
        getters::script(function)
            && bounded_json(function, MAX_CHECKPOINT_BYTES).ok().zip(bounded_json(&a.function, MAX_CHECKPOINT_BYTES).ok()).is_some_and(|(x, y)| x == y)
            && scopes.get(*env).filter(|scope| scope.parent == Some(*captured)).and_then(|scope| scope.vars.get("this"))
            .is_some_and(|(actual, _)| matches!((actual, receiver),
                (V::Object(a), V::Object(b)) | (V::GetterRecord(a), V::GetterRecord(b)) if a == b))
            && self.thenable_call(call)
    }

    fn reviver(&mut self, state: &ReviverActivation) -> bool {
        let V::Function(function, env, id) = &state.iteration.callback else { return false; };
        !function.asynchronous && !function.generator && *env < self.envs && *id < self.function_ids
            && state.iteration.valid(self.arrays, self.objects, self.heap.max_depth, self.heap.allocated, state.frames.is_some())
            && state.frames.as_ref().is_none_or(|frames| !frames.is_empty() && self.frames(&function.body, frames))
    }

    fn replacer(&mut self, state: &ReplacerActivation) -> bool {
        let V::Function(function, env, id) = &state.iteration.callback else { return false; };
        !function.asynchronous && !function.generator && *env < self.envs && *id < self.function_ids
            && state.iteration.valid(self.arrays, self.objects, self.heap.max_depth, self.heap.allocated, state.frames.is_some(), self.valid_value)
            && state.frames.as_ref().is_none_or(|frames| !frames.is_empty() && self.frames(&function.body, frames))
    }

    fn regex_replacement(&mut self, state: &RegexReplacementActivation) -> bool {
        let V::Function(function, env, id) = &state.iteration.callback else { return false; };
        !function.asynchronous && !function.generator && *env < self.envs && *id < self.function_ids
            && state.iteration.valid(self.regex, self.heap.allocated, self.heap.steps, state.frames.is_some())
            && state.frames.as_ref().is_none_or(|frames| !frames.is_empty() && self.frames(&function.body, frames))
    }
}

pub(super) fn drive<'a>(
    engine: &'a Engine,
    body: &'a [Stmt],
    entry: Option<(usize, usize, usize)>,
    saved: Option<Vec<Frame>>,
    resume_value: &'a Value,
    pause: &'a PauseHandle,
    root_turn: bool,
) -> BoxFuture<'a, R<Drive>> {
    drive_statements(engine, body, entry, saved, resume_value, pause, root_turn, false)
}

fn drive_statements<'a>(
    engine: &'a Engine,
    body: &'a [Stmt],
    entry: Option<(usize, usize, usize)>,
    saved: Option<Vec<Frame>>,
    resume_value: &'a Value,
    pause: &'a PauseHandle,
    root_turn: bool,
    producer: bool,
) -> BoxFuture<'a, R<Drive>> {
    async move {
    let program = Program::new(body);
    let mut frames = if let Some(frames) = saved {
        let state = engine.state.lock().unwrap();
        let valid_env = |id: usize| id < state.envs.len();
        let valid_depth = |depth: usize| depth <= engine.limits.max_depth;
        let valid_producer = !producer || entry.is_some_and(|(_, env, depth)| valid_producer_frames(&frames, env, depth));
        if !valid_producer || frames.len() > engine.limits.max_depth.saturating_add(2)
            || !frames.iter().enumerate().all(|(position, frame)| match *frame {
                Frame::List { id, next, env, depth } => valid_env(env) && valid_depth(depth)
                    && program.lists.get(id).is_some_and(|list| next <= list.len()),
                Frame::Label { id } => position + 1 < frames.len()
                    && program.nodes.get(id).is_some_and(|(stmt, _)| matches!(stmt.kind, S::Label(_))),
                Frame::Catch { id, env, depth } => valid_env(env) && valid_depth(depth)
                    && program.nodes.get(id).is_some_and(|(stmt, _)| matches!(stmt.kind, S::Try(..) | S::TryPattern(_, _, _, None))),
                Frame::Finally { id, env, depth, ref phase } => valid_env(env) && valid_depth(depth)
                    && program.nodes.get(id).is_some_and(|(stmt, _)| stmt.kind.finally_body().is_some() && {
                        match phase {
                            FinallyPhase::Try => true,
                            FinallyPhase::Catch => stmt.kind.catch_handler().is_some(),
                            FinallyPhase::Cleanup(prior) => match prior {
                                Ok(Flow::BreakTo(at) | Flow::ContinueTo(at)) => frames[..position].iter().any(|frame| {
                                    let id = match (prior, frame) {
                                        (Ok(Flow::BreakTo(_)), Frame::Label { id })
                                        | (Ok(Flow::ContinueTo(_)), Frame::Loop { id, .. } | Frame::ScriptLoop { id, .. } | Frame::GeneratorLoop { id, .. } | Frame::CollectionLoop { id, .. } | Frame::CollectionIteratorLoop { id, .. }) => *id,
                                        _ => return false,
                                    };
                                    program.nodes.get(id).is_some_and(|(stmt, _)| stmt.at == *at)
                                }),
                                _ => !matches!(prior, Err(error) if error.fatal
                                    || !error.valid_payload(state.arrays.len(), state.objects.len())),
                            },
                        }
                    }),
                Frame::CatchBinding { id, env, depth, ref pattern, ref stack } => valid_env(env) && valid_depth(depth)
                    && position + 1 == frames.len()
                    && program.nodes.get(id).is_some_and(|(stmt, _)| {
                        let S::TryPattern(_, root, _, cleanup) = &stmt.kind else { return false; };
                        let Some(outer) = state.envs[env].parent else { return false; };
                        if cleanup.is_some() && !position.checked_sub(1).and_then(|prev| frames.get(prev)).is_some_and(|frame| {
                            matches!(*frame, Frame::Finally { id: try_id, env: try_env, depth: try_depth, phase: FinallyPhase::Catch }
                                if try_id == id && try_env == outer && try_depth == depth)
                        }) {
                            return false;
                        }
                        binding::Walk::restore(root, depth + 1, pattern, &state, engine.limits.max_depth)
                             .is_some_and(|(_, expr, eval_depth)| restore_operands(expr, stack, eval_depth, &state, engine.limits.max_depth).is_some())
                    }),
                Frame::BindResume { id, env } => valid_env(env)
                    && program.nodes.get(id).is_some_and(|(stmt, _)| resume_binding(stmt)),
                Frame::Enter { id, env, depth } => valid_env(env) && valid_depth(depth)
                    && id < program.nodes.len(),
                 Frame::Binding { id, env, depth, index, ref stack, ref pattern } => valid_env(env) && valid_depth(depth)
                    && program.nodes.get(id).is_some_and(|(stmt, _)| {
                        let Some((target, _, init)) = stmt.kind.declaration(index) else { return false; };
                        let root = match (pattern, target) {
                             (None, _) => init.map(|expr| (expr, depth + 1)),
                            (Some(path), BindingTarget::Pattern(root)) => {
                                binding::Walk::restore(root, depth + 1, path, &state, engine.limits.max_depth)
                                     .map(|(_, expr, eval_depth)| (expr, eval_depth))
                            }
                            _ => None,
                        };
                        stack.as_ref().is_some_and(|stack| root
                             .is_some_and(|(root, eval_depth)| restore_operands(root, stack, eval_depth, &state, engine.limits.max_depth).is_some()))
                    }),
                 Frame::Expression { id, env, depth, ref stack } => valid_env(env) && valid_depth(depth)
                     && program.nodes.get(id).and_then(|(stmt, _)| resumable_expr(stmt, producer)).is_some_and(|root| {
                         restore_operands(root, stack, depth + 1, &state, engine.limits.max_depth).is_some()
                    }),
                Frame::ScriptLoop { id, env, depth, ref phase, ref pending, .. } => valid_env(env) && valid_depth(depth)
                    && program.nodes.get(id).is_some_and(|(stmt,_)| script_iterator::eligible(stmt))
                    && (if matches!(phase,script_iterator::Phase::Body(..)) { pending.is_none() && position+1 < frames.len() } else { pending.is_some() && position+1 == frames.len() }),
                Frame::Loop { id, initial, env, depth, items, index } => valid_env(initial)
                    && valid_env(env) && valid_depth(depth)
                    && program.nodes.get(id).is_some_and(|(stmt, _)| match stmt.kind {
                        S::ForOf(..) | S::ForOfPattern(..) | S::ForOfAssign(..) | S::ForAwaitOf(..) => items.and_then(|id| state.arrays.get(id)).is_some_and(|a| index <= a.len()),
                        S::ForIn(..) => items.and_then(|id| state.arrays.get(id)).is_some_and(|a| {
                            index <= a.len() && a.iter().all(|key| matches!(key, V::Str(key) if !blocked(key)))
                        }),
                        S::While(..) | S::For(..) => items.is_none() && index < usize::MAX,
                        S::DoWhile(..) => items.is_none() && index == 1 && initial == env,
                        _ => false,
                    }),
                 Frame::GeneratorLoop { id, env, depth, generator, ref item } => valid_env(env)
                    && valid_depth(depth) && generator < state.generators.len()
                    && item.as_ref().is_none_or(|item| valid_saved_value(item, &state, engine.limits.max_depth))
                    && program.nodes.get(id).is_some_and(|(stmt, _)| {
                        matches!(stmt.kind, S::ForAwaitOf(..)) || (!state.generators[generator].is_async()
                            && matches!(stmt.kind, S::ForOf(..) | S::ForOfPattern(..) | S::ForOfAssign(..)))
                    }),
                  Frame::AsyncGeneratorPull { generator, index, ref phase, ref closing } => {
                     let Some(generator::Slot::AsyncBusy(cursor)) = state.generators.get(generator) else { return false; };
                      position + 1 == frames.len()
                          && !state.generator_pull_tails.contains_key(&generator)
                          && cursor.loop_close_origin == closing.as_ref().map(|close| close.origin)
                        && matches!(position.checked_sub(1).and_then(|prev| frames.get(prev)),
                            Some(Frame::GeneratorLoop { generator: owner, item: None, depth, .. }) if *owner == generator
                                && phase.as_ref().is_some_and(|phase| valid_async_pull(cursor, index, phase, depth + 1, &PullHeap {
                                     slots: &state.generators, arrays: state.arrays.len(), promises: state.promises.len(),
                                     iterators: &state.collection_iterators,
                                     allocated: state.allocated, steps: state.steps, max_depth: engine.limits.value_depth(),
                                 })) && closing.as_ref().is_none_or(|close| close.valid(cursor, index, &program, &frames[..position - 1],
                                    state.arrays.len(), state.objects.len(), &|value| valid_saved_value(value, &state, engine.limits.max_depth))))
                }
                Frame::LoopHeader { id, initial, env, depth, index, phase, ref stack } => valid_env(initial)
                    && valid_env(env) && valid_depth(depth) && index < usize::MAX
                    && program.nodes.get(id).is_some_and(|(stmt, _)| {
                        let valid_phase = match (phase, &stmt.kind) {
                            (Header::Init | Header::Update | Header::Test, S::For(..))
                             | (Header::Test, S::While(..)) => true,
                             (Header::Test, S::DoWhile(..)) => index == 1 && initial == env,
                            (Header::Source, _) => stmt.kind.item_loop().is_some(),
                            _ => false,
                        };
                        valid_phase && stack.as_ref().is_none_or(|stack| {
                             phase.expr(stmt).is_some_and(|root| restore_operands(root, stack, depth + 1, &state, engine.limits.max_depth).is_some())
                        })
                    }),
                Frame::ForOfItem { id, depth, adopted } => valid_depth(depth) && position + 1 == frames.len()
                    && !matches!(position.checked_sub(1).and_then(|prev| frames.get(prev)),Some(Frame::ScriptLoop { .. }))
                    && program.nodes.get(id).is_some_and(|(stmt, _)| matches!(stmt.kind, S::ForAwaitOf(..)))
                    && position.checked_sub(1).and_then(|prev| for_of_item(&frames[prev], id, depth, &state))
                        .is_some_and(|(_, item)| match adopted {
                            Some(slot) => matches!(item, V::Object(_)) && slot < state.promises.len(),
                            None => matches!(item, V::Promise(slot) if *slot < state.promises.len()),
                        }),
                Frame::ForOfBinding { id, env, depth, ref pattern, ref stack, ref resolved } => valid_env(env) && valid_depth(depth)
                    && position + 1 == frames.len()
                    && position.checked_sub(1).and_then(|prev| {
                        let (stmt, _) = program.nodes.get(id)?;
                        restore_for_of_binding(stmt, id, env, depth, pattern, resolved.as_ref(), frames.get(prev)?, &state, engine.limits.max_depth)
                     }).is_some_and(|(_, _, root, eval_depth)| {
                         restore_operands(root, stack, eval_depth, &state, engine.limits.max_depth).is_some()
                     }),
                Frame::CollectionLoop { id, env, depth, collection, index, ref item } => valid_env(env)
                    && valid_depth(depth) && state.collections.valid_position(collection, index)
                    && item.as_ref().is_none_or(|v| index != 0 && valid_saved_value(v, &state, engine.limits.max_depth))
                    && program.nodes.get(id).is_some_and(|(stmt, _)| {
                        matches!(stmt.kind, S::ForOf(..) | S::ForOfPattern(..) | S::ForOfAssign(..) | S::ForAwaitOf(..))
                    }),
                Frame::CollectionIteratorLoop { id, env, depth, iterator, ref item } => valid_env(env)
                    && valid_depth(depth) && iterator < state.collection_iterators.len()
                    && item.as_ref().is_none_or(|v| valid_saved_value(v, &state, engine.limits.max_depth))
                    && program.nodes.get(id).is_some_and(|(stmt, _)| {
                        matches!(stmt.kind, S::ForOf(..) | S::ForOfPattern(..) | S::ForOfAssign(..) | S::ForAwaitOf(..))
                    }),
                Frame::Switch { id, env, depth, ref phase } => valid_env(env) && valid_depth(depth)
                    && program.nodes.get(id).is_some_and(|(stmt, [lists, _, _])| {
                        let S::Switch(root, cases) = &stmt.kind else { return false; };
                        match phase {
                            SwitchPhase::Discriminant(Some(stack)) => position + 1 == frames.len()
                                && restore_operands(root, stack, depth + 1, &state, engine.limits.max_depth).is_some(),
                            SwitchPhase::Case { index, discriminant, stack: Some(stack) } => {
                                position + 1 == frames.len() && state.envs[env].parent.is_some()
                                    && valid_saved_value(discriminant, &state, engine.limits.max_depth)
                                    && cases.get(*index).and_then(|case| case.test.as_ref()).is_some_and(|test| {
                                        restore_operands(test, stack, depth + 2, &state, engine.limits.max_depth).is_some()
                                    })
                            }
                            SwitchPhase::Body { next } => {
                                let Some(&list) = next.checked_sub(1).and_then(|i| program.switch_lists[*lists].get(i)) else { return false; };
                                state.envs[env].parent.is_some()
                                    && matches!(frames.get(position + 1), Some(Frame::List { id, env: child, depth: list_depth, .. })
                                        if *id == list && *child == env && *list_depth == depth + 1)
                            }
                            _ => false,
                        }
                    }),
                Frame::Parameters { .. } => false, // Valid only as the sole pre-body function frame.
            })
        {
            return Err(fault("checkpoint", "Invalid SillyScript statement continuation", 0, true));
        }
        frames
    } else {
        let (next, env, depth) = entry.expect("new continuation has an entry frame");
        engine.step(0, depth)?;
        vec![Frame::List { id: 0, next, env, depth }]
    };
    let mut flow = empty();
    let mut statement: Option<(usize, usize, usize)> = None;
    loop {
        if let Some((id, env, depth)) = statement.take() {
            let (stmt, branches) = program.nodes[id];
            if root_turn {
                let requested = pause.is_requested() && checkpoint::ready_to_pause(engine);
                if !requested {
                    scheduler::pump(engine, pause).await?;
                }
                if requested || scheduler::has_owner(engine) {
                    frames.push(Frame::Enter { id, env, depth });
                    return Ok(Drive::Suspended { frames, at: stmt.at, depth, stop: scheduler::Stop::Parked });
                }
            }
            if stmt.kind.declarations().any(|(target, _, _)| {
                matches!(target, BindingTarget::Pattern(pattern) if pattern.has_binding_expression())
            }) || stmt.kind.declaration(1).is_some()
                && stmt.kind.declarations().any(|(_, _, expr)| expr.is_some_and(needs_continuation))
            {
                flow = match engine.checkpoint(stmt.at, depth).await {
                    Ok(()) => {
                        frames.push(Frame::Binding { id, env, depth, index: 0, stack: None, pattern: None });
                        empty()
                    }
                    Err(error) => Err(error),
                };
                continue;
            }
            if let Some(root) = resumable_expr(stmt, producer).filter(|root| needs_continuation(root)) {
                let evaluated = match engine.checkpoint(stmt.at, depth).await {
                    Ok(()) => expression(engine, root, env, depth + 1, None, pause, root_turn).await,
                    Err(error) => Err(error),
                };
                flow = match evaluated {
                    Ok(Expression::Suspend { at, stack, stop }) => {
                        frames.push(Frame::Expression { id, env, depth, stack });
                        return Ok(Drive::Suspended { frames, at, depth, stop });
                    }
                    Ok(Expression::Value(value)) => expression_flow(engine, stmt, branches, env, depth, value, &mut statement),
                    Err(error) => Err(error),
                };
                continue;
            }
            flow = match &stmt.kind {
                 S::Yield(_) | S::YieldBind(..) | S::YieldStar(_) | S::YieldStarBind(..) if producer => {
                    async {
                        engine.checkpoint(stmt.at, depth).await?;
                        let value = match resumable_expr(stmt, true) {
                            Some(expr) => engine.eval(expr, env, depth + 1).await?,
                            None => V::Undefined,
                        };
                        Ok(Flow::Return(value))
                    }.await
                }
                _ => dispatch(engine, stmt, id, branches, env, depth, &mut frames, &mut statement).await,
            };
            continue;
        }
        let Some(frame) = frames.pop() else { return flow.map(Drive::Finished); };
        let result = match frame {
            Frame::Enter { id, env, depth } => {
                statement = Some((id, env, depth));
                empty()
            }
            Frame::Binding { id, env, depth, index, stack, pattern } => {
                let stmt = program.nodes[id].0;
                let Some((target, constant, expr)) = stmt.kind.declaration(index) else { continue; };
                let (walk, expr, eval_depth) = match (pattern, target) {
                    (Some(path), BindingTarget::Pattern(root)) => {
                        let (walk, expr, eval_depth) = binding::Walk::restore(
                            root, depth + 1, &path, &engine.state.lock().unwrap(), engine.limits.max_depth,
                        ).expect("validated pattern continuation");
                        (Some(walk), Some(expr), eval_depth)
                    }
                    (None, _) => (None, expr, depth + 1),
                    _ => unreachable!(),
                };
                let initial = match expr {
                    Some(expr) => expression(engine, expr, env, eval_depth, stack.map(|stack| (stack, resume_value)), pause, root_turn).await,
                    None => Ok(Expression::Value(V::Undefined)),
                };
                let bound = match initial {
                    Ok(Expression::Suspend { at, stack, stop }) => {
                        frames.push(Frame::Binding { id, env, depth, index, stack: Some(stack), pattern: walk.map(binding::Walk::save) });
                        return Ok(Drive::Suspended { frames, at, depth, stop });
                    }
                    Ok(Expression::Value(value)) => match target {
                        BindingTarget::Name(name) => engine.bind(env, name, value, constant),
                        BindingTarget::Pattern(root) => {
                            let walk = walk.unwrap_or_else(|| binding::Walk::new(root, depth + 1));
                             match apply_pattern(engine, walk, env, PatternMode::Declare(constant), stmt.at, Expression::Value(value), pause, root_turn).await {
                                Ok(Some(PatternSuspension { at, stack, stop, pattern })) => {
                                    frames.push(Frame::Binding { id, env, depth, index, stack: Some(stack), pattern: Some(pattern) });
                                    return Ok(Drive::Suspended { frames, at, depth, stop });
                                }
                                Ok(None) => Ok(()),
                                Err(error) => Err(error),
                            }
                        }
                    },
                    Err(error) => Err(error),
                };
                bound.map(|()| {
                    if stmt.kind.declaration(index + 1).is_some() {
                        frames.push(Frame::Binding { id, env, depth, index: index + 1, stack: None, pattern: None });
                    }
                    Flow::Next(V::Undefined)
                })
            }
            Frame::Expression { id, env, depth, stack } => {
                let (stmt, branches) = program.nodes[id];
                match expression(engine, resumable_expr(stmt, producer).unwrap(), env, depth + 1, Some((stack, resume_value)), pause, root_turn).await {
                    Ok(Expression::Suspend { at, stack, stop }) => {
                        frames.push(Frame::Expression { id, env, depth, stack });
                        return Ok(Drive::Suspended { frames, at, depth, stop });
                    }
                    Ok(Expression::Value(value)) => expression_flow(engine, stmt, branches, env, depth, value, &mut statement),
                    Err(error) => Err(error),
                }
            }
            Frame::BindResume { id, env } => {
                let S::Bind(bindings) = &program.nodes[id].0.kind else { unreachable!() };
                let (name, constant, _) = &bindings[0];
                engine.from_json(resume_value, 0).and_then(|value| engine.bind(env, name, value, *constant)).map(|()| Flow::Next(V::Undefined))
            }
            Frame::List { id, next, env, depth } => {
                if matches!(flow, Ok(Flow::Next(_))) {
                    if let Some(&node) = program.lists[id].get(next) {
                        frames.push(Frame::List { id, next: next + 1, env, depth });
                        statement = Some((node, env, depth + 1));
                    }
                }
                continue;
            }
            Frame::Label { id } => flow.map(|flow| flow.at_label(program.nodes[id].0.at)),
            frame @ (Frame::Catch { .. } | Frame::Finally { .. }) => {
                // Fatal execution stops are not script exceptions and must not run cleanup.
                if matches!(&flow, Err(error) if error.fatal) {
                    continue;
                }
                let (id, env, depth, phase) = match frame {
                    Frame::Catch { id, env, depth } => (id, env, depth, None),
                    Frame::Finally { id, env, depth, phase } => (id, env, depth, Some(phase)),
                    _ => unreachable!(),
                };
                let (stmt, [_, catch, cleanup]) = program.nodes[id];
                match (phase, flow, stmt.kind.catch_handler()) {
                    (Some(FinallyPhase::Cleanup(prior)), cleanup, _) => complete_finally(prior, cleanup),
                    (phase @ (None | Some(FinallyPhase::Try)), Err(error), Some((target, _))) => {
                        // Once binding starts, only the cleanup frame remains to handle its faults.
                        if phase.is_some() {
                            frames.push(Frame::Finally { id, env, depth, phase: FinallyPhase::Catch });
                        }
                        let binding = async {
                            let (child, pattern) = engine.catch_env(env, target, error)?;
                            let pending = if let Some((root, value)) = pattern {
                                 apply_pattern(engine, binding::Walk::new(root, depth + 1), child, PatternMode::Declare(true),
                                    stmt.at, Expression::Value(value), pause, root_turn).await?
                            } else {
                                None
                            };
                            Ok((child, pending))
                        };
                        match binding.await {
                            Ok((child, Some(PatternSuspension { at, stack, stop, pattern }))) => {
                                frames.push(Frame::CatchBinding { id, env: child, depth, pattern, stack });
                                return Ok(Drive::Suspended { frames, at, depth, stop });
                            }
                            Ok((child, None)) => push_list(engine, &mut frames, catch, child, depth + 1),
                            Err(error) => Err(error),
                        }
                    }
                    (Some(FinallyPhase::Try | FinallyPhase::Catch), flow, _) => {
                        engine.env(env).and_then(|child| {
                            if let Err(error) = &flow {
                                if error.any_rejection.is_some() {
                                    // The cleanup frame can save a separate copy of these details.
                                    engine.reserve(error.retained_bytes())?;
                                }
                            }
                            frames.push(Frame::Finally { id, env, depth, phase: FinallyPhase::Cleanup(flow) });
                            push_list(engine, &mut frames, cleanup, child, depth + 1)
                        })
                    }
                    (None, flow, _) => flow,
                }
            }
            Frame::CatchBinding { id, env, depth, pattern, stack } => {
                let (stmt, [_, catch, _]) = program.nodes[id];
                let S::TryPattern(_, root, _, _) = &stmt.kind else { unreachable!() };
                let (walk, expr, eval_depth) = binding::Walk::restore(
                    root, depth + 1, &pattern, &engine.state.lock().unwrap(), engine.limits.max_depth,
                ).expect("validated catch binding continuation");
                let binding = async {
                    let value = expression(engine, expr, env, eval_depth, Some((stack, resume_value)), pause, root_turn).await?;
                     apply_pattern(engine, walk, env, PatternMode::Declare(true), stmt.at, value, pause, root_turn).await
                };
                match binding.await {
                    Ok(Some(PatternSuspension { at, stack, stop, pattern })) => {
                        frames.push(Frame::CatchBinding { id, env, depth, pattern, stack });
                        return Ok(Drive::Suspended { frames, at, depth, stop });
                    }
                    Ok(None) => push_list(engine, &mut frames, catch, env, depth + 1),
                    Err(error) => Err(error),
                }
            }
            Frame::Loop { id, initial, mut env, depth, items, index } => {
                let (stmt, _) = program.nodes[id];
                match flow.map(|flow| flow.at_loop(stmt.at)) {
                    Ok(Flow::Break) => empty(),
                    Ok(Flow::Next(_) | Flow::Continue) => {
                        (|| -> R<Flow> {
                            if index > 0 {
                                if let S::For(init, _, _, _) = &stmt.kind {
                                    if let Some(bindings) = mutable_declarations(init.as_deref()) {
                                        env = engine.iteration_env(initial, env, bindings, depth + 1)?;
                                    }
                                }
                            }
                            let Some(items) = items else {
                                let phase = if index > 0 && matches!(stmt.kind, S::For(..)) { Header::Update } else { Header::Test };
                                frames.push(Frame::LoopHeader { id, initial, env, depth, index, phase, stack: None });
                                return empty();
                            };
                            engine.step(stmt.at, depth)?;
                            if index < engine.state.lock().unwrap().arrays[items].len() {
                                frames.push(Frame::Loop { id, initial, env, depth, items: Some(items), index: index + 1 });
                                frames.push(Frame::ForOfItem { id, depth, adopted: None });
                            }
                            empty()
                        })()
                    }
                    other => other,
                }
            }
            Frame::ScriptLoop { id, env, depth, mode, mut phase, mut pending, mut close } => {
                use script_iterator::{Phase,Action};
                let at = program.nodes[id].0.at;
                if let Phase::Body(r,f,_) = phase {
                    match flow.map(|v| v.at_loop(at)) {
                        Ok(Flow::Continue | Flow::Next(_)) => phase = Phase::Next(r,f),
                        Err(e) if e.fatal => { flow=Err(e); continue; }
                        prior => { close=Some(prior); phase=Phase::ReturnMethod(r); }
                    }
                }
                let result = async {
                    engine.step(at,depth)?;
                    if let Some(ScriptPending::Ready(v)) = &pending { return Ok(Call::Value(v.clone())); }
                    if let Some(ScriptPending::Waiting(slot)) = &pending { return Ok(Call::Value(V::Promise(*slot))); }
                    match engine.iterator_action(&phase)? {
                        Action::Value(v) => Ok(Call::Value(v)),
                        Action::Call(slot,r,getter) => {
                            if let Some(ScriptPending::Running(frames)) = pending.take() {
                                let f = engine.computed_methods.callbacks.get(&slot.at).ok_or_else(|| fault("checkpoint","Invalid iterator activation",at,true))?.clone();
                                let result = resume_function(engine,&f,frames,depth+2,resume_value,pause,root_turn).await?;
                                function_call(f,result)
                            } else {
                                let (f,args) = engine.iterator_callable(&slot,r,getter)?;
                                start_call(engine,f,args,at,depth+1,pause,root_turn).await
                            }
                        }
                    }
                }.await;
                let advanced = match result {
                    Ok(Call::Suspend { state: CallState::Function(a), at, depth: site_depth, stop }) => {
                        frames.push(Frame::ScriptLoop { id,env,depth,mode,phase,pending: Some(ScriptPending::Running(a.frames)),close });
                        return Ok(Drive::Suspended { frames,at,depth:site_depth,stop });
                    }
                    Ok(Call::Suspend { .. }) => unreachable!("only script functions enter iterator callbacks"),
                    Ok(Call::Value(v)) if scheduler::has_owner(engine) => {
                        frames.push(Frame::ScriptLoop { id,env,depth,mode,phase,pending: Some(ScriptPending::Ready(v)),close });
                        return Ok(Drive::Suspended { frames,at,depth,stop:scheduler::Stop::Parked });
                    }
                    Ok(Call::Value(v)) if mode.awaits(&phase) => {
                      let settled = match scheduler::adopt_thenable(engine,v,depth+1,true) {
                        Err(e) => Err(e),
                        Ok(input) => match await_ready(engine,&input,depth+1,pause,root_turn) {
                            Some(result) => result,
                            None => {
                                let V::Promise(slot) = input else { unreachable!() };
                                frames.push(Frame::ScriptLoop { id,env,depth,mode,phase,pending:Some(ScriptPending::Waiting(slot)),close });
                                return Ok(Drive::Suspended { frames,at,depth,stop:scheduler::Stop::Wait(input,depth+1) });
                            }
                        },
                      };
                      match (settled,&phase) {
                          (Err(e),Phase::Value(r,..)) if !e.fatal && mode == script_iterator::Mode::Adapt => {
                              close = Some(Err(e)); Ok(Some(Phase::RejectReturnMethod(r.clone())))
                          }
                          (result,_) => result.and_then(|v| engine.iterator_advance(mode,phase,v)),
                      }
                    }
                    Ok(Call::Value(v)) => engine.iterator_advance(mode,phase,v), Err(e) => Err(e),
                };
                match advanced {
                    Ok(Some(phase)) => {
                        let item = matches!(phase,Phase::Body(..));
                        frames.push(Frame::ScriptLoop { id,env,depth,mode,phase,pending:None,close });
                        if item { frames.push(Frame::ForOfItem { id,depth,adopted:None }); }
                        empty()
                    }
                    other => { let result=other.map(|_| ()); if let Some(prior)=close { finish_loop_close(prior,result) } else { result.and_then(|_| empty()) } }
                }
            }
            Frame::GeneratorLoop { id, env, depth, generator, .. } => {
                let (stmt, _) = program.nodes[id];
                match flow.map(|flow| flow.at_loop(stmt.at)) {
                    Ok(Flow::Next(_) | Flow::Continue) => {
                        if generator::check_consumer(engine, generator, matches!(stmt.kind, S::ForAwaitOf(..)), stmt.at)? {
                             match generator::begin_async(engine, generator, depth + 1, false) {
                                Ok(Some(cursor)) => {
                                    frames.push(Frame::GeneratorLoop { id, env, depth, generator, item: None });
                                     frames.push(Frame::AsyncGeneratorPull { generator, index: cursor.next, phase: None, closing: None });
                                    empty()
                                }
                                Ok(None) => empty(),
                                Err(error) => Err(error),
                            }
                        } else {
                            match generator::advance(engine, generator, depth + 1, false).await {
                                Ok((item, false)) => {
                                    frames.push(Frame::GeneratorLoop { id, env, depth, generator, item: Some(item) });
                                    frames.push(Frame::ForOfItem { id, depth, adopted: None });
                                    empty()
                                }
                                Ok((_, true)) => empty(),
                                Err(error) => Err(error),
                            }
                        }
                    }
                     prior if generator::loop_return_origin(engine, generator).is_some() => {
                        if let Err(error) = &prior {
                            if error.fatal { return Err(error.clone()); }
                        }
                         let origin = generator::loop_return_origin(engine, generator).expect("parked loop close origin");
                         match generator::begin_async(engine, generator, depth + 1, false) {
                            Ok(Some(cursor)) => {
                                frames.push(Frame::GeneratorLoop { id, env, depth, generator, item: None });
                                frames.push(Frame::AsyncGeneratorPull { generator, index: cursor.next, phase: None,
                                    closing: Some(LoopClose { origin, prior }) });
                                empty()
                            }
                            Ok(None) => Err(fault("checkpoint", "Missing async generator close cursor", stmt.at, true)),
                            Err(error) => finish_loop_close(prior, Err(error)),
                        }
                    }
                    other => {
                         if let Some(closed) = generator::close_sync_loop(engine, generator, depth + 1, &other).await {
                             closed.map(|flow| if matches!(flow, Flow::Break) { Flow::Next(V::Undefined) } else { flow })
                         } else {
                         let closed = generator::close(engine, generator);
                         other.and_then(|flow| {
                             closed?;
                             if matches!(flow, Flow::Break) { empty() } else { Ok(flow) }
                         })
                         }
                    }
                }
            }
             Frame::AsyncGeneratorPull { generator, index, phase, closing } => {
                let Some(Frame::GeneratorLoop { id, env, depth, .. }) = frames.pop() else { unreachable!("async generator pull owner") };
                let mut cursor = generator::busy_cursor(engine, generator)?;
                cursor.loop_close_origin = closing.as_ref().map(|close| close.origin);
                let input = if closing.is_some() { generator::Resume::Return(V::Undefined) } else { generator::Resume::Next(None) };
                 match pull_async_generator(engine, generator, None, cursor, index, phase, depth + 1, resume_value, pause, root_turn, input).await {
                    Ok(AsyncPull::Yield(item, mut cursor)) => {
                        cursor.loop_close_origin = None;
                        generator::finish_async(engine, generator, Some(cursor));
                        if let Some(close) = closing { finish_loop_close(close.prior, Ok(())) } else {
                            frames.push(Frame::GeneratorLoop { id, env, depth, generator, item: Some(item) });
                            frames.push(Frame::ForOfItem { id, depth, adopted: None });
                            empty()
                        }
                    }
                    Ok(AsyncPull::Done(_)) => {
                        generator::finish_async(engine, generator, None);
                        closing.map_or_else(empty, |close| finish_loop_close(close.prior, Ok(())))
                    }
                    Ok(AsyncPull::Suspended { index, phase, at, depth: site_depth, stop }) => {
                        frames.push(Frame::GeneratorLoop { id, env, depth, generator, item: None });
                        frames.push(Frame::AsyncGeneratorPull { generator, index, phase: Some(phase), closing });
                        return Ok(Drive::Suspended { frames, at, depth: site_depth, stop });
                    }
                    Err(error) => {
                        generator::finish_async(engine, generator, None);
                        if let Some(close) = closing { finish_loop_close(close.prior, Err(error)) } else { Err(error) }
                    }
                }
            }
            Frame::CollectionLoop { id, env, depth, collection, mut index, .. } => {
                let (stmt, _) = program.nodes[id];
                match flow.map(|flow| flow.at_loop(stmt.at)) {
                    Ok(Flow::Break) => empty(),
                    Ok(Flow::Next(_) | Flow::Continue) => {
                        match engine.collection_next(collection, &mut index, depth + 1) {
                            Ok(Some(item)) => {
                                frames.push(Frame::CollectionLoop { id, env, depth, collection, index, item: Some(item) });
                                frames.push(Frame::ForOfItem { id, depth, adopted: None });
                                empty()
                            }
                            Ok(None) => empty(),
                            Err(error) => Err(error),
                        }
                    }
                    other => other,
                }
            }
            Frame::CollectionIteratorLoop { id, env, depth, iterator, .. } => {
                let (stmt, _) = program.nodes[id];
                match flow.map(|flow| flow.at_loop(stmt.at)) {
                    Ok(Flow::Break) => empty(),
                    Ok(Flow::Next(_) | Flow::Continue) => {
                        match engine.collection_iterator_advance(iterator, depth + 1) {
                            Ok(Some(item)) => {
                                frames.push(Frame::CollectionIteratorLoop { id, env, depth, iterator, item: Some(item) });
                                frames.push(Frame::ForOfItem { id, depth, adopted: None });
                                empty()
                            }
                            Ok(None) => empty(),
                            Err(error) => Err(error),
                        }
                    }
                    other => other,
                }
            }
            Frame::LoopHeader { id, initial, env, depth, index, phase, stack } => {
                if !matches!(flow, Ok(Flow::Next(_))) {
                    continue;
                }
                let (stmt, [child, _, _]) = program.nodes[id];
                let header = async {
                    if matches!(phase, Header::Init) {
                        let S::For(init, _, _, _) = &stmt.kind else { unreachable!() };
                        let env = match mutable_declarations(init.as_deref()) {
                             Some(bindings) => engine.iteration_env(initial, initial, bindings, depth + 1)?,
                            None => initial,
                        };
                        frames.push(Frame::Loop { id, initial, env, depth, items: None, index: 0 });
                        return Ok(None);
                    }
                    if matches!(phase, Header::Test) && stack.is_none() {
                        engine.step(stmt.at, depth)?;
                    }
                    let value = match phase.expr(stmt) {
                        None => V::Bool(true),
                        Some(root) => match expression(engine, root, env, depth + 1, stack.map(|stack| (stack, resume_value)), pause, root_turn).await? {
                            Expression::Value(value) => value,
                            Expression::Suspend { at, stack, stop } => {
                                frames.push(Frame::LoopHeader { id, initial, env, depth, index, phase, stack: Some(stack) });
                                return Ok(Some((at, stop)));
                            }
                        }
                    };
                    match phase {
                        Header::Init => unreachable!(),
                        Header::Update => frames.push(Frame::LoopHeader { id, initial, env, depth, index, phase: Header::Test, stack: None }),
                        Header::Test if value.truthy() => {
                            let index = if matches!(stmt.kind, S::DoWhile(..)) { 1 } else { index + 1 };
                            frames.push(Frame::Loop { id, initial, env, depth, items: None, index });
                            statement = Some((child, env, depth + 1));
                        }
                        Header::Test => {}
                         Header::Source if matches!(value, V::Generator(_)) && !matches!(stmt.kind, S::ForIn(..)) => {
                             let V::Generator(generator) = value else { unreachable!() };
                             generator::check_consumer(engine, generator, matches!(stmt.kind, S::ForAwaitOf(..)), stmt.at)?;
                            frames.push(Frame::GeneratorLoop { id, env, depth, generator, item: None });
                        }
                        Header::Source if matches!(value, V::Collection(_)) && !matches!(stmt.kind, S::ForIn(..)) => {
                            let V::Collection(collection) = value else { unreachable!() };
                            frames.push(Frame::CollectionLoop { id, env, depth, collection, index: 0, item: None });
                        }
                        Header::Source if matches!(value, V::CollectionIterator(_)) && !matches!(stmt.kind, S::ForIn(..)) => {
                            let V::CollectionIterator(iterator) = value else { unreachable!() };
                            frames.push(Frame::CollectionIteratorLoop { id, env, depth, iterator, item: None });
                        }
                        Header::Source if matches!(value, V::SearchParams(_)) && !matches!(stmt.kind, S::ForIn(..)) => {
                            let V::SearchParams(target) = value else { unreachable!() };
                            let iterator = engine.params_iterator(target, collection::Projection::Entries, depth + 1)?;
                            frames.push(Frame::CollectionIteratorLoop { id, env, depth, iterator, item: None });
                        }
                        Header::Source if matches!(value, V::ByteCodec(_)) && !matches!(stmt.kind, S::ForIn(..)) => {
                            let V::ByteCodec(target) = value else { unreachable!() };
                            let iterator = engine.byte_cursor(target, collection::Projection::Values, depth + 1)?;
                            frames.push(Frame::CollectionIteratorLoop { id, env, depth, iterator, item: None });
                        }
                        Header::Source if engine.iterator_open(stmt,&value).is_some() && !producer => {
                            let (mode,phase) = engine.iterator_open(stmt,&value).unwrap();
                            frames.push(Frame::ScriptLoop { id,env,depth,mode,phase,pending:None,close:None });
                        }
                        Header::Source => {
                            let items = engine.item_snapshot(&stmt.kind, value, stmt.at, depth)?;
                            let V::Array(snapshot) = engine.array(items)? else { unreachable!() };
                            frames.push(Frame::Loop { id, initial, env, depth, items: Some(snapshot), index: 0 });
                        }
                    }
                    Ok(None)
                };
                match header.await {
                    Ok(Some((at, stop))) => return Ok(Drive::Suspended { frames, at, depth, stop }),
                    Ok(None) => empty(),
                    Err(error) => Err(error),
                }
            }
            Frame::ForOfItem { id, depth, adopted } => {
                let (stmt, [child, _, _]) = program.nodes[id];
                let (target, mode, _, _) = stmt.kind.item_loop().unwrap();
                let (outer, item) = {
                    let state = engine.state.lock().unwrap();
                    let (outer, item) = for_of_item(frames.last().expect("preceding for-of loop"), id, depth, &state)
                        .expect("validated for-of item continuation");
                    (outer, item.clone())
                };
                let await_item = matches!(stmt.kind, S::ForAwaitOf(..)) && !matches!(frames.last(),Some(Frame::ScriptLoop { .. }));
                let mut was_promise = matches!(item, V::Promise(_));
                let value = if await_item {
                    let wait_depth = depth + 1;
                    let item = match adopted {
                        Some(slot) => Ok(V::Promise(slot)),
                        None => scheduler::adopt_thenable(engine, item, wait_depth, true),
                    };
                    match item {
                        Ok(item) => {
                            let adopted = adopted.or_else(|| match item {
                                V::Promise(slot) if !was_promise => Some(slot),
                                _ => None,
                            });
                            was_promise |= adopted.is_some();
                            let Some(value) = await_ready(engine, &item, wait_depth, pause, root_turn) else {
                                frames.push(Frame::ForOfItem { id, depth, adopted });
                                return Ok(Drive::Suspended { frames, at: stmt.at, depth, stop: scheduler::Stop::Wait(item, wait_depth) });
                            };
                            value
                        }
                        Err(error) => Err(error),
                    }.map_err(|mut error| { error.at.get_or_insert(stmt.at); error })
                } else {
                    Ok(item)
                };
                let binding = async {
                    let value = value?;
                    let scope = match mode {
                        PatternMode::Declare(_) => engine.env(outer)?,
                        PatternMode::Assign => outer,
                    };
                    match (target, mode) {
                        (BindingTarget::Name(name), PatternMode::Declare(constant)) => engine.bind(scope, name, value, constant)?,
                        (BindingTarget::Pattern(root), _) => {
                            let resolved = (await_item && was_promise && matches!(mode, PatternMode::Assign)
                                && root.has_binding_expression()).then(|| value.clone());
                            let walk = binding::Walk::new(root, depth + 1);
                            if let Some(PatternSuspension { at, stack, stop, pattern }) = apply_pattern(
                                engine, walk, scope, mode, stmt.at, Expression::Value(value), pause, root_turn,
                            ).await? {
                                if let Some(value) = &resolved {
                                    engine.reserve(literal_spread::owned_clone_bytes(value))?;
                                }
                                frames.push(Frame::ForOfBinding { id, env: scope, depth, pattern, stack, resolved });
                                return Ok(Some((at, stop)));
                            }
                        }
                        _ => unreachable!(),
                    }
                    statement = Some((child, scope, depth + 1));
                    Ok(None)
                };
                match binding.await {
                    Ok(Some((at, stop))) => return Ok(Drive::Suspended { frames, at, depth, stop }),
                    Ok(None) => empty(),
                    Err(error) => Err(error),
                }
            }
            Frame::ForOfBinding { id, env, depth, pattern, stack, resolved } => {
                if !matches!(flow, Ok(Flow::Next(_))) {
                    continue;
                }
                let (stmt, [child, _, _]) = program.nodes[id];
                let (mode, walk, expr, eval_depth) = restore_for_of_binding(
                     stmt, id, env, depth, &pattern, resolved.as_ref(), frames.last().expect("preceding for-of loop"),
                    &engine.state.lock().unwrap(), engine.limits.max_depth,
                 ).expect("validated for-of binding continuation");
                 let binding = async {
                     let evaluated = expression(engine, expr, env, eval_depth, Some((stack, resume_value)), pause, root_turn).await?;
                    apply_pattern(engine, walk, env, mode, stmt.at, evaluated, pause, root_turn).await
                };
                match binding.await {
                    Ok(Some(PatternSuspension { at, stack, stop, pattern })) => {
                        frames.push(Frame::ForOfBinding { id, env, depth, pattern, stack, resolved });
                        return Ok(Drive::Suspended { frames, at, depth, stop });
                    }
                    Ok(None) => {
                        statement = Some((child, env, depth + 1));
                        empty()
                    }
                    Err(error) => Err(error),
                }
            }
            Frame::Switch { id, env, depth, phase } => {
                let (stmt, [lists, _, _]) = program.nodes[id];
                let S::Switch(root, cases) = &stmt.kind else { unreachable!() };
                match phase {
                    SwitchPhase::Discriminant(stack) => {
                        match expression(engine, root, env, depth + 1, stack.map(|stack| (stack, resume_value)), pause, root_turn).await {
                            Ok(Expression::Suspend { at, stack, stop }) => {
                                frames.push(Frame::Switch { id, env, depth, phase: SwitchPhase::Discriminant(Some(stack)) });
                                return Ok(Drive::Suspended { frames, at, depth, stop });
                            }
                            Ok(Expression::Value(discriminant)) => engine.env(env).map(|env| {
                                frames.push(Frame::Switch { id, env, depth, phase: SwitchPhase::Case { index: 0, discriminant, stack: None } });
                                Flow::Next(V::Undefined)
                            }),
                            Err(error) => Err(error),
                        }
                    }
                    SwitchPhase::Case { index, discriminant, stack } => {
                        if let Some(case) = cases.get(index) {
                            let test = async {
                                if stack.is_none() {
                                    engine.step(case.at, depth + 1)?;
                                }
                                match &case.test {
                                    Some(test) => expression(engine, test, env, depth + 2, stack.map(|stack| (stack, resume_value)), pause, root_turn).await,
                                    None => Ok(Expression::Value(V::Undefined)),
                                }
                            };
                            let phase = match test.await {
                                Ok(Expression::Suspend { at, stack, stop }) => {
                                    frames.push(Frame::Switch { id, env, depth, phase: SwitchPhase::Case { index, discriminant, stack: Some(stack) } });
                                    return Ok(Drive::Suspended { frames, at, depth, stop });
                                }
                                Ok(Expression::Value(value)) if case.test.is_some() && equal(&discriminant, &value) => SwitchPhase::Body { next: index },
                                Ok(Expression::Value(_)) => SwitchPhase::Case { index: index + 1, discriminant, stack: None },
                                Err(error) => {
                                    flow = Err(error);
                                    continue;
                                }
                            };
                            frames.push(Frame::Switch { id, env, depth, phase });
                        } else if let Some(next) = cases.iter().position(|case| case.test.is_none()) {
                            frames.push(Frame::Switch { id, env, depth, phase: SwitchPhase::Body { next } });
                        }
                        empty()
                    }
                    SwitchPhase::Body { next } => match flow {
                        Ok(Flow::Break) => empty(),
                        Ok(Flow::Next(_)) => {
                            if let Some(&list) = program.switch_lists[lists].get(next) {
                                // Charge for entering the clause before installing its continuation.
                                let result = engine.step(0, depth + 1);
                                if result.is_ok() {
                                    frames.push(Frame::Switch { id, env, depth, phase: SwitchPhase::Body { next: next + 1 } });
                                    frames.push(Frame::List { id: list, next: 0, env, depth: depth + 1 });
                                }
                                result.map(|()| Flow::Next(V::Undefined))
                            } else {
                                empty()
                            }
                        }
                        other => other,
                    },
                }
            }
            Frame::Parameters { .. } => unreachable!("parameter frames are handled before the body"),
        };
        flow = result;
    }
    }.boxed()
}

fn expression_flow(
    engine: &Engine, stmt: &Stmt, [yes, no, _]: [usize; 3], env: usize, depth: usize,
    value: V, statement: &mut Option<(usize, usize, usize)>,
) -> R<Flow> {
    match &stmt.kind {
        S::Expr(_) => Ok(Flow::Next(value)),
         S::Return(_) | S::Yield(_) | S::YieldBind(..) | S::YieldStar(_) | S::YieldStarBind(..) => Ok(Flow::Return(value)),
        S::Throw(_) => Err(engine.thrown(value, stmt.at)?),
        S::If(_, _, alternative) => {
            if value.truthy() {
                *statement = Some((yes, env, depth + 1));
            } else if alternative.is_some() {
                *statement = Some((no, env, depth + 1));
            }
            empty()
        }
        S::Bind(_) | S::Destructure(..) => {
            let (target, constant, _) = stmt.kind.declaration(0).unwrap();
            match target {
                BindingTarget::Name(name) => engine.bind(env, name, value, constant)?,
                BindingTarget::Pattern(pattern) => {
                    let mut walk = binding::Walk::new(pattern, depth + 1);
                    if walk.advance(engine, env, value, constant, stmt.at)?.is_some() {
                        return Err(fault("checkpoint", "Missing SillyScript pattern continuation", stmt.at, true));
                    }
                }
            }
            empty()
        }
        _ => unreachable!(),
    }
}

fn resume_binding(stmt: &Stmt) -> bool {
    matches!(&stmt.kind, S::Bind(bindings)
        if matches!(bindings.as_slice(), [(_, _, Some(expr))] if checkpoint::is_suspend(expr)))
}

fn push_list(engine: &Engine, frames: &mut Vec<Frame>, id: usize, env: usize, depth: usize) -> R<Flow> {
    engine.step(0, depth)?;
    frames.push(Frame::List { id, next: 0, env, depth });
    empty()
}

#[allow(clippy::too_many_arguments)]
async fn dispatch(
    engine: &Engine, stmt: &Stmt, id: usize, [a, b, _]: [usize; 3], env: usize, depth: usize,
    frames: &mut Vec<Frame>, statement: &mut Option<(usize, usize, usize)>,
) -> R<Flow> {
    match &stmt.kind {
        S::Block(_) | S::If(..) | S::While(..) | S::For(..) | S::ForOf(..)
        | S::ForOfPattern(..) | S::ForOfAssign(..) | S::ForAwaitOf(..) | S::ForIn(..)
        | S::Try(..) | S::TryFinally(..) | S::TryPattern(..) | S::DoWhile(..) | S::Switch(..) | S::Label(_) => {
            engine.checkpoint(stmt.at, depth).await?;
        }
        _ => return engine.stmt(stmt, env, depth).await,
    }
    match &stmt.kind {
        S::Block(_) => return push_list(engine, frames, a, engine.env(env)?, depth + 1),
        S::Label(_) => {
            frames.push(Frame::Label { id });
            *statement = Some((a, env, depth + 1));
        }
        S::If(test, _, no) => {
            if engine.eval(test, env, depth + 1).await?.truthy() {
                *statement = Some((a, env, depth + 1));
            } else if no.is_some() {
                *statement = Some((b, env, depth + 1));
            }
        }
        S::While(..) => frames.push(Frame::Loop { id, initial: env, env, depth, items: None, index: 0 }),
        S::DoWhile(..) => {
            engine.step(stmt.at, depth)?;
            frames.push(Frame::Loop { id, initial: env, env, depth, items: None, index: 1 });
            *statement = Some((a, env, depth + 1));
        }
        S::Switch(..) => frames.push(Frame::Switch { id, env, depth, phase: SwitchPhase::Discriminant(None) }),
        S::For(init, _, _, _) => {
            let initial = engine.env(env)?;
            frames.push(Frame::LoopHeader { id, initial, env: initial, depth, index: 0, phase: Header::Init, stack: None });
            if init.is_some() {
                *statement = Some((b, initial, depth + 1));
            }
        }
        S::ForOf(..) | S::ForOfPattern(..) | S::ForOfAssign(..) | S::ForAwaitOf(..) | S::ForIn(..) => {
            frames.push(Frame::LoopHeader { id, initial: env, env, depth, index: 0, phase: Header::Source, stack: None });
        }
        S::Try(..) | S::TryPattern(_, _, _, None) => {
            let child = engine.env(env)?;
            frames.push(Frame::Catch { id, env, depth });
            return push_list(engine, frames, a, child, depth + 1);
        }
        S::TryFinally(..) | S::TryPattern(_, _, _, Some(_)) => {
            let child = engine.env(env)?;
            frames.push(Frame::Finally { id, env, depth, phase: FinallyPhase::Try });
            return push_list(engine, frames, a, child, depth + 1);
        }
        _ => unreachable!(),
    }
    empty()
}