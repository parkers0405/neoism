let pulls = 0, maps = 0;
const input = {then: resolve => { pulls++; /* PAUSE */ resolve(7); }};
function* source() { yield input; }
const result = await Array.fromAsync(source(), value => ({then: resolve => {
    maps++; /* PAUSE */ resolve(value + 2);
}}));
const order = [];
const copied = await Array.fromAsync({length: 2, 0: {then: resolve => {
    order.push('input'); resolve(3);
}}, 1: 4}, (value, index) => {
    order.push(index);
    return value * 2;
});
return [result, pulls, maps, copied, order];