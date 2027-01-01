# Agent instructions

## No unit tests

Do not add or restore unit tests anywhere in Neoism. Verify changes with builds, integration tests, end-to-end checks, or direct checks of the affected behavior.

## Frontend: use Rune chat-first by default

The app we use is the native **Rune chat-first** desktop shell (`rune/app/src/shells/chat_first/`). Target it for UI requests unless the user explicitly asks for the full-workspace IDE shell. Both ship in `neoism-rune`, but the full-workspace shell and GPUiX are not the default UI or screenshot references.

1. Read [`rune/README.md`](rune/README.md): the plan, the look (theme, fonts, chrome) and the exact scroll and
   animation behavior to reproduce.
2. Launch and render with `NEOISM_CHAT_FIRST=1` and without `NEOISM_WORKSPACE_UI`. Use the chat-first scene names (for `/models`, use `--scene models`, not `model-menu`). Capture desktop chat at desktop dimensions; check the phone layout separately when relevant.
3. Put layout-specific composition under `rune/app/src/shells/`. Keep reusable widgets in `ui/` and feature logic in its feature module. Do not add new rendering to `neoism-ui`/Sugarloaf or new GPUiX features.
4. Check your work headlessly: render the affected Rune layouts to PNG and compare against the matching reference or a before-change capture.

## Backend

The workspace daemon (`neoism-workspace-daemon`), agent server (`neoism-agent`) and the wire protocol
(`neoism-protocol`) are unchanged by the frontend rewrite. The Rune app is a daemon client.

## Cargo build artifacts

During build-heavy work, check the size of the workspace's Cargo output occasionally (`du -sh target` for the default location; use the configured target or build directory if overridden). Reclaim space when build artifacts reach about 100 GiB or the disk is running low. Do not clean on a schedule or before every build; keep the incremental cache when space is not an issue.

Before cleaning, verify the output directories belong to this workspace and no builds or tests are using them. Preview with `cargo clean --dry-run` from the workspace root, using the same directory overrides as the build. Prefer cleaning an unused profile with `cargo clean --profile <name>` if that frees enough space; otherwise use `cargo clean` and expect a full rebuild. Do not clean shared output directories or `~/.cargo` as part of this policy.

## Performance

Follow the rules in `rune/README.md` ("Data and performance rules") and measure frame pacing with presentation
timestamps as described in `docs/gpuix-live-rendering-baseline.md`.
