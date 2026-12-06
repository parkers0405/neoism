use super::*;
use std::collections::BTreeSet;

pub(super) type Descriptors = BTreeMap<usize, BTreeSet<String>>;
pub(super) type Closure = (Arc<Function>, usize, usize);

#[derive(Clone,Copy,PartialEq,Eq,Serialize,Deserialize)]
pub(super) enum Symbol { Iterator, AsyncIterator, ToPrimitive, ToStringTag }
pub(super) const SYMBOLS:[Symbol;4]=[Symbol::Iterator,Symbol::AsyncIterator,Symbol::ToPrimitive,Symbol::ToStringTag];
pub(super) fn symbol(v:&V)->Option<Symbol>{Some(match v {V::IteratorSymbol=>Symbol::Iterator,V::AsyncIteratorSymbol=>Symbol::AsyncIterator,V::ToPrimitiveSymbol=>Symbol::ToPrimitive,V::ToStringTagSymbol=>Symbol::ToStringTag,_=>return None})}
pub(super) fn symbol_value(s:Symbol)->V {match s {Symbol::Iterator=>V::IteratorSymbol,Symbol::AsyncIterator=>V::AsyncIteratorSymbol,Symbol::ToPrimitive=>V::ToPrimitiveSymbol,Symbol::ToStringTag=>V::ToStringTagSymbol}}
pub(super) fn symbol_data(v:&V)->bool {(symbol(v).is_some() || matches!(v,V::Undefined|V::Null|V::Bool(_)|V::Num(_)|V::Str(_)|V::Str16(_)|V::BigInt(_)|V::Function(..))) && prototype::safe_slot(v)}
pub(super) fn symbol_name(s:Symbol)->&'static str {match s {Symbol::Iterator=>"iterator",Symbol::AsyncIterator=>"asyncIterator",Symbol::ToPrimitive=>"toPrimitive",Symbol::ToStringTag=>"toStringTag"}}
pub(super) fn symbol_store(links:&prototype::Links, stores:&BTreeMap<usize,usize>, objects:&[BTreeMap<String,V>], owner:usize, sym:Symbol)->Option<usize>{
    prototype::chain(links,owner).filter_map(|id|stores.get(&id).copied()).find(|id|objects.get(*id).is_some_and(|o|o.contains_key(symbol_name(sym))))
}

// Track typed handles even inside nested operands and jobs. Never interpret a
// similarly named key inside host JSON as a VM handle.
#[derive(Default)]
pub(super) struct Links { plain: BTreeSet<usize>, records: BTreeSet<usize>, slots: usize }
thread_local! { static LINKS: std::cell::RefCell<Option<Links>> = const { std::cell::RefCell::new(None) }; }
impl Links {
    pub(super) fn private(&self,id:usize)->bool { !self.records.contains(&id) && !self.plain.contains(&id) }
    pub(super) fn valid(&self, keys: &Descriptors, objects: &[BTreeMap<String,V>]) -> bool {
        // Every decoded SetterSlot must live directly in a marked own property,
        // never among script operands, host results, captured variables or jobs.
        let count = keys.iter().map(|(id,names)| names.iter().filter(|key| matches!(objects.get(*id).and_then(|obj| obj.get(*key)),Some(V::SetterSlot { .. }))).count()).sum::<usize>();
        if self.slots != count { return false; }
        self.records.iter().all(|id| keys.contains_key(id)) && keys.keys().all(|id| !self.plain.contains(id))
    }
}
pub(super) fn saved_setter<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Closure,D::Error> {
    let closure = Closure::deserialize(d)?;
    LINKS.with_borrow_mut(|links| if let Some(links) = links { links.slots += 1; });
    Ok(closure)
}
pub(super) fn track<T>(decode: impl FnOnce() -> T) -> (T, Links) {
    struct Restore(Option<Links>);
    impl Drop for Restore { fn drop(&mut self) { LINKS.replace(self.0.take()); } }
    let _restore = Restore(LINKS.replace(Some(Links::default())));
    (decode(), LINKS.take().expect("getter decode scope"))
}
pub(super) fn plain<'de, D: serde::Deserializer<'de>>(d: D) -> Result<usize, D::Error> {
    let id = usize::deserialize(d)?;
    LINKS.with_borrow_mut(|links| if let Some(links) = links { links.plain.insert(id); });
    Ok(id)
}
pub(super) fn record<'de, D: serde::Deserializer<'de>>(d: D) -> Result<usize, D::Error> {
    let id = usize::deserialize(d)?;
    LINKS.with_borrow_mut(|links| if let Some(links) = links { links.records.insert(id); });
    Ok(id)
}

pub(super) fn unsupported() -> Fault {
    fault("unsupported", "This operation does not support own script getters", usize::MAX, false)
}

pub(super) fn script(f: &Function) -> bool {
    !f.asynchronous && !f.generator && f.parameter_patterns.is_none() && f.params == ["this"]
}

pub(super) fn setter(f: &Function) -> bool {
    !f.asynchronous && !f.generator && f.parameter_patterns.is_none() && matches!(f.params.as_slice(), [receiver, _] if receiver == "this")
}

