let trace = '';
function mark(k) { trace += k; return 0; /*pause*/ }
function later(k, value) { return { then(resolve) { mark(k); resolve(value); } }; }
const dual = {
    [Symbol.iterator]() { throw 'wrong factory'; },
    [Symbol.asyncIterator]() {
        mark('A');
        return { next() { mark('N'); return later('n', { done: false, value: later('v', 5) }); },
            return() { mark('R'); return { then(resolve, reject) { mark('r'); reject(7); } }; } };
    }
};
let types = '';
let errors = [];
try { for await (const x of dual) { types += typeof x; break; } } catch (e) { errors.push(typeof e === 'number' ? e : e.value); }
try { for await (const x of dual) { throw 9; } } catch (e) { errors.push(typeof e === 'number' ? e : e.value); }
const sync = { [Symbol.iterator]() { mark('S'); return { next() { return { value: later('s', 4) }; }, return() { mark('C'); return { value: later('c', 0) }; } }; } };
for await (const x of sync) { types += x; break; }
return [trace, types, errors, typeof Symbol.asyncIterator, Symbol.iterator === Symbol.asyncIterator];