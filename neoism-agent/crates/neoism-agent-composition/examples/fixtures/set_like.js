const left = new Set([2, 1, 3]);
let trace = '';
const small = {
    get size() { trace += 's'; return 2; },
    get has() { trace += 'h'; return x => x === 1; },
    get keys() { trace += 'k'; return () => [1, 4, 1]; }
};
const large = {size: '3.9', excluded: 2, has(x) { trace += x; return x !== this.excluded; }, keys() { throw 'unused'; }};
const early = {get size() { trace += 'S'; /*pause*/ return 1; }, has() { return true; }, keys() {
    return {next() { trace += 'n'; return {value: 1}; }, return() { trace += 'r'; /*pause*/ return {}; }};
}};
return [Array.from(left.union(small)), Array.from(left.intersection(small)),
    Array.from(left.difference(large)), Array.from(left.symmetricDifference(small)),
    left.isSubsetOf(large), left.isSupersetOf(small), left.isDisjointFrom(early), trace];