pub(super) fn callback(slot: &V, write: bool) -> Option<(&Arc<Function>, usize, usize)> {
    match slot {
        V::Function(f, env, n) if !write && script(f) => Some((f, *env, *n)),
        V::SetterSlot { set: (f, env, n), .. } if write && setter(f) => Some((f, *env, *n)),
        V::SetterSlot { get: Some((f, env, n)), .. } if !write && script(f) => Some((f, *env, *n)),
        _ => None,
    }
}

impl State {
    pub(super) fn ordered_symbols(&self,store:usize)->Vec<V>{
        self.literal_order.get(&store).into_iter().flatten().filter_map(|k|SYMBOLS.into_iter().find(|s|symbol_name(*s)==k).map(symbol_value)).collect()
    }
}
impl Engine {
    pub(super) fn literal_keys(&self,id:usize)->R<Vec<String>> {
        let mut s=self.state.lock().unwrap();
        let count=s.objects[id].len();
        let bytes=s.objects[id].keys().fold(128usize,|n,k|n.saturating_add(96+k.len()));
        self.charge_steps(&mut s,0,0,count as u64)?;self.admit(&mut s,bytes)?;
        let mut keys=s.literal_order.get(&id).cloned().unwrap_or_else(||s.objects[id].keys().cloned().collect());
        // Stable: canonical integer indices precede the other own string names.
        keys.sort_by_key(|k|k.parse::<u32>().ok().filter(|i|*i<u32::MAX && i.to_string()==*k).unwrap_or(u32::MAX));
        Ok(keys)
    }
    pub(super) fn record_value(&self,id:usize)->V {self.state.lock().unwrap().record_handle(id)}
    pub(super) fn symbol_holder(&self,v:&V,sym:Symbol)->Option<V>{
        let (V::Object(id)|V::GetterRecord(id))=v else{return None};
        let s=self.state.lock().unwrap();
        symbol_store(&s.prototypes,&s.symbol_records,&s.objects,*id,sym).map(|i|s.record_handle(i))
    }
    pub(super) fn keyed_getter_record(&self, mut values: std::vec::IntoIter<V>) -> R<V> {
        let invalid = || fault("checkpoint", "Invalid computed accessor operands", usize::MAX, true);
        self.reserve(values.len().saturating_mul(64))?;
        let mut entries = Vec::with_capacity(values.len()/2);
        let mut symbols = Vec::new();
        while let Some(key) = values.next() {
            if let Some(sym)=symbol(&key) {
                let v=values.next().ok_or_else(invalid)?;
                if !symbol_data(&v) {return Err(prototype::denied());}
                symbols.push((symbol_name(sym).into(),v,true));
                continue;
            }
            if matches!(key,V::Null) {
                let Some(V::Array(id)) = values.next() else { return Err(invalid()); };
                for pair in self.array_snapshot(id)? {
                    let V::Array(id)=pair else{return Err(invalid())};
                    let mut pair=self.array_snapshot(id)?.into_iter();
                    let (Some(key),Some(v),None)=(pair.next(),pair.next(),pair.next()) else{return Err(invalid())};
                    self.reserve(128)?;
                    if let Some(s)=symbol(&key){if !symbol_data(&v){return Err(prototype::denied());}symbols.push((symbol_name(s).into(),v,false));}
                    else if let V::Str(k)=key{if blocked(&k){return Err(invalid());}self.reserve(k.len())?;entries.push(((*k).clone(),v,false));}else{return Err(invalid());}
                }
                continue;
            }
            let V::Str(key) = key else { return Err(invalid()); };
            if blocked(&key) { return Err(invalid()); }
            self.reserve(key.len())?;
            entries.push(((*key).clone(), values.next().ok_or_else(invalid)?,true));
        }
        let owner=self.finish_getter_record(entries)?;
        if !symbols.is_empty(){
            let (V::Object(id)|V::GetterRecord(id))=owner else{unreachable!()};
            let (V::Object(store)|V::GetterRecord(store))=self.finish_getter_record(symbols)? else{unreachable!()};
            self.reserve(128)?;
            let mut s=self.state.lock().unwrap();
            s.symbol_records.insert(id,store);
            // Even a symbol-only accessor record is not a plain host JSON object.
            s.getters.entry(id).or_default();
            return Ok(V::GetterRecord(id));
        }
        Ok(owner)
    }
    pub(super) fn getter_record(&self, entries: impl IntoIterator<Item=(String, V)>) -> R<V> {
        self.finish_getter_record(entries.into_iter().map(|(k,v)| (k,v,true)))
    }
    fn finish_getter_record(&self, entries: impl IntoIterator<Item=(String, V, bool)>) -> R<V> {
        let mut fields = BTreeMap::new();
        let mut order = Vec::new();
        let mut keys = BTreeSet::new();
        for (key, value, declared) in entries {
            if !fields.contains_key(&key) {self.reserve(64+key.len())?;order.push(key.clone());}
            let previous = fields.remove(&key);
            let previous = if keys.remove(&key) { previous } else { None };
            let slot = if !declared { value } else { match (value, previous) {
                (V::Function(f, e, n), prev) if setter(&f) => V::SetterSlot {
                    get: match prev { Some(V::Function(f,e,n)) if script(&f) => Some((f,e,n)), Some(V::SetterSlot { get, .. }) => get, _ => None },
                    set: (f,e,n),
                },
                (V::Function(f,e,n), Some(V::SetterSlot { set, .. })) if script(&f) => V::SetterSlot { get: Some((f,e,n)), set },
                (value, _) => value,
            }};
            if declared && (callback(&slot, false).is_some() || callback(&slot, true).is_some()) {
                self.reserve(128usize.saturating_add(key.len()))?;
                keys.insert(key.clone());
            }
            fields.insert(key,slot);
        }
        let record = self.object(fields)?;
        let V::Object(id) = record else { unreachable!() };
        if !order.is_empty(){self.reserve(128)?;self.state.lock().unwrap().literal_order.insert(id,order);}
        if keys.is_empty() { return Ok(record); }
        self.state.lock().unwrap().getters.insert(id, keys);
        Ok(V::GetterRecord(id))
    }

