const types = [Error, TypeError, RangeError, SyntaxError, ReferenceError, AggregateError, EvalError, URIError];
const names = types.map((T, i) => (i === 5 ? T([], 'x') : new T('x')).toString());
const inner = TypeError(42);
const list = [inner];
const outer = new AggregateError(list, 'failed', {cause: inner});
list[0] = null;
let caught = false;
try { throw outer; } catch (e) { caught = e === outer && e.errors[0] === e.cause; }
return [names, caught, Error.isError(inner), Error.isError({name: 'Error'}), Error().toString(), inner.message, inner instanceof Error, inner instanceof TypeError, inner instanceof EvalError, Object.hasOwn(outer, 'cause'), JSON.parse(JSON.stringify(outer))];