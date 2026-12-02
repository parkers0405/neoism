//! Sparse per-own-property exceptions. Integrity levels cap (never loosen) these flags.
//!
//! Definitions target script records with string keys. Accessor literals retain their
//! GetterRecord identity and source-validated callback storage; reflection returns
//! their get/set handles without calling them. Do not promote an Object handle to
//! GetterRecord here: aliases, strict host JSON and checkpoint validation distinguish
//! these types. Native and capability targets never go through member lookup.
use super::*;

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Attr {
    pub(super) writable: bool,
    enumerable: bool,
    pub(super) configurable: bool,
}
const NORMAL: Attr = Attr {
    writable: true,
    enumerable: true,
    configurable: true,
};
const LOCKED: Attr = Attr {
    writable: false,
    enumerable: false,
    configurable: false,
};
pub(super) type Heap = BTreeMap<usize, BTreeMap<String, Attr>>;
fn cost(k: &str) -> usize {
    256usize.saturating_add(k.len())
}
pub(super) fn valid(
    heap: &Heap,
    objects: &[BTreeMap<String, V>],
    budget: &mut usize,
) -> bool {
    heap.iter().all(|(&id, fields)| {
        !fields.is_empty()
            && fields.iter().all(|(k, a)| {
                let Some(left) = budget.checked_sub(cost(k)) else {
                    return false;
                };
                *budget = left;
                *a != NORMAL
                    && !blocked(k)
                    && objects.get(id).is_some_and(|o| o.contains_key(k))
            })
    })
}
impl State {
    pub(super) fn hide_accessor(&mut self,id:usize,key:String){self.attributes.entry(id).or_default().insert(key,Attr{enumerable:false,..NORMAL});}
    pub(super) fn attrs(&self, id: usize, k: &str) -> Attr {
        let mut a = self
            .attributes
            .get(&id)
            .and_then(|m| m.get(k))
            .copied()
            .unwrap_or(NORMAL);
        let level = self.level("object", id);
        if level >= Some(integrity::Level::Sealed) {
            a.configurable = false;
        }
        if level == Some(integrity::Level::Frozen) {
            a.writable = false;
        }
        a
    }
    pub(super) fn enumerable(&self, id: usize, k: &str) -> bool {
        self.attrs(id, k).enumerable
    }
    pub(super) fn clear_attrs(&mut self, id: usize, k: &str) {
        if let Some(m) = self.attributes.get_mut(&id) {
            m.remove(k);
            if m.is_empty() {
                self.attributes.remove(&id);
            }
        }
    }
}
fn bad(msg: &str) -> Fault {
    fault("type", msg, usize::MAX, false)
}
fn guard(k: &str) -> R<()> {
    if blocked(k) {
        Err(fault(
            "security",
            "Prototype access is forbidden",
            usize::MAX,
            false,
        ))
    } else {
        Ok(())
    }
}
fn same(a: &V, b: &V) -> bool {
    match (a, b) {
        (V::Num(x), V::Num(y)) => x.to_bits() == y.to_bits() || x.is_nan() && y.is_nan(),
        (V::Builtin(x), V::Builtin(y)) => x == y,
        _ => equal(a, b),
    }
}
fn index(k: &str) -> Option<usize> {
    k.parse::<usize>().ok().filter(|i| i.to_string() == k)
}
struct Patch {
    value: Option<V>,
    w: Option<bool>,
    e: Option<bool>,
    c: Option<bool>,
    get: Option<V>,
    set: Option<V>,
}
impl Engine {
    pub(super) async fn descriptor_field(
        &self,
        v: &V,
        key: &str,
        own: bool,
        depth: usize,
    ) -> R<Option<V>> {
        let (V::Object(id) | V::GetterRecord(id)) = v else {
            return Err(bad("Property descriptor must be a script record"));
        };
        self.step(0, depth)?;
        {
            let s = self.state.lock().unwrap();
            let Some(holder) = (if own {
                Some(*id)
            } else {
                prototype::owner(&s.prototypes, &s.objects, *id, key)
            }) else {
                return Ok(None);
            };
            if !s.getters.get(&holder).is_some_and(|g| g.contains(key)) {
                return Ok(s.objects[holder].get(key).cloned());
            }
        }
        Ok(Some(match self.own_getter(v, key)? {
            Some(f) => self.call(f, vec![v.clone()], depth + 1).await?,
            None => V::Undefined,
        }))
    }
    async fn parse_descriptor(&self, v: &V, depth: usize) -> R<Patch> {
        let field = |key| self.descriptor_field(v, key, false, depth);
        let callable = |value: Option<V>| {
            if matches!(&value, None | Some(V::Undefined | V::Function(..))) { Ok(value) }
            else { Err(bad("Accessor must be a script function or undefined")) }
        };
        let p = Patch {
            e: field("enumerable").await?.as_ref().map(V::truthy),
            c: field("configurable").await?.as_ref().map(V::truthy),
            value: field("value").await?,
            w: field("writable").await?.as_ref().map(V::truthy),
            get: callable(field("get").await?)?,
            set: callable(field("set").await?)?,
        };
        if p.get.is_some() || p.set.is_some() {
            if p.value.is_some() || p.w.is_some() {
                return Err(bad(
                    "Invalid property descriptor: cannot mix data and accessors",
                ));
            }
        }
        Ok(p)
    }
    fn define_slot(&self, id: usize, k: String, p: Patch) -> R<()> {
        guard(&k)?;
        self.step(0, 0)?;
        let mut s = self.state.lock().unwrap();
        let old = s.objects[id].get(&k).cloned();
        if old.is_none() {
            s.check_write("object", id, &k, false)?;
        }
        let accessor = s.getters.get(&id).is_some_and(|g| g.contains(&k));
        let a = if old.is_some() {
            s.attrs(id, &k)
        } else {
            LOCKED
        };
        let convert = accessor && (p.value.is_some() || p.w.is_some());
        let next = Attr {
            writable: p.w.unwrap_or(!convert && a.writable),
            enumerable: p.e.unwrap_or(a.enumerable),
            configurable: p.c.unwrap_or(a.configurable),
        };
        if old.is_some()
            && !a.configurable
            && (next.configurable
                || a.enumerable != next.enumerable
                || !a.writable
                    && (next.writable
                        || p.value
                            .as_ref()
                            .is_some_and(|v| !same(v, old.as_ref().unwrap()))))
        {
            return Err(bad("Cannot redefine non-configurable property"));
        }
        if accessor {
            if convert && !a.configurable {
                return Err(bad("Cannot redefine non-configurable property"));
            }
            for (want, write) in [(p.get, false), (p.set, true)] {
                if let Some(want) = want {
                    let current = getters::callback(old.as_ref().unwrap(), write)
                        .map(|(f, e, n)| V::Function(f.clone(), e, n))
                        .unwrap_or(V::Undefined);
                    if !same(&want, &current) {
                        return Err(bad("Cannot replace a script accessor"));
                    }
                }
            }
        } else if p.get.is_some() || p.set.is_some() {
            return Err(bad("Dynamic accessor creation is unsupported"));
        }
        if next != NORMAL {
            self.admit(&mut s, cost(&k))?;
        }
        if old.is_none() || p.value.is_some() || convert {
            self.admit(&mut s, cost(&k))?;
            let mutation =
                Mutation::Object(id, k.clone(), p.value.unwrap_or(V::Undefined));
            self.validate_mutation(&mut s, &mutation)?;
            if let Mutation::Object(_, key, value) = mutation {
                if old.is_none() && s.literal_order.contains_key(&id){self.admit(&mut s,64+key.len())?;s.literal_order.get_mut(&id).unwrap().push(key.clone());}
                s.objects[id].insert(key, value);
            }
        }
        if convert {
            s.getters.get_mut(&id).unwrap().remove(&k);
        }
        if next == NORMAL {
            s.clear_attrs(id, &k);
        } else {
            s.attributes.entry(id).or_default().insert(k, next);
        }
        Ok(())
    }
    fn describe_slot(&self, v: &V, k: &str, depth: usize) -> R<V> {
        guard(k)?;
        self.step(0, depth)?;
        let mut fields = BTreeMap::new();
        let (value,a)=match v {
            V::Builtin(base) if matches!(k, "name" | "length") && crate::members::global_arity(base).is_some() =>
                (Some(self.member(v.clone(), k.to_owned())?), Attr { configurable: true, ..LOCKED }),
            V::Builtin(base) if matches!(base.as_str(), "Math" | "Number") && crate::members::numeric_constant(base, k).is_some() =>
                (crate::members::numeric_constant(base, k).map(V::Num), LOCKED),
            V::Object(id)|V::GetterRecord(id)=>{
                let s=self.state.lock().unwrap(); let Some(slot)=s.objects[*id].get(k) else{return Ok(V::Undefined)};
                let value=if s.getters.get(id).is_some_and(|g|g.contains(k)) {
                    for (key,write) in [("get",false),("set",true)]{fields.insert(key.into(),getters::callback(slot,write).map(|(f,e,n)|V::Function(f.clone(),e,n)).unwrap_or(V::Undefined));} None
                }else{Some(slot.clone())}; (value,s.attrs(*id,k))
            }
            V::Array(id) if k == "raw" => match self.template_raw(*id)? {
                V::Undefined => return Ok(V::Undefined), raw => (Some(raw), LOCKED),
            },
            V::Array(id)=>{let s=self.state.lock().unwrap();let level=s.level("array",*id); let len=s.arrays[*id].len(); let length=k=="length";
                let val=if length{V::Num(len as f64)}else if let Some(i)=index(k).filter(|&i|i<len&&!s.hole(*id,i)){s.arrays[*id][i].clone()}else{return Ok(V::Undefined)};
                (Some(val),Attr{writable:level!=Some(integrity::Level::Frozen),enumerable:!length,configurable:!length&&level<Some(integrity::Level::Sealed)})}
            V::Str(t)=>{self.charge_steps(&mut self.state.lock().unwrap(),0,depth,t.len() as u64)?;if k=="length" {(Some(V::Num(t.encode_utf16().count() as f64)),LOCKED)}else if let Some(u)=index(k).and_then(|i|t.encode_utf16().nth(i)){(Some(self.unit_string([u].into_iter(),1)?),Attr{enumerable:true,..LOCKED})}else{return Ok(V::Undefined)}}
            V::Str16(t) => {
                if k == "length" { (Some(V::Num(t.len() as f64)), LOCKED) }
                else if let Some(&unit) = index(k).and_then(|i| t.get(i)) { (Some(self.unit_string([unit].into_iter(),1)?), Attr { enumerable:true, ..LOCKED }) }
                else { return Ok(V::Undefined); }
            }
            V::Bool(_)|V::BigInt(_)|V::Num(_) | V::IteratorSymbol | V::AsyncIteratorSymbol =>return Ok(V::Undefined),
            _=>return Err(bad("Descriptor reflection requires a script record, array or non-null primitive")),
        };
        if let Some(v) = value {
            fields.insert("value".into(), v);
            fields.insert("writable".into(), V::Bool(a.writable));
        }
        fields.insert("enumerable".into(), V::Bool(a.enumerable));
        fields.insert("configurable".into(), V::Bool(a.configurable));
        self.object(fields)
    }
    pub(super) async fn descriptor_op(
        &self,
        op: &str,
        v: V,
        args: &[V],
        depth: usize,
    ) -> R<V> {
        let second = args.get(1).unwrap_or(&V::Undefined);
        if op == "Object.getOwnPropertyDescriptor" {
            if let Some(sym)=getters::symbol(second) {
                let (V::Object(id)|V::GetterRecord(id))=v else{return Err(bad("Symbol descriptor requires a script record"))};
                let store=self.state.lock().unwrap().symbol_records.get(&id).copied();
                if let Some(h)=store{return self.describe_slot(&self.record_value(h),getters::symbol_name(sym),depth);}
                let slot={let s=self.state.lock().unwrap();(match sym {getters::Symbol::AsyncIterator=>&s.async_iterator_methods,getters::Symbol::Iterator=>&s.iterator_methods,_=>return Ok(V::Undefined)}).get(&id).copied()};
                if let Some(slot)=slot{let f=self.iterator_member(&v,false,sym)?;let a=self.state.lock().unwrap().attrs(id,"");return self.object(BTreeMap::from([("value".into(),f),("enumerable".into(),V::Bool(slot.at!=lower::ARGUMENTS_FACTORY)),("writable".into(),V::Bool(a.writable)),("configurable".into(),V::Bool(a.configurable))]));}
                return Ok(V::Undefined);
            }
            return self.describe_slot(&v, &self.text(second)?, depth);
        }
        if op == "Object.getOwnPropertyDescriptors" {
            if let V::Str(t) = &v {
                self.charge_steps(
                    &mut self.state.lock().unwrap(),
                    0,
                    depth,
                    t.len() as u64,
                )?;
                let mut out = BTreeMap::new();
                let mut len = 0;
                for unit in t.encode_utf16() {
                    self.step(0, depth)?;
                    self.reserve(128)?;
                    let value = self.unit_string([unit].into_iter(), 1)?;
                    out.insert(
                        len.to_string(),
                        self.object(BTreeMap::from([
                            ("value".into(), value),
                            ("writable".into(), V::Bool(false)),
                            ("configurable".into(), V::Bool(false)),
                            ("enumerable".into(), V::Bool(true)),
                        ]))?,
                    );
                    len += 1usize;
                }
                out.insert("length".into(), self.describe_slot(&v, "length", depth)?);
                return self.object(out);
            }
            let keys = match &v {
                V::Object(id) | V::GetterRecord(id) => {
                    self.object_snapshot(*id)?.into_keys().collect()
                }
                V::Str16(t) => {
                    self.reserve(t.len().saturating_mul(96))?;
                    (0..t.len()).map(|i| i.to_string()).chain(std::iter::once("length".into())).collect()
                }
                V::Array(id) => {
                    let mut keys = self
                        .own_key_snapshot(v.clone(), 0, depth)?
                        .iter()
                        .map(|k| self.text(k))
                        .collect::<R<Vec<_>>>()?;
                    keys.push("length".into());
                    if !matches!(self.template_raw(*id)?, V::Undefined) { keys.push("raw".into()); }
                    keys
                }
                V::Num(_) | V::Bool(_) | V::BigInt(_) | V::IteratorSymbol | V::AsyncIteratorSymbol => Vec::new(),
                _ => return Err(bad("Cannot reflect this value")),
            };
            let mut out = BTreeMap::new();
            for k in keys {
                let d = self.describe_slot(&v, &k, depth)?;
                out.insert(k, d);
            }
            return self.object(out);
        }
        let (V::Object(id) | V::GetterRecord(id)) = v else {
            return Err(bad("Property definition requires a script record"));
        };
        if op == "Object.defineProperty" {
            if let Some(sym)=getters::symbol(second){
                let store=self.state.lock().unwrap().symbol_records.get(&id).copied().ok_or_else(||bad("Symbol definition requires an existing symbol property"))?;
                let p=self.parse_descriptor(args.get(2).unwrap_or(&V::Undefined),depth).await?;
                if p.value.as_ref().is_some_and(|v|!getters::symbol_data(v)){return Err(prototype::denied());}
                if self.state.lock().unwrap().level("object",id).is_some(){return Err(bad("Cannot redefine symbol on restricted record"));}
                self.define_slot(store,getters::symbol_name(sym).into(),p)?;
                return Ok(v);
            }
            let k = self.text(second)?;
            guard(&k)?;
            self.define_slot(
                id,
                k,
                self.parse_descriptor(args.get(2).unwrap_or(&V::Undefined), depth)
                    .await?,
            )?;
        } else {
            let mut pending = Vec::new();
            match second {
                V::Object(src) | V::GetterRecord(src) => {
                    for k in self.object_snapshot(*src)?.into_keys() {
                        self.step(0, depth)?;
                        if self.state.lock().unwrap().enumerable(*src, &k) {
                            guard(&k)?;
                            if let Some(d) =
                                self.descriptor_field(second, &k, true, depth).await?
                            {
                                self.reserve(cost(&k))?;
                                pending
                                    .push((k, self.parse_descriptor(&d, depth).await?));
                            }
                        }
                    }
                }
                V::Array(src) => {
                    for (i, d) in self.array_snapshot(*src)?.iter().enumerate() {
                        self.step(0, depth)?;
                        if !self.state.lock().unwrap().hole(*src, i) {
                            self.reserve(256)?;
                            pending.push((
                                i.to_string(),
                                self.parse_descriptor(d, depth).await?,
                            ));
                        }
                    }
                }
                V::Bool(_) | V::Num(_) | V::BigInt(_) => {}
                V::Str(s) if s.is_empty() => {}
                _ => return Err(bad("Property descriptors must be a script record")),
            }
            for (k, p) in pending {
                self.define_slot(id, k, p)?;
            }
        }
        Ok(v)
    }
}