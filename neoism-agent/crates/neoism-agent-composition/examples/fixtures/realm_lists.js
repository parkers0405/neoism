const a = [4,1,2,1], calls = [];
a.forEach((v,i) => calls.push(i+':'+v));
const scans = [a.every(v => v>1),a.some(v => v>3),a.filter(v => v%2),a.findIndex(v => v<2),
    a.findLast(v => v%2===0),a.findLastIndex(v => v%2===0),a.reduce((v,n,i) => v+n*i,0),a.flatMap(v => [v,-v])];
const copies = [a.toSorted(), a.toSpliced(1,2,9), a.with(-2,8), a.at(-2),
    Array.from(a.entries()),Array.from(a.keys()),Array.from(a.values()),Array.from(a)];
const popped = a.pop(); const same = a.fill(9,1,-1) === a;
return [calls,scans,copies,popped,same,a];