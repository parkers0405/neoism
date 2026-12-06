const legacy = new Buffer('!abcdef?'), work = legacy.slice(1,-1);
const moved = work.copy(work,1,0,4), sameFill = work.fill(work.subarray(0,2),2,6) === work;
const partial = work.write('éX',1,1), written = work.write('4142',1,2,'hex');
const snapshotBytes = Buffer.copyBytesFrom(work,1,2);
const rawTarget = new ArrayBuffer(2), copiedRaw = snapshotBytes.copy(rawTarget);
const swapped = work.swap16() === work;
const numeric = Buffer.alloc(10, 255), io = numeric.subarray(1,9);
const signedEnd = io.writeIntBE(-258,1,3), signed = io.readIntBE(1,3), endianHex = io.toHex();
let passedIO = 0;
for (const tail of ['UInt8','Uint8','Int8','UInt16LE','Uint16LE','UInt16BE','Uint16BE','Int16LE','Int16BE',
    'UInt32LE','Uint32LE','UInt32BE','Uint32BE','Int32LE','Int32BE','FloatLE','FloatBE','DoubleLE','DoubleBE',
    'UIntLE','UintLE','UIntBE','UintBE','IntLE','IntBE','BigInt64LE','BigInt64BE','BigUInt64LE','BigUint64LE','BigUInt64BE','BigUint64BE']) {
    const v = tail.startsWith('BigInt') ? -9223372036854775808n : tail.startsWith('Big') ? 18446744073709551615n :
        tail.startsWith('Float') || tail.startsWith('Double') ? -2.5 : tail.startsWith('Int') ? -7 : 231;
    io['write'+tail](v,0,6);
    if (io['read'+tail](0,6) === v) passedIO++;
}
const bulk = [moved,sameFill,partial,written,snapshotBytes.toString(),swapped,legacy.toString(),work.indexOf('aa'),
        work.lastIndexOf(97),work.includes('4261','hex'),work.lastIndexOf('',-99),work.compare(snapshotBytes,0,1,0,1),
        Buffer.compare(Buffer('b'),Buffer('a')),Buffer.concat([snapshotBytes,work.slice(0,1)],5).toHex(), Buffer.poolSize];
const numericResults = [signedEnd,signed,endianHex,passedIO,numeric[0],numeric[9]];
const legacyInputs = [Buffer.from(snapshotBytes.toJSON()).toHex(), Buffer({length:3,1:'7'}).toHex(),
        Buffer.isBuffer(Buffer.fromHex('ab')),Buffer.fromBase64('YQ==').toString(),copiedRaw,new Uint8Array(rawTarget).toHex(),
        Buffer.isBuffer(snapshotBytes.toReversed())];
return {bulk, numeric: numericResults, legacyInputs};