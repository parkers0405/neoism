//! Ordinary record iterator. No native method, resolver, promise, or tool handle
//! is callable through this protocol. Callback bytecode comes from parsed source.
use super::*;
use literal_spread::ScriptSlot as Slot;
use crate::MAX_CHECKPOINT_BYTES;

#[derive(Clone, Serialize, Deserialize)]
pub(super) enum Phase {
    Open(V, Slot), NextMethod(V), Next(V, Slot), Done(V, Slot, V), Value(V, Slot, V),
    Body(V, Slot, V), ReturnMethod(V), Return(V, Slot),
    EndValue(V), CloseDone(V), CloseValue(V), RejectReturnMethod(V), RejectReturn(V, Slot),
}
#[derive(Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(super) enum Mode { #[default] Sync, Adapt, Async }

impl Mode {
    pub(super) fn awaits(self, phase: &Phase) -> bool {
        match self {
            Self::Sync => false,
            Self::Adapt => matches!(phase,Phase::Value(..) | Phase::EndValue(_) | Phase::CloseValue(_)),
            Self::Async => matches!(phase,Phase::Next(..) | Phase::Return(..)),
        }
    }
}
pub(super) enum Action { Value(V), Call(Slot, V, bool) }
pub(super) fn record(v: V) -> R<V> {
    if matches!(v, V::Object(_) | V::GetterRecord(_)) { Ok(v) }
    else { Err(fault("type", "Iterator method must return a script record", usize::MAX, false)) }
}
pub(super) fn eligible(stmt: &Stmt) -> bool { matches!(stmt.kind, S::ForOf(..) | S::ForOfPattern(..) | S::ForOfAssign(..) | S::ForAwaitOf(..)) }

