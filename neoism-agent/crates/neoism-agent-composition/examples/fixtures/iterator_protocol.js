let log = '';
function tick(k) { log += k; return 0; /*pause*/ }
const source = { n: 3, [Symbol.iterator]() {
    tick(this.n === 3 ? 'o' : '?');
    const methods = { next() {
        tick('n'); this.n++;
        const n = this.n;
        return { get done() { tick('d'); return false; }, get value() { tick('v'); return n; } };
    }, return() { tick(this.n === 5 || this.n === 4 ? 'r' : '?'); throw this.n; } };
    return { n: this.n, get next() { tick('N'); return methods.next; }, get return() { tick('R'); return methods.return; } };
} };
for (const unused of { [Symbol.iterator]() { return { next() { return { done: 1, get value() { throw 'read after done'; } }; }, return() { throw 'closed after done'; } }; } }) { throw 'unexpected item'; }
function consume() {
    let sum = 0;
    for (const x of source) { sum += x; if (x === 5) throw sum; }
}
let bodyError = 0;
try { consume(); } catch (e) { bodyError = typeof e === 'number' ? e : e.value; }
try { for (const x of source) { break; } } catch (e) { return [log, bodyError, typeof e === 'number' ? e : e.value]; }