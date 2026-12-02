let order = '';
const source = [2, 3];
function take() { order += 's'; return source; }
function tail() { order += 't'; source[0] = 99; return 4; }
class Boxed { constructor(a, b) { this.sum = a + b; } }
const many = new Array(1, ...take(), ...[], tail());
const length = new Array(...[3]).length;
const epoch = new Date(...[123]).getTime();
const box = new Boxed(...[5], 6);
const value = await new Promise(...[(resolve) => resolve(7)]);
return [many, length, epoch, box.sum, value, order];