# Residual non-byte realm observations

`nonbyte_diff.py` exercises the exact 240 `(holder, key)` pairs left by the original data overlay after excluding the nine byte-related holders and their prototypes. This includes `atob`/`btoa` (the original count did not exclude those global functions), but not the two previously measured Boolean methods. Each generated fixture runs unmodified in two fresh processes: the installed PsychoScript 0.1.3 runner and SillyScript's ordinary, empty-catalog `realm_eval`. No nested yield, tool access, module load or durable replay is involved.

The [keyed overlay](nonbyte-overlay.tsv) records both observations, not just a coverage flag. Constructor and function metadata probes compare direct reads **and** the own descriptor's value, writable, enumerable and configurable flags. The number-constant probes convert values to strings before transport so NaN, infinities and the smallest subnormal remain distinguishable. `Math.random` compares only membership in `[0,1)`, not sequences or entropy. `require` is inspected, not invoked. Iterator receivers matter: `[2].values().next` is the reference `Iterator.prototype.next`; `Iterator.from([2]).next` is a different function.

Of the 240 probes, **160 match and 80 hit the native-prototype authority boundary**. The previous record/symbol pass had 155 matches; the remaining five now match on new runs.

All eleven former differences now match: six default record methods, sync and async iterator self-return, the `Symbol.toPrimitive` and `Symbol.toStringTag` values, and invocation of a symbol's `[Symbol.toPrimitive]`. The [focused fixture](../examples/fixtures/realm_record_symbol_surface.js) also checks explicit null-prototype chains, nonenumerable and shadowed properties, script `toString` receiver binding, cursor position after a self-return, and the distinction between a symbol key and a string with the same spelling. Method defaults are not installed as own fields or exposed through a native prototype handle. New snapshots distinguish `Object.create(null)` from `{}`; older snapshots did not retain that distinction.

* **Authority:** `constructor` and native `prototype` traversal remain forbidden. SillyScript supports `Object.create` and `getPrototypeOf` on explicit record edges; it does not expose a writable native prototype graph. A rejection on a path to a property does not prove that all instance behavior behind that path is absent.
* **Explicit reasons:** both generator kinds yield the injected number from `catch`; catching `Promise.reject(7)` returns `7`, the rejection callback adds one to `4`, and the rejected settlement has `reason: 4` without a `value` property. Run `cargo run --offline --locked -j1 -p neoism-agent-composition --example rejection_revision_smoke` for the legacy/new checkpoint distinction and host/fatal boundaries.
* **Data-only implementation:** known globals now expose measured `name` and `length` values and single-slot own descriptors. `Number.parseInt`/`parseInt` and `Number.parseFloat`/`parseFloat` use the actual underlying function names. Math and Number constants expose locked own data descriptors. This does not enable general native descriptor enumeration, mutation, extraction of other callables, or dynamic construction. Explicit `String` conversion of iterator symbols does not enable implicit key coercion. `NaN` and `Infinity` can be read in script without admitting non-finite JSON payloads.

To reproduce from the repository root, reuse the existing ordinary VM and reference runner:

```sh
p=neoism-agent/crates/neoism-agent-composition
python3 -B "$p/audit/nonbyte_diff.py" target/debug/examples/realm_eval /tmp/neoism-psychoscript-reference-013/debug/examples/run --check
python3 -B "$p/audit/nonbyte_diff.py" target/debug/examples/realm_eval /tmp/neoism-psychoscript-reference-013/debug/examples/run --focused --check
```

`--check` compares the complete overlay, including every diagnostic, to the reviewed TSV. Without it the script reports fresh observations. A missing binary, reference failure, malformed output or timeout is not counted as an observation. This is a separate overlay; do not add its counts to a newer data overlay without joining by key.