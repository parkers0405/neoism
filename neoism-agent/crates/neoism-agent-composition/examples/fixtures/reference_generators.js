const readers = [];
async function* counted() {
  for (let i = 0; i < 5; i += await Promise.resolve(1)) {
    readers.push(() => i);
    if (i === 0) continue;
    yield i;
    if (i === 2) break;
  }
}
const countedValues = [];
for await (const value of counted()) countedValues.push(value);
const asyncFor = [countedValues, readers.map(read => read())];
function* promiseItems(p) { yield p; yield 2; return 99; }
function* brokenItems() { yield 1; throw 'broken'; }
const aggregate = [await Promise.all(promiseItems(Promise.resolve(3))),
  await Promise.all(brokenItems()).then(() => false, () => true)];
function* entryRows() { yield ['key', 1]; yield ['key', 2]; yield ['other', 3]; }
let unexpectedEntryPulls = 0;
function* badEntryRows() { yield 1; unexpectedEntryPulls++; yield ['later', 4]; }
const badEntries = badEntryRows();
let entryError = false;
try { Object.fromEntries(badEntries); } catch (error) { entryError = true; }
const generatedEntries = [Object.fromEntries(entryRows()), entryError, badEntries.next().done, unexpectedEntryPulls];
let mappingPulls = 0;
function* mappingRows() { mappingPulls++; yield 5; mappingPulls++; yield 6; }
const generatorArray = [Array.from(mappingRows(), (value, index) => [value, index, mappingPulls]), Array.from(mappingRows())];
const items = [10, 2, 1];
const returned = items.sort();
const failed = [3, 1, 2];
let sortError = false;
try { failed.sort(() => { throw 'stop'; }); } catch (error) { sortError = true; }
const arraySort = [returned === items, items, sortError, failed];
return {asyncFor, aggregate, generatedEntries, generatorArray, arraySort};