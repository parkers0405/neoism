// Lowered once as trusted evaluator code, not concatenated with user source. Pulls,
// getters, callbacks and closes use ordinary resumable script activations.
(function(arg, ...rest) {
    let source = receiver;
    if (op === 'from') {
        if (alreadyIterator(arg)) return arg;
        if (typeof arg === 'string') {
            let pos = 0;
            source = {next: () => {
                if (pos >= arg.length) return {done: true};
                const start = pos;
                pos += arg.codePointAt(pos) > 65535 ? 2 : 1;
                return {value: arg.slice(start, pos), done: false};
            }};
        } else source = openNative(arg);
        if (source === undefined) source = hasFactory(arg) ? arg[Symbol.iterator]() : arg;
    }
    const pull = bindReceiver(source.next, source);
    const end = () => ({value: undefined, done: true});
    const close = () => {
        if (noReturn(source)) return;
        const finish = bindReceiver(source.return, source);
        if (finish !== null && finish !== undefined) {
            const result = finish();
            if (result === null || typeof result !== 'object') throw new TypeError('Invalid iterator close result');
        }
    };
    let index = 0;
    let count = 0;
    if (op === 'take' || op === 'drop') {
        count = Math.trunc(Number(arg));
        if (!(count >= 0)) throw new RangeError('Expected a non-negative count');
    } else if (op !== 'toArray' && op !== 'from' && typeof arg !== 'function') {
        throw new TypeError('Expected iterator callback');
    }
    if (op === 'from' || op === 'take' || op === 'drop' || op === 'map' || op === 'filter' || op === 'flatMap') {
        let done = false;
        let running = false;
        let inner;
        function finish() {
            if (running) throw new TypeError('Iterator helper is already running');
            if (!done) {
                done = true;
                try { if (inner !== undefined && !noReturn(inner)) inner.return(); } finally { close(); }
            }
            return end();
        }
        return {
            [Symbol.iterator]() { return this; },
            return: finish,
            next: () => {
                if (running) throw new TypeError('Iterator helper is already running');
                if (done) return end();
                running = true;
                try {
                    while (true) {
                        if (inner !== undefined) {
                            let part;
                            try { part = inner.next(); }
                            catch (e) { try { close(); } catch (_) {} throw e; }
                            if (!part.done) return part;
                            inner = undefined;
                        }
                        if (op === 'take' && count === 0) { done = true; close(); return end(); }
                        const step = pull();
                        if (step === null || typeof step !== 'object') throw new TypeError('Invalid iterator result');
                        if (step.done) { done = true; return end(); }
                        const item = step.value;
                        if (op === 'take') count--;
                        if (op === 'drop' && count > 0) { count--; continue; }
                        if (op === 'map' || op === 'filter' || op === 'flatMap') {
                            try {
                                const mapped = arg(item, index++);
                                if (op === 'map') return {value: mapped, done: false};
                                if (op === 'filter' && !mapped) continue;
                                if (op === 'flatMap') {
                                    if (typeof mapped === 'string') throw new TypeError('Invalid flatMap iterable');
                                    inner = Iterator.from(mapped);
                                    continue;
                                }
                            } catch (e) { try { close(); } catch (_) {} throw e; }
                        }
                        return {value: item, done: false};
                    }
                } catch (e) { done = true; throw e; } finally { running = false; }
            }
        };
    }
    const out = [];
    let acc = rest[0];
    let seeded = rest.length > 0;
    while (true) {
        const step = pull();
        if (step === null || typeof step !== 'object') throw new TypeError('Invalid iterator result');
        if (step.done) break;
        const value = step.value;
        let stop = false;
        try {
            if (op === 'toArray') out.push(value);
            else if (op === 'reduce') { acc = seeded ? arg(acc, value, index) : value; seeded = true; }
            else {
                const test = arg(value, index);
                stop = op === 'every' ? !test : (op === 'some' || op === 'find') && test;
            }
        } catch (e) { try { close(); } catch (_) {} throw e; }
        if (stop) { close(); return op === 'find' ? value : op === 'some'; }
        index++;
    }
    if (op === 'reduce' && !seeded) throw new TypeError('Empty iterator with no initial value');
    if (op === 'reduce') return acc;
    if (op === 'toArray') return out;
    if (op === 'some' || op === 'every') return op === 'every';
});