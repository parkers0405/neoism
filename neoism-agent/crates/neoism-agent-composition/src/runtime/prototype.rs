//! Explicit record-to-record edges only. There is no handle for a native prototype.
use super::*;

pub(super) type Links = BTreeMap<usize, usize>;

pub(super) fn safe_slot(v: &V) -> bool {
    !matches!(v,V::Tool(_) | V::ToolNamespace(_) | V::Resolver {..} | V::Builtin(_) | V::Method(..)) && !matches!(v,V::Function(f,..) if f.generator)
}

pub(super) fn denied() -> Fault { fault("security","Prototype fields cannot carry native authority or generator callables",usize::MAX,false) }

pub(super) fn chain(links: &Links, id: usize) -> impl Iterator<Item = usize> + '_ {
    // Even a malformed checkpoint with a cycle must terminate before validation.
    std::iter::successors(Some(id), |i| links.get(i).copied()).take(links.len().saturating_add(1))
}

pub(super) fn owner(links: &Links, objects: &[BTreeMap<String,V>], id: usize, key: &str) -> Option<usize> {
    chain(links,id).find(|i| objects.get(*i).is_some_and(|o| o.contains_key(key)))
}

impl State {
    pub(super) fn record_handle(&self,id: usize) -> V {
        if self.getters.contains_key(&id) { V::GetterRecord(id) } else { V::Object(id) }
    }
}

impl Engine {
    pub(super) async fn prototype_op(&self, create: bool, base: V, args: &[V], depth: usize) -> R<V> {
        let parent = match base {
            V::Object(id) | V::GetterRecord(id) => {
                let mut s = self.state.lock().unwrap();
                if s.instances.contains_key(&id) || s.caught_errors.contains(&id) { return Err(fault("unsupported","Expected an ordinary script record",0,false)); }
                if !create { return Ok(s.prototypes.get(&id).map_or(V::Null,|p| s.record_handle(*p))); }
                let fields = s.objects[id].len();
                let parents = chain(&s.prototypes,id).take(self.limits.value_depth()).count();
                self.charge_steps(&mut s,0,depth,fields.saturating_add(parents) as u64)?;
                if !s.objects[id].values().all(safe_slot) { return Err(denied()); }
                if parents >= self.limits.value_depth() { return Err(fault("limit","Prototype chain too deep",0,true)); }
                Some(id)
            }
            V::Null if create => None,
            _ => return Err(fault("type","Prototype operation requires a script record",0,false)),
        };
        let result = self.object(BTreeMap::new())?;
        let V::Object(id) = result else { unreachable!() };
        if let Some(parent) = parent {
            self.reserve(128)?;
            self.state.lock().unwrap().prototypes.insert(id,parent);
        } else {
            self.reserve(128)?;
            self.state.lock().unwrap().null_prototypes.insert(id);
        }
        if let Some(props) = args.get(1).filter(|p| !matches!(p,V::Undefined)) {
            return self.descriptor_op("Object.defineProperties",result.clone(),&[result,props.clone()],depth).await;
        }
        Ok(result)
    }

    pub(super) fn for_in_snapshot(&self,source: V,at: usize,depth: usize) -> R<Vec<V>> {
        let (V::Object(id) | V::GetterRecord(id)) = source else { return self.own_key_snapshot(source,at,depth); };
        let mut s = self.state.lock().unwrap();
        let (count,bytes) = chain(&s.prototypes,id).flat_map(|i| s.objects[i].keys()).fold((0usize,0usize),|(n,b),k| (n+1,b.saturating_add(k.len())));
        self.charge_steps(&mut s,at,depth,(count+1) as u64)?;
        self.admit(&mut s,count.saturating_mul(160).saturating_add(bytes))?;
        let mut seen = std::collections::BTreeSet::new();
        let mut out = Vec::new();
        for i in chain(&s.prototypes,id) {
            for key in s.objects[i].keys() {
                if blocked(key) { return Err(fault("security","Prototype access is forbidden",at,false)); }
                if seen.insert(key) && s.enumerable(i,key) { out.push(V::Str(Arc::new(key.clone()))); }
            }
        }
        Ok(out)
    }
}