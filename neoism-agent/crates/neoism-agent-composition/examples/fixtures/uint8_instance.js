const owner = Uint8Array.of(90, 1, 2, 3, 4, 99);
const a = owner.subarray(1, -1);
a.set(a.subarray(0, 3), 1);
const overlap = a.toHex();
const same = a.copyWithin(0, 1).reverse().fill(258, -2) === a;
const order = [];
const mapped = a.map((v, i, view) => {
    order.push(i);
    if (i === 0) { view[1] = 7; }
    return v + 255;
});
const filtered = a.filter(function(v) { return v !== this.omit; }, {omit:2});
const before = a.toHex();
const walked = [];
a.forEach((v, i) => walked.push(i + v));
const predicates = [a.some(v => v === 7), a.every(v => v > 1), a.find(v => v > 2), a.findLast(v => v > 2), a.findIndex(v => v === 2), a.findLastIndex(v => v === 2)];
const sums = [a.reduce((x,v) => x*10+v), a.reduceRight((x,v) => x*10+v, 0)];
const sorted = a.sort((x,y) => y-x) === a;
const sortedHex = a.toHex();
a.sort();
const small = a.subarray(0,1);
const counts = [small.setFromHex('abXX'), small.setFromBase64('AQID'), small.setFromBase64(' _w== ', {alphabet:'base64url'}), a.setFromBase64('AQID BA', {lastChunkHandling:'stop-before-partial'})];
let errors = 0;
try { a.setFromBase64('BwgJ!'); } catch(e) { errors++; }
try { a.setFromHex('aaffxx'); } catch(e) { errors++; }
try { a.setFromHex('333'); } catch(e) { errors++; }
try { a.set([1,2],3); } catch(e) { errors++; }
const edge = Uint8Array.of(2,1);
let trace = '', badMap = false, badSort = false, badReduce = false, detached = false;
try { edge.map((v,i) => { trace += i; return 1n; }); } catch(e) { badMap = true; }
try { edge.sort((x,y) => { edge[0] = 9; throw 1; }); } catch(e) { badSort = true; }
try { new Uint8Array(0).reduce((a,b) => a+b); } catch(e) { badReduce = true; }
const reverse = edge.reverse;
try { reverse(); } catch(e) { detached = true; }
const flag = edge.reduce((a,b) => a === undefined ? b : a+b, undefined);
function* source() { yield '257'; yield -2; }
const prev = edge.toHex();
edge.set(source());
return [overlap,same,order,mapped.toHex(),filtered.toHex(),before,walked,predicates,sums,sorted,sortedHex,counts,errors,owner.toHex(),[trace,badMap,badSort,badReduce,detached,flag,prev,edge.toHex()]];