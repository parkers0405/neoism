//! Ordinary record iterator. No native method, resolver, promise, or tool handle
//! is callable through this protocol. Callback bytecode comes from parsed source.
use super::*;
use literal_spread::ScriptSlot as Slot;
use crate::MAX_CHECKPOINT_BYTES;

#[derive(Clone, Serialize, Deserialize)]
pub(super) enum Phase {
    Open(V, Slot), NextMethod(V), Next(V, Slot), Done(V, Slot, V), Value(V, Slot, V),
    Body(V, Slot, V), ReturnMethod(V), Return(V, Slot),
}
pub(super) enum Action { Value(V), Call(Slot, V, bool) }
fn record(v: V) -> R<V> {
    if matches!(v, V::Object(_) | V::GetterRecord(_)) { Ok(v) }
    else { Err(fault("type", "Iterator method must return a script record", usize::MAX, false)) }
}
pub(super) fn eligible(stmt: &Stmt) -> bool { matches!(stmt.kind, S::ForOf(..) | S::ForOfPattern(..) | S::ForOfAssign(..)) }

impl Engine {
    pub(super) fn iterator_open(&self, stmt: &Stmt, source: &V) -> Option<Phase> {
        let V::Object(id) = source else { return None; };
        if !eligible(stmt) { return None; }
        self.state.lock().unwrap().iterator_methods.get(id).map(|s| Phase::Open(source.clone(), s.clone()))
    }
    fn iterator_slot(&self, value: V, getter: bool) -> R<Slot> {
        let V::Function(f, env, id) = value else { return Err(fault("type", "Expected own synchronous script iterator method", usize::MAX, false)); };
        if f.generator || f.asynchronous || getters::script(&f) != getter || getters::setter(&f) {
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
            Phase::Open(r,f) | Phase::Next(r,f) | Phase::Return(r,f) => return Ok(Action::Call(f.clone(),r.clone(),false)),
            Phase::NextMethod(r) => (r,"next"), Phase::ReturnMethod(r) => (r,"return"),
            Phase::Done(_,_,r) => (r,"done"), Phase::Value(_,_,r) => (r,"value"), Phase::Body(..) => unreachable!(),
        };
        if let Some(f) = self.own_getter(base,key)? { return Ok(Action::Call(self.iterator_slot(f,true)?,base.clone(),true)); }
        if matches!(base,V::GetterRecord(id) if self.is_accessor(*id,key)) { return Ok(Action::Value(V::Undefined)); }
        // Deliberately do not consult class/prototype lookup.
        let (V::Object(id) | V::GetterRecord(id)) = base else { return Err(fault("checkpoint","Invalid iterator receiver",0,true)); };
        Ok(Action::Value(self.state.lock().unwrap().objects.get(*id).and_then(|o| o.get(key)).cloned().unwrap_or(V::Undefined)))
    }
    pub(super) fn iterator_callable(&self, slot: &Slot, receiver: V, getter: bool) -> R<(V,Vec<V>)> {
        let f = self.computed_methods.callbacks.get(&slot.at).ok_or_else(|| fault("checkpoint","Invalid iterator callback",0,true))?;
        let env = if classes::method(f) { self.receiver_env(slot.env,receiver.clone())? } else { slot.env };
        Ok((V::Function(f.clone(),env,slot.id), if getter { vec![receiver] } else { vec![] }))
    }
    pub(super) fn iterator_advance(&self, phase: Phase, v: V) -> R<Option<Phase>> {
        Ok(Some(match phase {
            Phase::Open(..) => Phase::NextMethod(record(v)?),
            Phase::NextMethod(r) => Phase::Next(r,self.iterator_slot(v,false)?),
            Phase::Next(r,f) => Phase::Done(r,f,record(v)?),
            Phase::Done(r,f,s) if !v.truthy() => Phase::Value(r,f,s),
            Phase::Done(..) => return Ok(None),
            Phase::Value(r,f,_) => Phase::Body(r,f,v),
            Phase::ReturnMethod(_) if matches!(v,V::Null | V::Undefined) => return Ok(None),
            Phase::ReturnMethod(r) => Phase::Return(r,self.iterator_slot(v,false)?),
            Phase::Return(..) => { record(v)?; return Ok(None); }
            Phase::Body(..) => unreachable!(),
        }))
    }
    pub(super) async fn iterator_turn(&self, mut phase: Phase, depth: usize) -> R<Option<Phase>> {
        loop {
            self.step(0,depth)?;
            let v = match self.iterator_action(&phase)? {
                Action::Value(v) => v,
                Action::Call(slot,r,getter) => { let (f,args) = self.iterator_callable(&slot,r,getter)?; self.call(f,args,depth+1).await? }
            };
            match self.iterator_advance(phase,v)? { Some(p @ Phase::Body(..)) => return Ok(Some(p)), Some(p) => phase=p, None => return Ok(None) }
        }
    }
}