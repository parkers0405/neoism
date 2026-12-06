# Installed-realm audit: PsychoScript 0.1.3 → SillyScript

**Start with [realm.tsv](realm.tsv) for names and [syntax-product.tsv](syntax-product.tsv) for language and product decisions.** This snapshot has 56 reachable global bindings and 908 distinct `(holder, key)` entries including those bindings, metadata properties and shared intrinsics. It is not a count of 908 functions. Reference paths are relative to the installed Rust package at revision `99de27fb572d7b54962b9660e3dbb12895e9eeda`; SillyScript paths are relative to the composition crate. The target is the inspected working tree, not a released binary. No SillyScript executable was built or exercised for this audit.

For subsequent **measured behavioral coverage** see [the data-only differential](data-differential.md). Its overlay compares both engines on the same inputs and lists still-unobserved inventory keys; it does not replace the source classifications below.

For the separate **product** rows, use the [server and SDK evidence](../../../docs/composition-product-audit.md), including the live SDK HTTP lifecycle and the clock-triggered unattended operator workflow. Those witnesses supersede the product rows' original proposed next checks for the specific cases they exercise.

The [non-byte follow-up](nonbyte-differential.md) measures the 240 residual non-byte keys separately, including native metadata reads and their own property descriptors.

## What to assign next

For computed accessor literals and ordinary function `arguments`, see the [focused runner comparison and checkpoint evidence](accessor-arguments.md). It supersedes the initial missing-syntax classification for those two surfaces.

| Work item | Evidence and acceptance check |
|---|---|
| Regression check: **Uint8Array instance methods** | `examples/fixtures/uint8_instance.js` exercises the 18 formerly missing operations. On 0.1.3 the overlapping `set` produced `01010203`; a one-byte view consumed none of `AQID`; invalid encoded input preserved complete preceding groups. `byte_codec_smoke` checks the fixture in ordinary and durable mode plus a mid-map checkpoint with a saved view and extracted methods. No inference about Buffer or wide-array receivers. |
| Regression check: **shared sync iterator helpers** | `examples/iterator_helpers_smoke.rs` compares all eleven operations, `from`, helper `next`/`return`, and a generator `finally` with 0.1.3. The trace `p1m0p2m1cr` is unchanged across two separately validated checkpoints inside the mapper. This covers saved aliases, captured source `next`, callback indices and early close, not prototype reflection or arbitrary chain depth. |
| Captured **console API** | `examples/console_smoke.rs` checks captured reference lines, caps and checkpoint state. Timers use elapsed VM steps rather than a host clock. See the crate README for rendering and state limits. |
| Regression check: **script functions** | `reference_smoke <0.1.3-runner> functions-only` compares receiver mutation, forwarded and pre-bound arguments, repeated binding, script and constructor `name`/`length`, and catchable `TypeError` for both `Function(...)` and `new Function(...)`. The durable check validates saved bound arguments and detects replay. These rows do not imply prototype reflection, native/host callable forwarding, or dynamic evaluation. |
| Address **reflection** on specific holders | Check symbol identity separately from string keys; do not infer descriptor behavior from successful member reads. |
| Regression check: **nested generator operands** | `nested_yield_smoke <0.1.3-runner>` compares ordinary and durable execution of three fixtures. `nested_yield.js` yields trace `AA!wBF!zw`; rebinding the receiver leaves the original object at 8 and the replacement at 80. `yield_positions.js` yields trace `smtt`; mutating the spread array after the pull still produces `20:ok`, and the iteration closures and captured tag return `[0,1,"10raw!"]`. `yield_position_errors.js` compares caught messages and intervening pulls for a bad method, constructor and spread. The runner also tries a missing callee/constructor binding and a non-array spread snapshot. See the syntax TSV for limits. |
| Pick up **syntax beyond happy-path fixtures** | Consult the individual decisions and witnesses in the second TSV. Private class fields and static blocks failed on the reference too; don't open parity work for them. |
| Check **product discoverability** without widening authority | Server compose metadata lists the three VM-native modules; the separately versioned bundled Tool Composition help still needs that correction. Separately exercise production session isolation, MCP structured results, job/pause controls and reauthorization after restart. |

## Reproduce without a build

From this directory, on a Unix host with Python 3 and the **existing** `examples/run` corresponding to the installed package:

```sh
pkg="$HOME/.cargo/registry/src/index.crates.io-1949cf8c6b5b557f/psychoscript-0.1.3"
runner=/tmp/neoism-psychoscript-reference-013/debug/examples/run
python3 realm.py "$pkg" "$runner" | diff -u realm.tsv -
```

The utility reads package metadata and the union of the two candidate global lists, checks the source revision, directly reads each binding in the runner, then enumerates **own string and symbol keys** on each holder and its prototype. Direct identifier reads distinguish a binding containing `undefined` from an unknown name. Each probe is a fresh program, which triggers `builtins/mod.rs::ensure_program` for its named globals. The host list omits `BigInt`; the reserved list includes unbound `globalThis`. Neither is a registry by itself. The runner path is supplied by the caller, not authenticated by the revision check. The utility writes only to stdout, does not install packages, and does not copy or link reference runtime code.

The last TSV column is a space-delimited list of keys sharing one provenance and classification; `@global` is the binding itself. `Symbol(Symbol.iterator)` denotes a symbol, not a similarly spelled string. The reference source column identifies the holder's setup family; common constructor metadata also comes from `builtins/mod.rs::ctor`, and reflected metadata can be synthesized by the object model. The report does not duplicate inherited keys, enumerate integer indices, traverse arbitrary script objects, or treat host-dependent module exports and injected response objects as universal globals. Module exports and host boundaries are in the second TSV. Syntax rows are selected compatibility surfaces, not an ECMAScript grammar.

| Realm classification | Entries | Meaning |
|---|---:|---|
| implemented | 93 | A reviewed execution path for the stated operation on supported values. Does not assert descriptor, alias, coercion, error, resource-limit or checkpoint equivalence. |
| confirmed missing | 1 | The specific global, receiver operation or helper kind is unavailable through the reviewed native resolver/table. This is source evidence, not a measured failure rate. |
| deliberate authority difference | 7 | OS entropy (`crypto` and its two methods), ambient time (`Date.now`), and the three console timer operations that use VM steps instead of a host clock. |
| requires behavioral verification | 807 | No positive or negative verdict in this audit. Includes many implemented operations; neither a name match nor an existing fixture filename is proof. Inspect the dispatch path, compare ordinary observations, then test durable resume independently. |

The classifications are curated, not automatically inferred from the target: rerun the reflection diff for registry drift and re-review the indicated SillyScript paths when they change. These totals are **not a parity score**. The highest-value comparisons measure return value, mutation, callback order/receiver, error and no replay, rather than `typeof` alone.