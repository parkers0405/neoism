# Cooperative detached MCP admission smoke

From the repository root, run `cargo run --locked -j 1 --manifest-path neoism-agent/crates/neoism-agent-server/tools/detached-admission-smoke/Cargo.toml`. This isolated package uses its own lockfile and target directory. It does not build or link the server library, open its database, or run the Cargo test harness.

The executable runs the shared cooperative fixture against the production credential-free client. The fixture binds to IPv4 loopback and directly uses the private negotiation entry point to avoid provisioning a test TLS certificate; the public preparation path still requires HTTPS. Cases cover missing capability, wrong identity or revision, all five binding fields changing after negotiation, capability withdrawal, and an unusable reply after the effect. The fixture observes request methods and effects to check for fallback or replay. This is not a production provider or a checkpoint claim.

Admission v2 also checks reattachment in a fresh MCP session: the opaque handle retrieves the original completed operation only at the same reviewed endpoint and binding. Unknown handles, revoked authority, and a handle scoped to a different binding fail without submitting new work. The v2 receipt alone is in-memory only; a lost submission reply does not produce a handle.

## Opt-in persistent fixture (Unix, Python 3)

From this directory, run:

```sh
cargo run --locked -j1 --target-dir target --manifest-path Cargo.toml
python3 persistent_smoke.py target/debug/neoism-detached-admission-smoke
```

This second smoke starts separate client and loopback provider processes in a private temporary directory. In addition to v2 negotiation, the client requires the fixture-only `io.neoism.fixture-intent.v1/describe` handshake. Before the single submit POST it exclusively creates and syncs a private file containing a random 256-bit identity, exact endpoint and reviewed binding, then syncs the parent directory. A torn or already-present intent is not permission to submit again. The provider's only effect is inserting the completed operation and receipt in one SQLite transaction. It exits immediately after commit without responding. A new client and provider at the same endpoint recover the receipt via read-only lookup and exercise v2 reattachment. The checks also cover a v2-only provider, an existing intent, an unknown identity and a revoked authority; the method log and database must show exactly one submission and one effect.

Neither the fixture extension nor its file format is registered with the server. The binding and policy here are independently fixed test values, not a live session authority check. This smoke does not claim or resume a composition checkpoint. Production would need a reviewed provider implementing fenced durable submission/lookup; external effects need their own transactional or idempotent handling. A lookup miss is not evidence that replay is safe.

## Server store boundary (separate SQL smoke)

`python3 store_smoke.py` exercises the SQL constants used by `state/reviewed_intents.rs` in a file-backed SQLite database, without building the agent. The private server methods require captured local `PreparedRemote` authority, an unassociated local session, current stored and turn grants, and a running fresh interactive prompt. Saving a new empty-catalog checkpoint validates it and persists its reviewed scope without any provider request. Association first reads the matching pending checkpoint, validates it, checks the cooperative protocol and rechecks local authority. One conditional `UPDATE` commits the 32-byte identity. The four-row retention budget is shared with other checkpoint modes; session deletion removes associations. No public save, resume, or dispatch route uses these methods, and no legacy row is converted.

`Prepared::recover` reads and validates the fenced row before network contact. A matching pending row is unsent **as of that read**. An associated row may or may not have been delivered. Only that row can enter fresh v2 negotiation plus the explicit fixture lookup handshake. The server rechecks the row and local authority before sending the key and before returning the result. A failed observation remains uncertain, never permission to submit. A denied initial local read is an error, not an unsent result.

`combined_smoke.py SMOKE_BINARY SNAPSHOT_FIXTURE_BINARY` joins the SQL race with the actual Rust lookup transport. `snapshot_fixture.rs` is a standalone binary using `neoism-agent-composition`, `serde_json` and `tokio`; it can link against matching cached rlibs. It suspends a no-tool program, validates the snapshot, and validates the bytes read back from SQLite. The fixture owner models the first submission, deliberately loses the response, and restarts the provider. Recovery observes the original result, then fails after revocation. The harness uses Python SQLite, independently fixed fixture scope and loopback HTTP, not a running `AppState`, live Rust grant capture or a Turso-backed HTTPS deployment.

## Rust SessionStore integration example

From the repository root (Python 3 and OpenSSL with `req -addext` required):

```sh
CARGO_PROFILE_DEV_DEBUG=0 CARGO_PROFILE_DEV_INCREMENTAL=false cargo run --offline --locked -j1 --config 'profile.dev.package."*".opt-level=0' --config 'profile.dev.package.sqlx-macros.debug=1' --config 'profile.dev.opt-level=0' --target-dir /tmp/neoism-reviewed-store-integration --manifest-path neoism-agent/crates/neoism-agent-server/Cargo.toml --features reviewed-store-smoke --example reviewed_store_smoke
```

This builds the example and its library dependencies, not the agent CLI or a test harness. It drives `Authority::capture`/`prepare`, `save_reviewed`, `associate_reviewed` and `recover` against a temporary application database. The fixture operator provisions the captured review out of band, before any provider HTTP request. A successful claim gives only its winner a first-submission token. The example's provider commits that submission in its own ledger, exits before responding, and reopens the ledger at the same HTTPS endpoint. The example reopens the server database and installs a new interactive prompt before attempting recovery. A local grant revocation must produce no request, and provider-side revocation must release no result. No Python code reads or writes the server database.

**Not a production configuration:** the example's trust root is generated per run, limited to its exact `https://127.0.0.1:PORT/mcp` in one Rust task and compiled only with `reviewed-store-smoke`. TLS verifies the fixture server, not a client identity. The scope digest and operation key are not client credentials. There is intentionally no setting to turn an ordinary MCP server into a restartable provider. Production would additionally need independently provisioned provider-side authorization and durable admission semantics for the actual effect, a trusted review source, and an explicitly reviewed production call site for first submission and result consumption. Supplying only an HTTPS URL or advertising v2 is insufficient. Missing grants, pin/definition changes, lookup negotiation failure and missing records do not permit replay or `tools/call` fallback.