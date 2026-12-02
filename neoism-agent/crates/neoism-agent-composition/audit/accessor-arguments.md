# Accessor literals and ordinary `arguments`

`examples/fixtures/accessor_arguments.js` ran on the installed PsychoScript 0.1.3 runner, on the ordinary composition VM, and with five separately validated resumes. The `ToolHost` has an empty catalog and panics on invocation. The fixture's final trace is `gszaAgTPc` in all three runs.

* `child[key] += 3` calls the inherited getter then setter with the child as receiver: the child ends at 5 and the parent stays at 2. The descriptor exposes both callbacks without running either. The key is in the child but is not its own.
* Spread evaluates at its position in the literal. `z` runs before `a`; `a` deletes the not-yet-copied `b`. The copied data replaces the destination's earlier getter without calling a setter. On 0.1.3 all four well-known symbols are observable as own keys, **but spread copies only the iterator pair**. In particular, the two `T`/`P` getters run only when read explicitly, not during the copy. Dynamic `Symbol("k")` is rejected by the reference, so it is not a valid oracle for this syntax.
* `arguments` is an object, not an array or an alias for the parameter list. Changing `a` does not change `arguments[0]`, and changing that index does not change `a`. The arrow reads the enclosing binding. The indices enumerate; `length` and the iterator do not. The loop observes `[7,2]` despite writing `arguments[1]` during the first iteration.
* The five pauses are inside an inherited getter, its setter, a spread-source getter, a second invocation of the first getter, and the ordinary function. The smoke corrupts a symbol-store ID and requires validation to reject it. Separate negatives cover symbol reads/descriptor reflection on `tools`, spreading `tools`, and installing a capability as a symbol value.

Run one focused example (not a workspace build):

```sh
cargo run --offline --locked --jobs 1 -p neoism-agent-composition --example accessor_arguments_smoke -- /tmp/neoism-psychoscript-reference-013/debug/examples/run
```

This is literal-accessor and single-own-descriptor evidence, not general symbol-object parity. Dynamic installation of arbitrary accessor callbacks, native prototype exposure, implicit `Symbol.toPrimitive` coercion, symbol deletion, and bulk symbol descriptor operations are not established by the witness. The mixed-spread path accepts script records, not arbitrary host values. The arguments witness does not cover generators, arbitrary `length` coercions, or every consumer of an iterable.