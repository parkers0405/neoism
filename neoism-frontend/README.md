# Neoism frontend

[`rune/app`](../rune/README.md) is the native desktop and phone app. The repository root builds the daemon and agent services; the Rune app has its own Cargo workspace and toolchain.

| Path | Responsibility |
| --- | --- |
| [`rune/app/src/shells`](../rune/app/src/shells/) | Chat-first and full-workspace layout composition for the same native binary. |
| [`shared/src/host`](shared/src/host/) | Renderer-independent SSH hosts, system registry, and fast-server logic shared by Rune and GPUiX. |
| [`shared`](shared/) | Shared Rust editor and panel logic, assets, and the portable paint interface used by non-Rune clients. |
| [`tui`](tui/) and [`service-client`](service-client/) | Terminal-specific UI and the shared TypeScript service transport and schemas. |
| [`gpuix`](gpuix/) and [`launcher`](launcher/) | Legacy desktop renderer and launcher. Keep compatibility fixes here, not new desktop UI. |

The GPUiX tree still supplies the existing source installer, legacy test coverage, and paths used by Ghostty, Blaze, and release tooling. The painter crate still serves other clients and backend configuration. Neither is a runtime renderer for Rune. Retiring these directories requires migrating those consumers first; do not remove them as part of a UI reorganization.

`tui/` is the SolidJS + OpenTUI terminal frontend. Run `bash scripts/tui.sh` from the repository root. It uses the same native Rust editor/Vim engine, daemon CRDT saves, LSP services, and JSONC configuration, with terminal-specific workspace/buffer tabs, breadcrumbs, status, search, and splash rendering. `service-client/` contains the TypeScript connection and schemas shared with GPUIX; `native-bridge.ts` shares the FFI transport. See [the TUI guide](tui/README.md) for shortcuts, prerequisites, verification, and remaining surfaces.

`shared/` retains the useful editor, Markdown, session layout, panel state, animation, and input policies. Its rendering entrypoints accept the portable `Paint` interface. `RecordingPainter` produces commands and CPU text rasters for GPUIX; it owns no GPU context or window.

CPU font discovery, shaping, rasterization, image data, and virtual document layout live in `../neoism-paint`. Styling data lives in `../neoism-customization`, without a scripting runtime. `../neoism-terminal-types` contains presentation/input data; Ghostty owns emulation in the client, and the daemon owns PTYs.

From the repository root, use `make build`, `make run`, or `make dev` for Rune. Use `make gpuix-build`, `make gpuix-run`, or `make gpuix-dev` for GPUiX; see [the GPUiX guide](gpuix/README.md) for details.
