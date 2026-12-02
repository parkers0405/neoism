// Private frame: never call a value obtained from a record before checking it.
(function(left, other, op) {
    const size = Math.trunc(Number(other.size));
    if (size !== size) throw new TypeError('Invalid Set-like size');
    if (size < 0) throw new RangeError('Negative Set-like size');
    const hasMethod = other.has;
    const keysMethod = other.keys;
    const has = callback(hasMethod, other);
    const keys = callback(keysMethod, other);

    const own = left.size;
    const subset = op === 'isSubsetOf';
    const superset = op === 'isSupersetOf';
    const disjoint = op === 'isDisjointFrom';
    if ((subset && own > size) || (superset && own < size)) return false;
    let out = true;
    if (op === 'intersection') out = new Set();
    else if (!subset && !superset && !disjoint) out = new Set(left);

    if (subset || (own <= size && (disjoint || op === 'intersection' || op === 'difference'))) {
        const walk = op === 'difference' ? out : left;
        for (const value of walk) {
            const found = has(value);
            if (subset && !found || disjoint && found) return false;
            if (found && op === 'difference') out.delete(value);
            if (found && op === 'intersection') out.add(value);
        }
        return out;
    }

    const it = iterator(keys());
    const builtin = native(it);
    const next = builtin ? undefined : callback(it.next, it);
    while (true) {
        const step = builtin ? it.next() : next();
        if (step === null || typeof step !== 'object') throw new TypeError('Invalid iterator result');
        if (step.done) return out;
        const key = step.value;
        const found = left.has(key);
        if ((disjoint && found) || (superset && !found)) {
            if (!noReturn(it)) {
                if (builtin) it.return();
                else {
                    const close = it.return;
                    if (close !== null && close !== undefined) {
                        const finish = callback(close, it);
                        const end = finish();
                        if (end === null || typeof end !== 'object') throw new TypeError('Invalid iterator close result');
                    }
                }
            }
            return false;
        }
        if (op === 'union' || (op === 'intersection' && found) || (op === 'symmetricDifference' && !found)) out.add(key);
        else if (op === 'difference' || op === 'symmetricDifference') out.delete(key);
    }
});