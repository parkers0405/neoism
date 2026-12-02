const o = {};
const alias = Object.defineProperties(o, {get a(){return {get value(){return 1;}};}, b:{value:2,writable:true,enumerable:true,configurable:true}});
let calls = 0;
const g = {get x(){ calls++; return 3; }};
const desc = Object.getOwnPropertyDescriptor(g,'x');
let denied = 0;
try { Object.defineProperties(o,{c:{value:3},d:{get:1}}); } catch(e){ denied++; }
Object.preventExtensions(o);
Object.defineProperty(o,'b',{configurable:false,writable:false});
// restart here
try { alias.a=5; } catch(e){ denied++; }
try { Object.defineProperty(o,'a',{value:4}); } catch(e){ denied++; }
Object.defineProperty(o,'a',{value:1});
return [alias===o, Object.getOwnPropertyDescriptors(o), Object.keys(o), Object.isFrozen(o), Object.isSealed(o), JSON.stringify(o), denied, typeof desc.get, calls, Object.getOwnPropertyDescriptor('hi','length'), Object.getOwnPropertyDescriptor([,2],'0')===undefined];