impl Engine {
    pub(super) fn iterator_open(&self, stmt: &Stmt, source: &V) -> Option<(Mode,Phase)> {
        if !eligible(stmt) { return None; }
        self.script_factory(source, matches!(stmt.kind,S::ForAwaitOf(..)))
    }
    pub(super) fn script_factory(&self, source: &V, adapting: bool) -> Option<(Mode,Phase)> {
        let V::Object(id) = source else { return None; };
        let state = self.state.lock().unwrap();
        if let Some(s) = prototype::chain(&state.prototypes,*id).find_map(|i| state.async_iterator_methods.get(&i)).filter(|_| adapting) {
            return Some((Mode::Async, Phase::Open(source.clone(),s.clone())));
        }
        let slot = prototype::chain(&state.prototypes,*id).find_map(|i| state.iterator_methods.get(&i));
        slot.map(|s| (if adapting { Mode::Adapt } else { Mode::Sync }, Phase::Open(source.clone(), s.clone())))
    }
    pub(super) fn iterator_slot(&self, value: V, getter: bool, allow_async: bool) -> R<Slot> {
        let V::Function(f, env, id) = value else { return Err(fault("type", "Expected own synchronous script iterator method", usize::MAX, false)); };
        if f.generator || (f.asynchronous && !allow_async) || getters::script(&f) != getter || getters::setter(&f) {
            return Err(fault("type", "Invalid script iterator callback",usize::MAX,false));
        }
        // Restored closures no longer share Arc identity with the parser. Match
        // their source definition before retaining a slot rather than bytecode.
        let defs = &self.computed_methods.callbacks;
        for (at, def) in defs {
            self.step(*at, 0)?;
            if Arc::ptr_eq(def, &f) || (def.body.first().map(|s| s.at) == f.body.first().map(|s| s.at)
                && def.params == f.params && bounded_json(&f, MAX_CHECKPOINT_BYTES).is_ok_and(|b| bounded_json(def, MAX_CHECKPOINT_BYTES).is_ok_and(|v| b == v))) {
                return Ok(Slot { at: *at, env, id });
            }
        }
        Err(fault("type", "Expected own synchronous script iterator method", usize::MAX, false))
    }
    pub(super) fn iterator_action(&self, phase: &Phase) -> R<Action> {
        let (base, key) = match phase {
            Phase::Open(r,f) | Phase::Next(r,f) | Phase::Return(r,f) | Phase::RejectReturn(r,f) => return Ok(Action::Call(f.clone(),r.clone(),false)),
            Phase::NextMethod(r) => (r,"next"), Phase::ReturnMethod(r) | Phase::RejectReturnMethod(r) => (r,"return"),
            Phase::EndValue(r) | Phase::CloseValue(r) => (r,"value"), Phase::CloseDone(r) => (r,"done"),
            Phase::Done(_,_,r) => (r,"done"), Phase::Value(_,_,r) => (r,"value"), Phase::Body(..) => unreachable!(),
        };
        self.iterator_property(base,key)
    }
    pub(super) fn iterator_property(&self, base: &V, key: &str) -> R<Action> {
        if let Some(f) = self.own_getter(base,key)? { return Ok(Action::Call(self.iterator_slot(f,true,false)?,base.clone(),true)); }
        if matches!(base,V::GetterRecord(id) | V::Object(id) if self.is_accessor(*id,key)) { return Ok(Action::Value(V::Undefined)); }
        let (V::Object(id) | V::GetterRecord(id)) = base else { return Err(fault("checkpoint","Invalid iterator receiver",0,true)); };
        let state = self.state.lock().unwrap();
        Ok(Action::Value(prototype::owner(&state.prototypes,&state.objects,*id,key).map_or(V::Undefined,|i| state.objects[i][key].clone())))
    }
    pub(super) fn iterator_callable(&self, slot: &Slot, receiver: V, getter: bool) -> R<(V,Vec<V>)> {
        let f = self.computed_methods.callbacks.get(&slot.at).ok_or_else(|| fault("checkpoint","Invalid iterator callback",0,true))?;
        let env = if classes::method(f) { self.receiver_env(slot.env,receiver.clone())? } else { slot.env };
        Ok((V::Function(f.clone(),env,slot.id), if getter { vec![receiver] } else { vec![] }))
    }
    pub(super) fn iterator_advance(&self, mode: Mode, phase: Phase, v: V) -> R<Option<Phase>> {
        Ok(Some(match phase {
            Phase::Open(..) if !matches!(v,V::Object(_) | V::GetterRecord(_)) => return self.function_type_error("Iterator method result must be an object."),
            Phase::Open(..) => Phase::NextMethod(v),
            Phase::NextMethod(_) if !matches!(v,V::Function(..)) => return self.function_type_error("Iterator next must be a function."),
            Phase::NextMethod(r) => Phase::Next(r,self.iterator_slot(v,false,mode == Mode::Async)?),
            Phase::Next(..) if !matches!(v,V::Object(_) | V::GetterRecord(_)) => return self.function_type_error("Iterator next() result must be an object."),
            Phase::Next(r,f) => Phase::Done(r,f,v),
            Phase::Done(r,f,s) if !v.truthy() => Phase::Value(r,f,s),
            Phase::Done(_,_,s) if mode == Mode::Adapt => Phase::EndValue(s),
            Phase::Done(..) => return Ok(None),
            Phase::Value(r,f,_) => Phase::Body(r,f,v),
            Phase::ReturnMethod(_) | Phase::RejectReturnMethod(_) if matches!(v,V::Null | V::Undefined) => return Ok(None),
            Phase::RejectReturnMethod(r) => Phase::RejectReturn(r,self.iterator_slot(v,false,false)?),
            Phase::ReturnMethod(r) => Phase::Return(r,self.iterator_slot(v,false,mode == Mode::Async)?),
            Phase::Return(..) if mode == Mode::Adapt => Phase::CloseDone(record(v)?),
            Phase::CloseDone(r) => Phase::CloseValue(r),
            Phase::CloseValue(_) | Phase::EndValue(_) => return Ok(None),
            Phase::Return(..) | Phase::RejectReturn(..) => { record(v)?; return Ok(None); }
            Phase::Body(..) => unreachable!(),
        }))
    }
    pub(super) async fn iterator_turn(&self, mode: Mode, mut phase: Phase, depth: usize) -> R<Option<Phase>> {
        loop {
            self.step(0,depth)?;
            let v = match self.iterator_action(&phase)? {
                Action::Value(v) => v,
                Action::Call(slot,r,getter) => { let (f,args) = self.iterator_callable(&slot,r,getter)?; self.call(f,args,depth+1).await? }
            };
            let v = if mode.awaits(&phase) {
                let result = async { self.resolve(scheduler::adopt_thenable(self,v,depth,false)?,depth).await }.await;
                if let (Err(e),Mode::Adapt,Phase::Value(r,..)) = (&result,mode,&phase) {
                    if !e.fatal {
                        let closed = Box::pin(self.iterator_turn(mode,Phase::RejectReturnMethod(r.clone()),depth)).await;
                        if let Err(fatal) = closed { if fatal.fatal { return Err(fatal); } }
                    }
                }
                result?
            } else { v };
            match self.iterator_advance(mode,phase,v)? { Some(p @ Phase::Body(..)) => return Ok(Some(p)), Some(p) => phase=p, None => return Ok(None) }
        }
    }
}