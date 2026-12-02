//! Iterator requests issued by a generator. Only source-checked script slots
//! are callable. Keep next cached; look up return and throw on each request.
use super::*;
use literal_spread::ScriptSlot;
use script_iterator::{Action, Mode, Phase};

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Handle { receiver: usize, accessor: bool, next: ScriptSlot, pub(super) mode: Mode }

impl Handle {
    fn receiver(self) -> V { if self.accessor { V::GetterRecord(self.receiver) } else { V::Object(self.receiver) } }
    pub(super) fn valid(self, valid_value: &impl Fn(&V) -> bool, callbacks: &BTreeMap<usize,Arc<Function>>, envs: usize, ids: usize) -> bool {
        valid_value(&self.receiver()) && self.next.valid(callbacks,envs,ids) && callbacks.get(&self.next.at).is_some_and(|f|
            !f.generator && (!f.asynchronous || self.mode == Mode::Async) && !getters::script(f) && !getters::setter(f))
    }
    pub(super) async fn open(engine: &Engine, mode: Mode, open: Phase, depth: usize) -> R<Self> {
        let action = engine.iterator_action(&open)?;
        let receiver = script_iterator::record(eval(engine,action,None,depth).await?)?;
        let method = eval(engine,engine.iterator_property(&receiver,"next")?,None,depth).await?;
        let next = engine.iterator_slot(method,false,mode == Mode::Async)?;
        let accessor = matches!(receiver,V::GetterRecord(_));
        let (V::GetterRecord(receiver) | V::Object(receiver)) = receiver else { unreachable!() };
        Ok(Self { receiver,accessor,next,mode })
    }
    pub(super) async fn item(self, engine: &Engine, depth: usize) -> R<(V,bool)> {
        Ok(match engine.iterator_turn(self.mode,Phase::Next(self.receiver(),self.next),depth).await? {
            Some(Phase::Body(_,_,v)) => (v,false), None => (V::Undefined,true), _ => unreachable!(),
        })
    }
    pub(super) async fn close(self, engine: &Engine, depth: usize) -> R<V> {
        engine.iterator_turn(self.mode,Phase::ReturnMethod(self.receiver()),depth).await?;
        Ok(V::Undefined)
    }
    pub(super) async fn forward(self, engine: &Engine, input: Option<generator::DelegateInput>, at: usize, depth: usize) -> R<(V,bool)> {
        use generator::DelegateInput::*;
        let r = self.receiver();
        let (method,arg) = match input {
            Some(Next(v)) => (self.next,v), None => (self.next,V::Undefined),
            Some(req) => {
                let (key,arg) = match req { Return(v) => ("return",v), Throw(v) => ("throw",v), _ => unreachable!() };
                let method = eval(engine,engine.iterator_property(&r,key)?,None,depth).await?;
                if matches!(method,V::Null | V::Undefined) {
                    if key == "return" { return Ok((arg,true)); }
                    self.close(engine,depth).await?;
                    return Err(fault("type","The delegated iterator does not provide a throw() method.",at,false));
                }
                (engine.iterator_slot(method,false,self.mode == Mode::Async)?,arg)
            }
        };
        let v = eval(engine,Action::Call(method,r,false),Some(arg),depth).await?;
        let record = script_iterator::record(if self.mode == Mode::Async { settle(engine,v,depth).await? } else { v })?;
        let done = eval(engine,engine.iterator_property(&record,"done")?,None,depth).await?.truthy();
        let value = eval(engine,engine.iterator_property(&record,"value")?,None,depth).await?;
        let value = if self.mode == Mode::Adapt { settle(engine,value,depth).await? } else { value };
        Ok((value,done))
    }
}

async fn settle(engine: &Engine, v: V, depth: usize) -> R<V> {
    engine.resolve(scheduler::adopt_thenable(engine,v,depth,false)?,depth).await
}
async fn eval(engine: &Engine, action: Action, arg: Option<V>, depth: usize) -> R<V> {
    engine.step(0,depth)?;
    match action {
        Action::Value(v) => Ok(v),
        Action::Call(s,r,getter) => {
            let (f,mut args) = engine.iterator_callable(&s,r,getter)?;
            args.extend(arg);
            engine.call(f,args,depth+1).await
        }
    }
}