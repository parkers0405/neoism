const trace = [];
async function* g() { trace.push('start'); yield 1; trace.push('late'); yield 2; }
const it = g(), a = it.next(), b = it.return(Promise.resolve(7)), c = it.next();
const fault = { code: 42 }, d = it.throw(fault), e = it.return(Promise.resolve(8));
let thrown = false;
try { await d; } catch (error) { thrown = error === fault || error.value === fault; }
const unopened = g();
let rejected = false;
try { await unopened.return(Promise.reject('rejected')); }
catch (error) { rejected = error === 'rejected' || error.value === 'rejected'; }
const fresh = g();
let freshThrow = false;
try { await fresh.throw('fresh'); }
catch (error) { freshThrow = error === 'fresh' || error.value === 'fresh'; }
const stopped = g();
await stopped.next();
let stoppedThrow = false;
try { await stopped.throw('stopped'); }
catch (error) { stoppedThrow = error === 'stopped' || error.value === 'stopped'; }
return [await a, await b, (await c).done, thrown, await e, rejected, (await unopened.next()).done,
        freshThrow, (await fresh.next()).done, stoppedThrow, (await stopped.next()).done, trace];