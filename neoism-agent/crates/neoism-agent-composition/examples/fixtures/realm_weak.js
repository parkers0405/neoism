const key={}, other={}, m=new WeakMap([[key,undefined]]), s=new WeakSet([other]);
let calls=0;
const hit=m.getOrInsertComputed(key,()=>++calls);
const v=m.getOrInsertComputed(other,k=>{calls++;return k;});
return [hit===undefined,v===other,calls,m.has(key),m.get(other)===v,m.getOrInsert(key,3)===undefined,
    m.set(key,v)===m,m.delete(key),!m.has(key),s.add(key)===s,s.has(other),s.delete(key),!s.has(key)];