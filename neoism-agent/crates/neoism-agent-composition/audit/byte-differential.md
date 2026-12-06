# Byte-family overlay: 266/266 probed

Scope: the 266 previously unobserved `(holder,key)` entries on Buffer (94), Uint8Array (32), the five wider typed arrays (115), ArrayBuffer (8), TextEncoder (8) and TextDecoder (9). The driver checks its manifest against `realm.tsv`, rejecting unmapped, extra and duplicate keys. It does not rerun the non-byte overlay or claim general JS parity.

| Outcome | Keys | Evidence |
|---|---:|---|
| Equal on the tested observations | 246 | Includes 20 scalar metadata keys and the 12 named/symbol iterator keys described below. |
| Deliberate prototype traversal boundary | 20 | Each constructor’s `prototype` and each instance’s `constructor` probed independently. The reference returned `true` for prototype/constructor identity; SillyScript rejected the member access with `Prototype member access is forbidden`. |
| Unobserved | 0 | Counts apply only to this slice. |

`byte_diff.py` reuses the complete byte codec and Buffer operations fixtures. It compares each Buffer numeric spelling against independent read and write vectors (including raw destination bytes, view offsets, endian, big integers, float formats, and return offsets), so mutually wrong reads and writes cannot cancel out. The 32/64-bit swap probes check outside sentinel bytes and invalid-length rejection. Per-wide-type fixtures compare copy/mutation and iterator results on nonzero-offset views. Codec observations include replacement versus fatal decoding, BOM handling, short `encodeInto` destinations and bytes written. The evidence is ordinary execution, not durable replay.

**Fixed:** missing `name`/`length` data for the ten byte constructors, without exposing callable metadata or a prototype object; and explicit typed-view `a[Symbol.iterator]()` lookup. Previously `for…of` could work while direct lookup failed with `Symbol lookup requires an ordinary record`. A live view now returns `[4,9,true,"undefined"]` for first value, value after a backing-store mutation, exhaustion, and the absent async iterator. The byte implementation uses the existing budgeted `values` cursor; it introduces no host authority or checkpoint type.

**Detached receiver fix:** [`byte_iterator_receivers.js`](../examples/fixtures/byte_iterator_receivers.js) covers the six families independently. Reading `view.values` or `view[Symbol.iterator]` now yields the same builtin identity for that family, shared with a second view but not with another family. Calling either extracted function without a receiver raises a script `TypeError` with the reference message. A direct call still captures the receiver before evaluating arguments and uses the existing validated `Method(ByteCodec, "values")`. The extracted identity contains only a family name, no heap id or tool capability. This does not change extraction of unrelated native methods.

## Reproduce

From the repository root, using existing artifacts:

```sh
p=neoism-agent/crates/neoism-agent-composition
r=/tmp/neoism-psychoscript-reference-013/debug/examples/run
PYTHONDONTWRITEBYTECODE=1 python3 "$p/audit/byte_diff.py" target/debug/examples/realm_eval "$r"
```

Stdout is a row per key with the batch identifier and canonical reference result hash prefix. Only the documented prototype guards are expected divergences. `--only typed-receivers --durable-receivers` selects the 12 named/symbol keys: it compares ordinary results and a validated twelve-pause resume with the same reference result. Detached mismatches now fail by default; `--require-parity` is still accepted. The adapter's negative checkpoint check redirects the pending direct `values` receiver to an existing encoder and requires validation to fail at every pause.

Verification was staged, not a second full pass. The first artifact (`realm_eval` SHA-256 `7ee1739d6b8b9412f3a0f8557e09a2eacf650e998d22a427cbee681184faf2b0`) measured the 20 prototype denials and pre-fix metadata diagnostics. Direct symbol invocation was isolated from working `for…of` iteration. A single-job build of **only** `--example realm_eval` produced artifact `eeddc71ec1ab32435e2f6681fdb3a93d6f9cba8d6ef533fdf88152f70e716a30`. Only the 20 metadata keys and six direct iterator keys were rerun on it, all matching. The detached fixture on that artifact exposed the identity/receiver discrepancy.

After the extraction fix, the focused `--only typed-receivers --durable-receivers` run reused shared adapter `2bccd2028592c04ae42252719df49bb67253c896a05ed1b287f487ece19bc791` and installed PsychoScript 0.1.3 runner `87bccd5a3dde436e2da452eff910ca6d1031d11208868e380ad1a5108dc3c23f`. It reported **12 equal**, canonical reference hash prefix `7449a7cedbf03172`; ordinary execution and twelve validated checkpoint resumes produced the same JSON. Each of the twelve incompatible-receiver substitutions was rejected. No other byte batches, Cargo tests or workspace build were run for this fix.