use super::*;

impl Engine {
    pub(super) async fn array_locale(&self, id: usize, args: &[V], depth: usize) -> R<V> {
        let mut out = Vec::<u16>::new();
        let forwarded = [args.first().cloned().unwrap_or(V::Undefined), args.get(1).cloned().unwrap_or(V::Undefined)];
        for i in 0.. {
            // A callback can replace later elements or change the array length.
            let Some(item) = self.state.lock().unwrap().arrays[id].get(i).cloned() else { break };
            self.checkpoint(0, depth).await?;
            if i != 0 { self.reserve(2)?; out.push(44); }
            let value = match &item {
                V::Null | V::Undefined => continue,
                V::Num(_) | V::BigInt(_) | V::Date(_) | V::Array(_) => self.method(item, "toLocaleString", forwarded.to_vec(), depth + 1).await?,
                V::Object(id) | V::GetterRecord(id) => {
                    let mut callback = self.locale_field(&item, "toLocaleString", depth).await?;
                    let absent = |key| { let s = self.state.lock().unwrap(); prototype::owner(&s.prototypes, &s.objects, *id, key).is_none() };
                    if matches!(callback, V::Undefined) && absent("toLocaleString") {
                        callback = self.locale_field(&item, "toString", depth).await?;
                        if matches!(callback, V::Undefined) && absent("toString") { self.string("[object Object]".into())? }
                        else { self.call(callback, vec![], depth + 1).await? }
                    } else if matches!(callback, V::Undefined | V::Null | V::Num(_) | V::Str(_) | V::Bool(_)) {
                        return Err(fault("type", "The called value is not a function.", usize::MAX, false));
                    } else { self.call(callback, forwarded.to_vec(), depth + 1).await? }
                }
                V::IteratorSymbol => self.string("Symbol(Symbol.iterator)".into())?,
                V::AsyncIteratorSymbol => self.string("Symbol(Symbol.asyncIterator)".into())?,
                V::RegExp(id) => self.regexp_call(*id, "toString", None, depth + 1)?,
                V::SearchParams(web_url::ParamsId::Headers(_)) => self.string("[object Headers]".into())?,
                V::Url(_) | V::SearchParams(_) | V::ByteCodec(_) => self.method(item, "toString", vec![], depth + 1).await?,
                V::ArrayBuffer(_) => self.string("[object ArrayBuffer]".into())?,
                V::Promise(_) => self.string("[object Promise]".into())?,
                V::Function(..) => self.string("[object Function]".into())?,
                V::Collection(id) => {
                    let tag = self.state.lock().unwrap().collections.locale_tag(*id);
                    self.string(tag.into())?
                }
                _ => item,
            };
            let value = self.locale_primitive(&value, false, depth).await?;
            let text = if value.units().is_some() { value } else { self.string(self.locale_text(&value, depth)?)? };
            let bound = match &text { V::Str(s) => s.len(), V::Str16(s) => s.len(), _ => unreachable!() };
            self.reserve(bound.saturating_mul(2))?;
            self.charge_steps(&mut self.state.lock().unwrap(), 0, depth, bound as u64)?;
            out.extend(text.units().unwrap());
        }
        let len = out.len();
        self.unit_string(out.into_iter(), len)
    }
}