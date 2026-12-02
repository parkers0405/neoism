let calls = 0;
const repeated = {then: resolve => { calls++; resolve(calls); }};
const {promise: pending, resolve: feed} = Promise.withResolvers();
const reverse = await Promise.all([
    {then: resolve => resolve(pending)},
    {then: resolve => { resolve('second'); feed('first'); }},
]);
const ordered = await Promise.all([repeated, repeated]);
const mixed = await Promise.allSettled([
    {then: (resolve, reject) => { reject('first'); resolve('late'); }},
    {then: resolve => resolve(3)},
    {then: () => { throw 'third'; }},
]);
const any = await Promise.any([{then: (resolve, reject) => reject('skip')}, {then: resolve => resolve(4)}]);
const race = await Promise.race([{then: () => {}}, {then: resolve => resolve(5)}]);
let failed = false;
const blocked = {then: () => {}};
const many = [];
for (let i = 0; i < 40; i++) { many.push(blocked); }
many.push({then: (resolve, reject) => reject('fail fast')});
try { await Promise.all(many); } catch (e) { failed = true; }
return [reverse, ordered, calls, mixed[0].status, mixed[1].value, mixed[2].status, any, race, failed];