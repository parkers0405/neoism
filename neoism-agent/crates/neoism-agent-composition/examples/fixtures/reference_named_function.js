const again = 'outside';
const f = function again(n) { return n ? n * again(n - 1) : 1; };
return [f(4), again, typeof notDeclared];