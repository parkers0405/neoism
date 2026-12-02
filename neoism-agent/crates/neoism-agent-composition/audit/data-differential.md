# Data-only behavioral overlay

The handoff said 817 unknown; the `realm.tsv` actually measured has 807 of 908 rows (after expanding grouped keys). Of those 807, **299 have matching observations, two have confirmed discrepancies, and 506 were not measured**. Do not subtract 301 from 817 or add these counts to the curated classifications. `data_diff.py --remaining` joins each individual result back to its exact `(holder, key)` and emits the entire outstanding list. A match is for the specified input and receiver, not global or durable parity.

The driver executes the same bytes separately in a fresh ordinary SillyScript VM with no tools and in the installed PsychoScript 0.1.3 `examples/run`. `data-fixtures.tsv` maps reviewed observations to keys, not tokens found in source. Generated batches additionally probe finite Math results (rounded to six decimal places) and sequences of local and UTC date mutations (both setter return and resulting ISO instant). Reference runner failure, target failure, and unequal JSON are not passes. Object member order is ignored, array order and JSON types are not. Fixtures encode observations unsuitable for transport, such as signed zero, as comparisons within the script. No callbacks are resumed across checkpoints by this driver.

Examples: `realm_collections.js` checks callback receiver identity, hit versus miss counts, insertion order, set-algebra results and post-clear sizes. `reference_sparse_arrays.js` exposes hole visitation and mutations during callbacks. `url_smoke.js` exposes a live params cursor after URL replacement. The driver reads the fixtures at execution time: a previously built `url_smoke` example on this machine embedded an older return object without the `changed` field and would have reported a false discrepancy.

## Differences

* `Boolean.prototype.toString` and `valueOf`: `true.toString()` returns `"true"` on the reference and `false.valueOf()` returns `false`. Both are `unsupported` in the measured VM's static preflight. These are data-only gaps, not authority limits. The driver reproduces each independently, detects unexpected diagnostics, and will credit matching results automatically after a fix. `boolean-receiver.patch` is an **unapplied** candidate for the shared member table, preflight, and dispatch. `git apply --check` passed; it has not been compiled or runtime-verified. Coordinate with the shared-file owners before applying, then rerun with `--require-parity` on a newly linked VM.
* Local Date methods: at timestamp zero under `TZ=America/New_York`, `[getTimezoneOffset(),getHours()]` is `[300,19]` on the reference and `[0,0]` on SillyScript; both return `1970-01-01T00:00:00.000Z`. The driver requires this witness and compares the broader calendar fixtures under `TZ=UTC`. This is the documented fixed-UTC authority boundary, not a reason to read host zone data. `Date` matches in the overlay mean **explicit input, shared zone only**.
* Unsafe integer literals are independently rejected at preflight. `Number.isSafeInteger(2**53)` observes the predicate without trying to return the unsafe integer across the JSON boundary. No claim of equivalent source admission or JSON transport.

## Reproduction

From the repository root, using the cached artifact identities on the measurement host (no Cargo/build of any dependency):

```sh
p=neoism-agent/crates/neoism-agent-composition
d=/tmp/neoism-class-check/debug/deps
r=/tmp/neoism-psychoscript-reference-013/debug/examples/run
rustc --edition=2021 "$p/examples/realm_eval.rs" -L dependency="$d" \
  --extern neoism_agent_composition="$d/libneoism_agent_composition-5e263b07362565c3.rlib" \
  --extern futures="$d/libfutures-a8e85aaa57ad981f.rlib" \
  --extern serde_json="$d/libserde_json-94ffb89fbb9f0984.rlib" \
  --extern tokio="$d/libtokio-1f0adffbb82b65f5.rlib" -o /tmp/realm-eval
python3 "$p/audit/data_diff.py" /tmp/realm-eval "$r" --remaining
```

Elsewhere, supply the matching binaries explicitly; if the cached rlibs are unavailable, coordinate a targeted build of the `realm_eval` example rather than starting another target build. On this host: rustc 1.92.0, composition rlib SHA-256 `94f2ff3f45c9d3483b89459c69fc0c06d6d55271eed9f3e5a33f1274c2caead5`, reference runner `87bccd5a3dde436e2da452eff910ca6d1031d11208868e380ad1a5108dc3c23f`. Two consecutive `--remaining` stdout streams had SHA-256 `7255e4cdbdc3b95671a9ca13f1fd59ed975776648dea9797d72a5128336e6095`, with zero unexpected batch failures. Default exit success allows the two explicitly diagnosed gaps; `--require-parity` does not.

Of the 506 unobserved entries, 94 are on Buffer, 32 on Uint8Array, 115 across the other five typed-array families, and 25 on ArrayBuffer/TextEncoder/TextDecoder. The remaining 240 include constructor/prototype metadata, descriptors, symbols, Promise/generator surfaces, constants and host bindings. None of those counts implies the operation is absent. Inspect the outstanding keys before assigning the next batch; the inventory includes non-callables as well as functions.