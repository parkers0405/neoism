const obj = { n: 1 };
function add(a, b, c = 0) { this.n += a + b + c; return this.n; }
const arrow = (x, ...rest) => x + rest.length;
const g = add.bind(obj, 2);
const h = g.bind({n: 1000}, 3);
const out = [add.name, add.length, arrow.name, arrow.length, g.name, g.length, h.name, h.length,
    add.call(obj, 1, 2), add.apply(obj, [3, 4]), g(5), h.call(null, 4), add.apply(obj, {get length(){return 2;}, 0: 1, 1: 2}), obj.n];
out.push(Function.name, Function.length);
try { Function('return 1'); } catch (e) { out.push(e.name, e.message); }
try { new Function('return 2'); } catch (e) { out.push(e.name, e.message); }
const detached = add.call;
try { detached(null); } catch (e) { out.push(e.name); }
function factory() { return () => this.n; }
out.push(factory.call(obj).bind({n:0})());
return out;