# Agent instructions

## Frontend: read `rune/` first

The desktop frontend is a native Rust app built on [Rune](https://github.com/anomalyco/rune). Both chat-first and full-workspace ship in `neoism-rune`. Before working on UI:

1. Read [`rune/README.md`](rune/README.md): the plan, the look (theme, fonts, chrome) and the exact scroll and
   animation behavior to reproduce.
2. Use [`rune/reference/`](rune/reference/) for full-workspace parity and the chat-first headless scenes for the responsive desktop and phone layouts.
3. Put layout-specific composition under `rune/app/src/shells/`. Keep reusable widgets in `ui/` and feature logic in its feature module. Do not add new rendering to `neoism-ui`/Sugarloaf or new GPUiX features.
4. Check your work headlessly: render the affected Rune layouts to PNG and compare against the matching reference or a before-change capture.

## Backend

The workspace daemon (`neoism-workspace-daemon`), agent server (`neoism-agent`) and the wire protocol
(`neoism-protocol`) are unchanged by the frontend rewrite. The Rune app is a daemon client.

## Performance

Follow the rules in `rune/README.md` ("Data and performance rules") and measure frame pacing with presentation
timestamps as described in `docs/gpuix-live-rendering-baseline.md`.