    pub(super) fn is_accessor(&self, id: usize, key: &str) -> bool {
        let s = self.state.lock().unwrap();
        prototype::owner(&s.prototypes,&s.objects,id,key).and_then(|i| s.getters.get(&i)).is_some_and(|keys| keys.contains(key))
    }

    pub(super) fn accessor_target(&self, reference: &Reference) -> R<Option<(V, V)>> {
        Ok(match reference {
            Reference::Object(id, key) if self.is_accessor(*id, key) => Some((self.record_value(*id), self.string(key.clone())?)),
            Reference::Symbol(id,sym) => { let base=self.record_value(*id); self.symbol_holder(&base,*sym).filter(|h|matches!(h,V::GetterRecord(s) if self.is_accessor(*s,symbol_name(*sym)))).map(|_|(base,symbol_value(*sym))) },
            _ => None,
        })
    }

    pub(super) async fn read_for_write(&self, reference: &Reference, depth: usize) -> R<V> {
        let Some((receiver, key)) = self.accessor_target(reference)? else { return self.read_reference(reference); };
        let getter=if let Some(sym)=symbol(&key){self.symbol_holder(&receiver,sym).map(|h|self.own_getter(&h,symbol_name(sym))).transpose()?.flatten()}else{self.own_getter(&receiver,&self.text(&key)?)?};
        match getter {
            Some(f) => self.call(f, vec![receiver], depth).await,
            None => Ok(V::Undefined),
        }
    }

    pub(super) async fn write_result(&self, reference: Reference, value: V, depth: usize) -> R<()> {
        if let Some((setter, receiver)) = self.setter_for(&reference)? {
            self.call(setter, vec![receiver, value], depth).await?;
            Ok(())
        } else { self.put_reference(reference, value) }
    }

    pub(super) fn setter_for(&self, reference: &Reference) -> R<Option<(V,V)>> {
        if let Reference::Symbol(id,sym)=reference {
            let base=self.record_value(*id);
            let Some(V::GetterRecord(h))=self.symbol_holder(&base,*sym) else{return Ok(None)};
            return Ok(self.setter_for(&Reference::Object(h,symbol_name(*sym).into()))?.map(|(f,_)|(f,base)));
        }
        let Reference::Object(id, key) = reference else { return Ok(None); };
        let state = self.state.lock().unwrap();
        let Some(holder) = prototype::owner(&state.prototypes,&state.objects,*id,key) else { return Ok(None); };
        if !state.getters.get(&holder).is_some_and(|keys| keys.contains(key)) {
            if holder != *id { state.check_write("object",holder,key,true)?; }
            return Ok(None);
        }
        let (f,e,n) = state.objects[holder].get(key).and_then(|v| callback(v,true)).ok_or_else(|| fault("type", "Property has no setter", usize::MAX, false))?;
        Ok(Some((V::Function(f.clone(),e,n), state.record_handle(*id))))
    }

    pub(super) fn own_getter(&self, base: &V, key: &str) -> R<Option<V>> {
        let (V::GetterRecord(id) | V::Object(id)) = base else { return Ok(None); };
        if blocked(key) { return Err(fault("security", "Prototype access is forbidden", usize::MAX, false)); }
        let state = self.state.lock().unwrap();
        let invalid = || fault("checkpoint", "Invalid script getter descriptor", usize::MAX, true);
        let Some(id) = prototype::owner(&state.prototypes,&state.objects,*id,key) else { return Ok(None); };
        let object = state.objects.get(id).ok_or_else(invalid)?;
        if !state.getters.get(&id).is_some_and(|names| names.contains(key)) { return Ok(None); }
        let slot = object.get(key).ok_or_else(invalid)?;
        match callback(slot,false) {
            Some((f, env, n)) if env < state.envs.len() && n < state.function_ids => Ok(Some(V::Function(f.clone(),env,n))),
            None if matches!(slot, V::SetterSlot { get: None, .. }) => Ok(None),
            _ => Err(invalid()),
        }
    }
}