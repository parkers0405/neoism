# Changelog

All notable user-facing changes to Neoism are documented here.

## [0.7.177] - 2026-12-03

- Fixes opening the OpenAI sign-in page from `/connect` on Windows.
- Keeps the status bar branch in sync with the active workspace checkout and Git panel.

## [0.7.176] - 2026-11-30

- Fixes macOS disk image sizing so the installer can include the Neoism Computer Use helper.

## [0.7.175] - 2026-11-30

- macOS packages now use a dedicated helper for Screen Recording and Accessibility permissions.
- Improves project navigation and adds in-app web links and touch context menus to the mobile source.

## [0.7.174] - 2026-11-30

- Scheduled workflows can continue an existing conversation and post run updates.
- Updates ChatGPT provider sign-in, external-agent transcripts, and context compaction.
- Improves phone pairing and reconnects, mobile chat controls, and frame pacing on ProMotion displays.

## [0.7.173] - 2026-11-25

- Pair Neoism Mobile with a Windows or Linux desktop over Tailscale using the same short-lived QR flow as macOS.
- Show actionable setup errors when the desktop cannot start phone pairing.

## [0.7.172] - 2026-11-25

- Pair an iPhone with a Mac workspace over Tailscale using a short-lived QR code, with no separate pairing password.
- Update the regression test for photos sent in a new paired chat so it verifies the host default folder and waits for thread creation.

## [0.7.171] - 2026-11-25

- Rebuilds the desktop release with the up-to-date bundled API reference and a longer timeout for slow Zig downloads.

## [0.7.170] - 2026-11-25

- Share a desktop workspace with Neoism Mobile using a password-protected QR invite. The iOS app is distributed separately through TestFlight.
- Set a workspace-wide default harness, model, and reasoning level for subagents. External agent connections now carry more of their model options through to subagent runs.
- Native file pickers and app icon handling have been updated, along with keyboard and touch input fixes in Rune.

## [0.7.169] - 2026-11-23

### Workflows, external agents, and image previews

- Open Workflows from the command palette to inspect workspace prompt workflows, view run history, and activate, pause, or run eligible definitions.
- The model picker shows external-agent connections and lets you sign in when a connection needs it.
- Open local images in read-only tabs and open supported files from Finder on macOS.
- Linux release validation now checks folded Agent activity with a fixture that does not rely on platform-specific font widths.

Stable platform bundles and the daemon image use one immutable tagged source. Local and platform checks, publication, and independent download verification are reported separately.

## [0.7.168] - 2026-11-23

### Steadier Agent activity, wallpaper controls, and workspace switching

- Hidden tool calls no longer displace the latest visible thought in a focused conversation. Repeated provider retries show a warning under the activity line.
- Settings > Backgrounds adds live pixelation and dithering controls alongside opacity and blur.
- On macOS, changing the workspace directory can move the main integrated terminal with it. The workspace updates after the daemon confirms the new folder.

Stable platform bundles and the daemon image use one immutable tagged source. Local and platform checks, publication, and independent download verification are reported separately.

## [0.7.167] - 2026-11-22

### Easier commit messages and smoother conversation scrolling

- The Git commit message box grows for multiline text, then scrolls once it reaches its height limit.
- Collapsed file headers sit closer together in the diff, and toolbar tooltips appear above the review content.
- On macOS, Agent conversation scrolling coasts more smoothly as a trackpad swipe comes to rest.
- Integrated zsh terminals preserve command history when a tab closes, while respecting disabled history and history filters.

Stable platform bundles and the daemon image use one immutable tagged source. Local and platform checks, publication, and independent download verification are reported separately.

## [0.7.166] - 2026-11-22

### Git changes, pull requests, and issues in one panel

- Open the Git panel from the status bar's branch pill to switch or create branches, stage changes, commit, and sync.
- Review all changed files in a single diff with a file tree, sticky file headers, stacked and side-by-side layouts, and optional wrapping. Send a line reference to the Agent composer from the diff.
- Browse GitHub pull requests and issues through the daemon's `gh` integration. Review changes and conversations, resolve review threads, and start an Agent chat from an issue.
- Agent tabs show the same live activity icons as the Conversations sidebar, even when the sidebar is hidden.

Stable platform bundles and the daemon image use one immutable tagged source. Local and platform checks, publication, and independent download verification are reported separately.

## [0.7.165] - 2026-11-22

### Smoother Agent pickers and steadier activity

- The model picker follows trackpad and touchscreen gestures in both its inline and expanded layouts instead of scrolling a row at a time.
- The skill picker opened by `$` keeps keyboard focus in the composer, so you can type to filter, use the arrow keys, and insert a skill with Enter or Tab.
- When a hidden step succeeds, the arrow beside Working hops without restarting the Crafting animation. Open tool cards keep their own icon hop.

Stable platform bundles and the daemon image use one immutable tagged source. Local and platform checks, publication, and independent download verification are reported separately.

## [0.7.164] - 2026-11-22

### A simpler focused Agent view

- Gives each turn two states in the focused Agent view: folded to its work row and the Agent's writing, or open as the full trace. The arrow on the work row shows which, and pressing the row switches.
- Shows a live "Working · N steps" count on a running turn in place of the per-call lines.

Stable platform bundles and the daemon image use one immutable tagged source. Local and platform checks, publication, and independent download verification are reported separately.

## [0.7.163] - 2026-11-21

### Focused Agent view, send to top, and a refreshed chat font and rail

- Adds a focused Agent view, on by default: a running turn lists its tool calls as single quiet lines, and a finished turn folds them under one work row that opens the full trace when pressed. Settings > Agent > **Focused agent view** turns it off.
- Adds Settings > Agent > **Send to top**, which opens a sent message near the top of the view with the reply streaming below it.
- Defaults chat text to the platform interface font (San Francisco on macOS, Segoe UI on Windows, Geist on Linux).
- Draws the activity rail with line icons, sets tab titles in the proportional font, and marks a tab whose agent is working with an accent dot.

Stable platform bundles and the daemon image use one immutable tagged source. Local and platform checks, publication, and independent download verification are reported separately.

## [0.7.162] - 2026-11-21

### Redesigned Agent sidebar, Settings and model picker; add a project; Copy, Fork and Reply

- Redesigns the Agent sidebar: search, project filter, add project and new chat across the top; conversations as cards with their project, age and a status mark for running, background, compacting, waiting on you and finished; five conversations a project with **Load more** on the all-projects view.
- Adds a project from the sidebar by creating a repository or cloning one from a Git URL or GitHub, done by the workspace daemon.
- Adds **Copy**, **Fork** and **Reply** under each answer. A fork is a conversation of its own up to that answer; a reply quotes the answer.
- Replaces the composer's chips with one model button that opens a card of providers, models, favourites and reasoning levels; reasoning levels now follow the model family.
- Reorganises Settings into grouped pages with Themes and Backgrounds galleries, background opacity, blur and fit, and a separate Markdown page.
- Opens the context window meter from the token count under the composer, lets composer menus open as modals, and retries a model catalog that is not ready instead of showing an error.
- Removes the default Cmd+W shortcut for closing a tab.

Stable platform bundles and the daemon image use one immutable tagged source. Local and platform checks, publication, and independent download verification are reported separately.

## [0.7.161] - 2026-11-20

### Sign in with ChatGPT, signed macOS builds, and steadier long Agent conversations

- Adds **Sign in with ChatGPT** for OpenAI: it opens in the browser, needs no device code or fixed port, and uses your ChatGPT plan. It replaces the Codex browser and device-code sign-ins, which OpenAI now gates behind an account setting; existing Codex connections keep working.
- Signs the macOS app and disk image with a Developer ID and notarizes them with Apple, so Gatekeeper opens a downloaded Neoism without a warning and macOS privacy permissions stay attached across updates.
- Keeps the Agent working after a long conversation is compacted: the summary of earlier work is now background, so its old goal, constraints, and next steps no longer override what you ask for next.
- Stops the Agent from ending a turn to wait on delegated work that it never started.
- Asks macOS for Accessibility the first time Agent computer use needs it, which lists Neoism under Privacy & Security, and lets macOS ask before a program in the terminal controls another app.

Stable platform bundles and the daemon image use one immutable tagged source. Local and platform checks, publication, and independent download verification are reported separately.

## [0.7.159] - 2026-11-19

### Native Markdown, Mermaid, and Notes

- Ships the native Markdown editor with live preview, source editing, tables, checkboxes, code cards, images, block dragging, collaboration and presence.
- Adds bounded native Mermaid previews in notes and agent replies, Markdown section-fragment navigation, and opt-in spelling corrections with a Settings toggle and native macOS support.
- Improves Notes creation and renaming, preserves live buffers and undo across renames, and highlights external edits without taking focus.
- Updates editor wrapping, caret and diagnostic layout, sidebar presentation, and recovery from interrupted tab drags.
- Completes MCP connections after browser authorization and refreshes tools and connection-dialog completion states.

Stable platform bundles and the daemon image use one immutable tagged source. Local and platform checks, publication, and independent download verification are reported separately.

## [0.7.158] - 2026-11-17

### A steady 120 frames a second in Agent conversations

- Fixes the macOS frame pacing rule that skipped every other display refresh whenever a frame took more than about 3.7 ms: a tick is now skipped only when the previous frame actually overran its slot. A conversation that needed 4 ms a frame drew at 64 frames a second and now holds 120; frames hold 120 up to about 6 ms of work.
- Streams long replies in independently cached pieces cut at paragraphs as well as headings, with unchanged spacing, so each update costs what its last piece costs instead of growing with the section.
- Draws long code blocks (48 lines or more) in 32-line slabs with highlighting computed across the whole block. A 900-line file streaming in went from about 37 frames a second by its end to 120.
- Adds a macOS frame-pacing check that measures actual Metal presentation times, with a scripted hand-on-trackpad scroll (finger and momentum phases, flicks, reading drags, reversals) delivered through the real input path, and diagnostics for display-link ticks and GPU timing.

Measured on an M5 Pro at 1728x1050 against real conversations: idle, hand scrolling through paged history, live tool rows, three streaming cases and a 150-second real model turn editing files while being scrolled all held 120 with zero to one missed refresh. All 592 macOS unit tests and the GPU scroll-image test pass when run serially. Linux and Windows are validated by the release build itself; Linux x86-64, macOS ARM64, and Windows x86-64 each publish independently. Existing database backup and downgrade cautions remain applicable.

## [0.7.157] - 2026-11-16

### Frame pacing, Agent scheduling, and Rune presentation

- Adds presentation timestamp and frame-pacing instrumentation, with window-local FPS status based on completed presentations where available and explicitly labeled submissions elsewhere.
- Refines idle and streaming Agent scheduling and pinned timeline presentation; updates question-rail highlights through live values without rebuilding the view.
- Fixes Rune live-value remounting, scroll anchors, and text layout, preserving authored text measurement and adding regression coverage.

This stable release includes the current workspace changes. No local tests were run for this release; existing GitHub checks remain unchanged, with no preflight or test gate before tagging. Linux x86-64, macOS ARM64, and Windows x86-64 each publish independently without waiting for the other platforms. Existing database backup and downgrade cautions remain applicable.

## [0.7.156] - 2026-11-16

### Cursor boundaries, touch controls, and editor consistency

- Clips the cursor and native glass lens to the viewport, including focus changes through the file tree, Settings, and menus.
- Makes tab and workspace close targets available to touch before hover, without closing on drag or cancellation.
- Refreshes cached Files and Notes directory listings on scoped watch `Changed` events from external writers while preserving expanded directories.
- Treats available language servers as initializing rather than incorrectly reporting them as missing.
- Uses shaped fractional text advances and includes the font epoch and code font family in measurement memoization to prevent editor caret and hit-testing drift on long lines.
- Uses Option for default application panel shortcuts on macOS and Alt elsewhere, preserving Command-based editing chords.

All 65 focused macOS checks passed for keyboard navigation, shortcut rebinding, editor geometry, LSP status, tree refresh, and touch input. This candidate is prepared before full exact-SHA Linux release-mode validation so the validated commit can be tagged; Linux results and actual platform outputs are reported separately. Independent per-platform publishing remains unchanged. Existing database backup and downgrade cautions remain applicable.

## [0.7.155] - 2026-11-14

### Linux release validation and input/layout regressions

- Validation-only release workflow mode for full application `cargo test --locked --release`, without release creation, desktop assets, or uploads.
- Installs Mesa's software Vulkan driver on Linux CI for the offscreen scroll-image integration test instead of skipping rendering coverage.
- Reserves flame clearance before an optimistic Agent send is acknowledged, preventing the visible message bubble from shifting when the activity indicator appears.
- Keeps sub-threshold touch jitter a tap on release instead of turning it into text selection or editor Visual mode.
- Uses platform-appropriate Select All modifiers and sub-pixel floating-point tolerances in the affected input/layout regression tests.

Prepared before Linux validation so the tested commit can be the tagged commit. Focused macOS debug/release checks passed for touch input (35 tests), activity (14 tests), and acknowledged message positioning. The full Linux release-mode suite must pass in validation-only mode before this candidate is tagged; final validation results are reported separately. Normal independent per-platform publishing remains unchanged. Existing database backup and downgrade cautions remain applicable.

## [0.7.154] - 2026-11-14

### Linux test compilation, macOS tool discovery, and streamed activity spacing

- Fixes Linux keyboard-test compilation by gating a macOS-only glass-cursor assertion to macOS; keyboard navigation coverage remains enabled on all platforms. The v0.7.153 Linux application binary compiled successfully, but test compilation failed on that assertion.
- Recovers the login-shell PATH for Finder-launched macOS processes using a bounded shell invocation before threads start, with a tool-directory fallback to improve tool discovery.
- Adds extra top padding to streamed Agent activity only while wordmark flames are active, respecting reduced-motion settings.

This stable release includes the current workspace changes. Focused macOS verification passed for keyboard navigation (8 checks), Agent activity (13 checks), and daemon shell-environment recovery (3 checks), compiling the application and daemon test targets. Linux validation runs in the new GitHub job; the prior CI compiler error was fixed directly, but no local Linux runner or full-suite validation is claimed. Independent per-platform publishing is unchanged, and existing v0.7.153 macOS and Windows downloads remain intact. Existing database backup and downgrade cautions remain applicable.

## [0.7.153] - 2026-11-14

### macOS workspace shortcuts, remote cursor preference, and native input improvements

- Restores Option+1..9 workspace switching on macOS using physical number-row keys, because Option produces symbols instead of digit characters; retains Cmd+1..9 as an alias.
- Fixes Alt+Shift+Left/Right tab reordering being swallowed by Agent Usage/Tasks/Goals cards and question-answer fields, with focused-input coverage for Home, Agent, and code tabs.
- Preserves the local glass cursor when joining a server or SSH system, instead of allowing remote configuration defaults to replace it with the ordinary cursor. Remote Settings reflects the effective material, and unchanged config polling does not request redraws.
- Includes all changes from the cancelled v0.7.152 batch: native touch-input arbitration, configurable fonts and keybindings, scrolling and selection refinements, macOS glass cursor rendering with fallback behavior elsewhere, Agent goals and activity, conversation controls, workspace and connection polish, Linux updater restart handling, and pinned vendored Rune input/rendering patches and required GPU assets.

The v0.7.152 release was cancelled and published no public desktop assets. Focused macOS checks passed in `rune/app`: `./build.sh test --locked keys::tests` (8 passed, including eight real-input tab-reordering states) and `./build.sh test --locked liquid_glass -- --nocapture` (5 passed), with the final remote cursor regression rerun through inbound config dispatch (1 passed). These are focused keyboard and configuration checks, not a full-suite run or exhaustive GUI, provider, touch-device, or cross-platform validation. The existing incremental platform release workflow is unchanged: each successful platform publishes independently. Existing database backup and downgrade cautions remain applicable.

## [0.7.152] - 2026-11-14

### Native input, Agent goals, and workspace polish

- Adds native touch-input arbitration, configurable fonts and keybindings, refined scrolling and selection, and macOS glass cursor rendering with fallback behavior on other platforms.
- Refines Agent activity, goal lifecycle and completion feedback, slash commands, tool presentation, and conversation controls.
- Improves workspace file handling, server availability and connection feedback, compact finder/palette layouts, and Linux updater restart handling.
- Vendors the pinned Rune input/rendering patches and their required upstream GPU assets for reproducible release builds.

This stable release includes the current workspace source batch. No local test suite was run for this release; the existing GitHub platform build and packaging checks remain in place. Each successful platform publishes independently, without waiting for the other platforms. Existing database backup and downgrade cautions remain applicable.

## [0.7.151] - 2026-11-13

### Remote authentication and Docker hosting

- Adds headless device authorization for supported provider flows, explicit remote CLI credential handling, and headless defaults in daemon/worker Docker images.
- Scopes worker provider authentication to permitted operations and credentials; MCP callbacks bind to one-time state before plugin loading and reject forged workspace directories.
- Supports trusted public MCP callback bases, omits query secrets from request spans, and disables callback caching/referrer forwarding.
- Includes remote authentication documentation and the isolated Docker release/recovery validation harness. Recorded v0.7.150 tests remain labeled with that version, not presented as live validation of the new image.

## [0.7.150] - 2026-11-13

### Rune and Agent update

- Refines Agent activity, history restoration and editing, attachments, tool cards, composer context accounting, and goal/task/plan/usage panels in the native Rune frontend.
- Adds editor Git integration, server/settings improvements, Neoism Dark and Light themes, and configurable first-party wordmark flames with reduced-motion support.
- Improves Agent run handoff, cancellation, recovery, streaming and event-writer ownership, with matching daemon and wire-protocol changes.
- Adds listener-free Rust embedding and optional native Node.js SDK hosting using the existing Agent engine, plus shared embedding, Docker and Durable Objects documentation. The npm native binding is a separate build, not an automatically published desktop asset.

All three desktop platforms build from the same stable tag. Automated checks do not claim exhaustive manual GUI, provider or cross-device validation. Existing database backup and downgrade cautions remain applicable.

## [0.7.149] - 2026-11-12

### Stable Rune frontend

- Promotes the native Rune frontend from nightly to stable on Linux, macOS, and Windows, replacing the previous default frontend while retaining the workspace daemon and agent services.
- Includes the code editor, terminal tabs and split panes, agent conversations and sub-agent navigation, image attachments, settings, Notes, Git changes and file-tree decorations, workspace/server selection, and collaboration surfaces developed on `rune-frontend`.
- Includes reconnect and sleep recovery, queued-prompt handling, Windows workspace-directory fixes, virtualized transcripts, bounded rotating inbox processing, and catalog/live-activity revision fences from the completed nightly series.
- Preserves opt-in frame profiling and the shared-documentation API contract validation. The release version and stable update channel are rebuilt into each platform's artifacts; nightly binaries are not relabeled.

This release promotes the application source shipped in `v0.7.149-nightly.20261111.10`. All three nightly platform builds and the daemon image passed; local Rune testing recorded 395 passes and one intermittent reconnect-test timeout, with the isolated reconnect retry passing, and all 12 daemon status-hydration tests passed. Stable binaries still require their own production packaging checks. Existing database upgrade and rollback cautions remain applicable; no exhaustive frontend parity or live cross-platform validation is implied.

## [0.7.142] - 2026-10-26

### Chat readiness, index recovery, and browser control

- Memoizes provider readiness per catalog generation and prefetches bounded display-only history previews to reduce prompt admission and chat-opening work.
- Promotes queued prompts immediately when stopping a run, with queue snapshot reconciliation and admission regression coverage.
- Uses the indexed session-list sidecar for child-session queries, omits server-only context bookkeeping from roster responses, and repairs a corrupt derived FTS registry before retrying affected writes once.
- Refines native browser observation/actions and includes Neoism Browser Control source, Chrome/Firefox extensions, build scripts, tests, and dependency notices. The separate Node runtime is disabled initially and must be built/staged separately; these files are not automatically bundled in desktop release packages.
- Extends frame-spike diagnostics and render scheduling refinements.

This release includes the complete working-tree source batch. Browser extension/runtime checks are distinct from live browser automation validation; no live browser session or cross-platform runtime behavior is claimed solely from source inclusion. Existing database upgrade and rollback cautions from 0.7.140 still apply.

## [0.7.141] - 2026-10-26

### Agent pane scrolling and cancellable discovery

- Clips quad geometry before rasterization while retaining full-quad UV coordinates, avoiding repeated full-card shading for occlusion fragments. User-measured live apply_patch diff-card scrolling improved from 117 to 144 FPS, with GPU busy falling from 69% to 39%; these are workload-specific measurements, not universal guarantees.
- Stages and premeasures older-history pages within a per-frame budget before prepending, removing user-measured 30-60 ms upward-scroll hitches.
- Replaces quadratic inline wrapping with running-width tracking and exact measurement near the wrap edge.
- Compiles Tree-sitter highlight grammars and decodes agent image attachments off the native render thread.
- Extends opt-in `NEOISM_FRAME_SPIKE_LOG=1` diagnostics with main-thread handler time between frames.
- Makes MCP discovery and provider-catalog preparation cancellable, scopes tool lookup to the requested service, and adds cancellation/queued-prompt regression coverage.

Includes all modified and untracked files present at release staging, including concurrent-session changes and local memory files, as explicitly requested. The user reports 13 shared-UI tests, 12 desktop agent tests, and one hanging `subagent_runtime_snapshot` test fail identically on the preceding HEAD; those baseline issues are not claimed fixed or passing here.

## [0.7.140] - 2026-10-25

### Official Turso upgrade and history I/O

- Upgrades to the official crates.io Turso 0.8.3 release, pinned exactly, with matching application and transport-contract lockfiles.
- Replaces whole-session enumeration with indexed child-session queries, handles parent cycles, and limits permission/question authorization to sessions with pending requests while failing closed on unreadable sessions.
- Skips unchanged native FTS projections with revision and race guards, and migrates the derived search index transactionally on first upgraded startup.
- Losslessly compresses eligible journal payloads using a versioned, checksummed envelope and resumable bounded background migration; bounds replay by rows and stored/decoded bytes without truncating history at short pages.
- Recovers durable child-completion notifications after parent initialization failures without duplicate user turns, and closes streams on decode/replay failures rather than silently presenting empty history.
- Adds codec, replay, authorization, family-query, completion-recovery, and isolated old-format FTS migration fixtures, plus an optional development-derived activation profile.

- Preserves provider/model-scoped OpenAI Responses replay and reasoning phases across tool continuations; enables batch patch editing by default with explicit opt-out.
- Adds slim history projections, targeted exact-glob file search, deduplicated nearby project instructions, faster streaming Markdown layout, persistent copy selection, and immediate idle-compaction feedback.
- Retains seven days of event-journal replay by default (`NEOISM_AGENT_EVENT_RETENTION_DAYS=0` disables pruning), with durable sequence high-water marks and explicit replay-expired notifications. Canonical conversation history is preserved.
- Adds manual offline `neoism-agent db compact` and opt-in frame timing diagnostics. Stop all database users and make an independent backup before manual compaction: its retained copy is post-pruning, active-user detection is best-effort, and the file swap is not guaranteed failure-atomic.

**Upgrade and rollback:** preserve a consistent pre-upgrade database backup. New and migrated compressed event records cannot be replayed by older TEXT-only backends, so a binary-only downgrade is unsafe. The first upgraded startup rebuilds the derived FTS index synchronously and can take longer for large indexes. Online journal retention reuses pages rather than shrinking the file; physical shrinking requires explicit offline maintenance.

## [0.7.139] - 2026-10-25

### Agent streaming, readiness, and experimental UI foundations

- Reduces repeated agent catalog/database reads and conversation-search index work, preserving scope-valid provider readiness during background refreshes.
- Streams incremental tool-input deltas across native, web, and SDK reducers instead of repeatedly cloning growing snapshots.
- Bounds retained live events and queued WebSocket reply bytes, closing lagging streams for client reconciliation, and spools external-agent output to managed files with bounded previews.
- Loads prompt context from the latest completed compaction boundary while preserving persisted conversation history.
- Adds experimental NeoUI layout, input, component, and Settings foundations behind an opt-in feature; stable packages retain the existing Settings UI.
- Optimizes development-profile code and dependencies without changing the release profile.

This stable release includes the merged `feature/neoui` work. Event and reply limits reduce memory amplification but do not impose a global daemon heap or output-disk bound. Servo and CEF runtimes remain excluded from production packages.

## [0.7.138] - 2026-10-24

### Model discovery and scaled text correction

- Includes the model discovery, offline picker recovery, rendering caches, question navigation, and license packaging changes prepared for 0.7.137.
- Fixes scaled canvas text sampling outside its glyph allocation on CPU, Vulkan, WGSL, and Metal, preventing stale or neighboring atlas pixels from contaminating glyph edges.
- Adds grayscale/RGBA contaminated-padding fixtures and strengthens font invalidation coverage with live-raster and final-pixel comparisons.

The 0.7.137 production run was canceled before publication after its renderer regression test failed. Its tag remains unchanged; this release carries the correction and is published only after the complete platform matrix passes. No live GPU or affected-machine Windows runtime validation is claimed.

## [0.7.137] - 2026-10-24

### Model discovery and text rendering

- Expands bundled model metadata and refreshes discovery in the background with bounded retries, preserving successful in-memory results when disk-cache writes fail.
- Updates open model pickers as discovery completes without losing search or selection; keeps useful offline options, bounds hydration waits, and isolates account-authoritative Codex models from API-key and other-account catalogs.
- Adds bounded, collision-checked text shaping and font-aware measurement caches, retained caret geometry, cached diff measurements, horizontal token seeking, and offscreen diff-card culling.
- Highlights the latest question in the navigation rail at the live bottom edge.
- Includes regression fixtures, model catalog provenance, and distributed license notices.

This is a stable production release, available through plain `neoism update` after all platform builds and packaging checks pass. Continuous animations and the existing Servo/CEF worker exclusions are preserved. Slow-network Windows behavior still requires affected-machine runtime verification.

## [0.7.136] - 2026-10-23

### Chat hydration, provider readiness, and frame responsiveness

- Improves chat opening with incremental/cached history, bounded ingestion work, background generated-image hydration, and shared attachment payloads.
- Adds bundled offline provider/model metadata and makes optional discovery nonblocking for connection UI. Keeps warm account-scoped readiness metadata through bounded refresh failures while preserving per-model Codex maxima and effective input budgets.
- Adds capability-verified machine-wide Agent target selection, generation-scoped remote catalogs, explicit activation settings, and reconnect handling without automatic prompt replay.
- Adds a question navigation rail and refines image-preview/modal behavior, composer wrapping/layout, and account-selection reconciliation.
- Presents previous-good terminal frames during lock contention instead of blocking unrelated UI; moves Git/notes work off the critical path and improves cached diagnostic and bounded LRU bookkeeping.
- Defers Vulkan texture retirement until acquired-slot fence reuse and uses GPU-ordered atlas uploads rather than ordinary-path idle/cross-slot CPU waits, preserving teardown synchronization.

This is a stable production release, available through plain `neoism update` after all platform builds and packaging checks pass. Visible continuous animations remain enabled. Existing first-terminal behavior, scoped authorization, trusted-user hosting limits, and Servo/CEF worker exclusions are preserved.

## [0.7.135] - 2026-10-23

### Pull requests, systems management, and Agent presentation

- Adds GitHub pull-request discovery, creation/opening, immutable comparison tabs, Changes/Conversation/Checks views, review drafts, comments/approvals/change requests, thread replies/resolution, and viewer-side browser links.
- Adds a repository-scoped paginated PR inbox with search, labels, state/sort filters, relationship grouping, responsive detail layout, and retained drafts.
- Adds explicit current-workspace or managed-worktree checkout with repository/snapshot verification and authoritative document checks; dirty or collaborative documents refuse unsafe transitions. Checkout is not an untrusted-repository sandbox.
- Adds muted, noninteractive PR loading skeletons while retaining meaningful errors/empty states. PR detail headers and tabs scroll away so Code/Timeline can use the full detail viewport, with clipped input routing and review-sheet scroll ownership.
- Adds native Systems management for saved SSH recipes and connection lifecycle, cancellation/generation guards, shared tunnels, and palette navigation. Browser clients report desktop-only management.
- Refines the floating composer, inset tray, wrapping, snapped seams, silhouette-aware painting/hit regions, timeline scrollbar, and browser drag ownership. Adds deferred inverse clipping while preserving preceding render output and atlas/UV metadata.
- Improves provider readiness caching, history-operation serialization, and undo deletion/search cleanup. Uses proportional Geist for PR presentation and updates provider artwork with attribution notices.
- Includes PR documentation and the intentional removal of the source-only typesafe-AI skill files.

This is a stable production release, available through plain `neoism update` after the full platform matrix passes. Servo and CEF workers remain separate experimental components and are not packaged.

## [0.7.134] - 2026-10-22

### Git review, editor lifecycle, and LSP navigation

- Adds native/shared/browser Git review tabs, canonical inline editing, projected source/carets, precise block stage/discard, full-file baselines, commit review, source navigation, and toolbar/gutter/layout improvements.
- Preserves canonical document ownership through review/close/save transitions and reconciles CRDT restores against remembered baselines. Exact block actions reject stale or unsupported selections instead of falling back to whole-file mutation.
- Serializes daemon Git operations asynchronously with bounded admission and scope-aware protocol handling. Browser Git refresh follow-ups retain their captured workspace and reject retired-context replies.
- Improves rich LSP hover presentation with bundled Geist prose, selection/copy and safe links, declaration/type-definition navigation, negotiated capabilities, asynchronous discovery/caching, and exact-position queries.
- Improves Agent catalog/conversation caching, credential/scope invalidation, initial-history previews, preload reconciliation, loading presentation, and activity handling.
- Refines finder behavior, tab/focus/scroll interactions, overlay occlusion, Git review geometry, and first-terminal measured startup layout. Includes the Geist font and its license attribution.

This is a stable production release, available through plain `neoism update` after platform builds and packaging checks pass. Existing first-terminal directory following, trusted-user hosting limits, and Servo/CEF worker exclusions are preserved.

## [0.7.133] - 2026-10-20

### Windows startup, provider connection, and search scheduling

- Preserves the initial optimistic prompt through Windows session hydration/binding, fences pre-admission idle snapshots, and corrects queue ownership/busy projections. Aligns Windows daemon signing-key location with desktop/Agent conventions.
- Adds provider-connection progress, browser fallback, explicit retry, cancellation and late-result suppression, secret clearing, transport-failure settlement, and account/model reconciliation across native/shared hosts.
- Correlates catalog requests and failures across the protocol, daemon, WASM, and browser. Both HTTP failure paths now terminate their correlated request while retaining legacy uncorrelated forms.
- Improves conversation-search eligibility lookup, ancestry reuse, bounded cursor work, and batched payload hydration without dropping canonical authorization. Removes the fixed two-second search deadline while retaining admission and work caps; idle index optimization runs off-thread.
- Bounds native navigator fetch concurrency and pending-query replacement, with debounce, stale-generation rejection, and interruptible retry.
- Uses shared branded provider callback pages with escaped failure text and accurate authorization-received wording rather than claiming an unverified connection.

This is a stable production release, available through plain `neoism update` after the platform matrix passes. Existing first-terminal behavior, trusted-user hosting boundaries, and Servo/CEF worker exclusions are preserved.

## [0.7.132] - 2026-10-19

### Agent startup, request handling, and queue recovery

- Improves cold-start readiness waits and health validation while moving optional Tailscale discovery off the local-startup critical path.
- Uses pooled desktop HTTP clients on a dedicated runtime, bounded responses, request deadlines, and HTTP message framing rather than waiting for connection closure. SSE retains separate polling/cancellation behavior.
- Moves native prompt admission and session preference/interaction writes off the UI thread, captures request ownership at submission, and preserves uncertain-delivery state for reconciliation and explicit retry instead of blindly replaying writes.
- Improves durable queue admission and run handoff, startup cancellation recovery, retained-prompt execution rollover, and dequeue-before-provider-output ordering.
- Carries directory scope through native/browser conversation search, batches canonical authorization hydration, and classifies expected busy/budget errors without false 500 responses. Improves bounded sidebar history preloads and catalog reconciliation.
- Preserves streamed assistant text when a late empty snapshot arrives without an explicit retry reset; explicit retries still clear their previous baseline once, and nonempty corrections keep their existing merge behavior.
- Includes the committed Windows candidate/fixture MSI checkpoint and standalone validation recovery workflow, allowing future saved-package validation retries without recompiling. This does not establish the cause of previous runner losses.

Readiness and request deadlines are separate budgets, not a single end-to-end latency promise. Agent structured errors and daemon proxy responses have different envelopes; uncertain mutations require reconciliation. This is a stable production release, available through plain `neoism update` after the platform matrix passes. Existing first-terminal behavior, trusted-user hosting boundaries, and browser-worker exclusions are preserved.

## [0.7.131] - 2026-10-19

### Background preparation, framing, and startup presentation

- Adds configurable wallpaper blur, centered aspect-preserving cover/optional contain fitting, normalized positioning, platform overrides, and Settings/Lua/documentation integration. Pathless framing can adjust an inherited pack wallpaper without replacing its opacity.
- Prepares native startup wallpaper decode/blur on a background worker with request coalescing, generation checks, source-aware cache keys, validated cache contents, bounded image dimensions, and optional-cache fallback. GPU upload remains on the render thread; picker/pack transaction paths can still prepare images synchronously.
- Coordinates initial window reveal with successful presentation and background preparation, including completion wakeups, returned-error/cleared-image fallthrough, and X11 hidden-window redraw handling.
- Improves configuration round trips for color arrays/null and named margin sides so Lua patches preserve nonempty serialized appearance settings.
- Preserves existing terminal initialization and browser-worker exclusions. First-frame presentation is platform-sensitive; permanently stalled background preparation is not currently governed by a reveal timeout.

This is a stable production release, available through plain `neoism update` after all platform builds and packaging checks pass. Servo and CEF workers remain separate experimental components and are not packaged.

## [0.7.130] - 2026-10-18

### Production Agent GUI contract alignment

- Aligns the production Agent GUI's runtime/activity snapshot fixtures and consumers with the generated catalog-family contract, including `familyRevision` and required per-session activity maps.
- Carries all search, manual-compaction queue, prompt-cache, presence, evaluation-source, and Nix improvements prepared for v0.7.129. That release did not publish because the production GUI check failed; no feature work is omitted from this patch.
- Validates the production GUI build and tests in addition to the SDK/core, native, WASM, and API contract checks.

This is a stable production release. The failed v0.7.129 tag is not moved or reused; v0.7.130 becomes available through plain `neoism update` after all platform checks pass.

## [0.7.129] - 2026-10-18

### Search, compaction queues, presence, and provider caching

- Adds durable manual-compaction queue controls, serialized admission/cancellation, restart and transfer persistence, and consistent desktop/shared status reconciliation.
- Adds conversation full-text search backed by a durable Turso projection, bounded indexing/backfill, scoped ranking and filters, snippets, and navigator loading/error states across desktop and browser hosts.
- Improves Codex OAuth prompt-cache affinity with account/tenant/workspace/connection scoping and matching request header/body cache keys, while preserving non-Codex behavior and explicit overrides.
- Adds optional client-OS presence metadata through the protocol, daemon, browser publisher, and shared/native rendering while retaining legacy message compatibility.
- Improves subagent activity retention, cached-session/sidebar state, pagination, queue/abort presentation, emphasized links, and input wrapping.
- Includes evaluation-lab source, synthetic suites, and public HARD-51 setup/adapters/locks/tests. Paid/public experiment validation remains separate; generated downloads, environments, and run transcripts are not included. Local asset provenance may require preparation on another machine.
- Includes the committed Nix release-runtime, launcher, source-packaging, shader-tooling, and build/test selection fixes.

This is a stable production release, available through plain `neoism update` after the full platform matrix passes. Existing first-terminal directory following, trusted-user hosting boundaries, contributor credit, and Servo/CEF worker exclusion are preserved.

## [0.7.128] - 2026-10-17

### Conversation navigation and Windows validation hardening

- Adds measured Back / Prev / Next navigation for child conversations, following visible nested-roster order without wrapping and falling back to the authoritative main conversation when a trusted roster is unavailable.
- Shares navigation behavior across native and browser hosts, with clipped, occlusion-aware hit regions, live target revalidation, and stale-geometry clearing on session changes and resets.
- Preserves unsent composer drafts alongside cached conversation state and keeps empty child conversations navigable before their first message arrives.
- Uploads Windows installer/native-test evidence checkpoints before MSI smoke tests, adds timestamped phase/process logging, passes the expected version explicitly, and bounds redirected-output draining and process cleanup waits.
- Retains strict installer checks and reboot suppression. This hardening improves failure bounds and diagnosis; it does not establish that the previous hosted-runner disconnection cause is fixed. Alternate validation workflows do not yet include every release-path safeguard.

This is a stable production release, available through plain `neoism update` after the full platform matrix passes. Existing first-terminal directory following, trusted-user hosting limits, and Servo/CEF worker exclusion are preserved.

## [0.7.127] - 2026-10-16

### MCP authorization, subagent navigation, and rendering

- Adds inline cancellable MCP browser authorization with scope-preserving callbacks, explicit connection retry, and status that distinguishes authorization from an established runtime connection. Coalesces visible catalog refreshes and invalidates stale runtime status.
- Adds bounded MCP presentation metadata and inline raster icons, bundled service artwork, and consistent presentation through tool results, history, and remote timelines. Includes artwork/font provenance and license notices.
- Adds selectable connected-subagent catalog rows with exact child identity and owning-project navigation; parent foreground activity no longer mirrors child execution incorrectly.
- Improves dialog wrapping, clickable links, picker actions, icon cropping, settings layout/navigation, and cursor affordances.
- Adds self-contained branded invite/OAuth handoff pages with embedded Geist font and replayable wordmark animation. Adds analytic antialiased ring rendering across CPU, WebGPU, Vulkan, and Metal backends.
- Improves browser conversation-family handling and hover ownership. Uses measured terminal dimensions for initial PTY creation instead of the placeholder size.

This is a stable production release, available through plain `neoism update` after all platform builds and packaging checks pass. Existing first-terminal directory following, trusted-user hosting boundaries, and Servo/CEF worker exclusion are preserved.

## [0.7.126] - 2026-10-15

### Project conversations, hosting, and native interaction

- Promotes the nightly project-grouped conversation sidebar, global pins, independent pagination, conversation search/navigation, unified directory/image browser, and host-scoped recents to stable.
- Adds bounded Rust tool composition with native/MCP dispatch, schema validation, permissions, cancellation, and visible child-call traces.
- Adds Fast Host invites/deep links, unified server controls, recovery/leave workflows, and persistent-host readiness checks. Improves hosted-family authorization, revocation restoration, namespace continuity, and ordinary/Fast transport contracts.
- Improves remote workspace restoration and document hydration. Explicit directory selection targets the existing terminal, preserves drafts, defers busy-shell operations, and waits for host-observed cwd confirmation; input remains blocked after dispatch until trusted completion is known.
- Adds opt-in `appearance.splash-auto-animate` (off by default), preserves click-triggered wordmark effects, and improves native catalog-picker loading states without dropping drafts or search queries.
- Improves response-footer/stream presentation, activity indicators, pointer ownership, Git actions and diff controls, composer interaction, and file-tree dragging. Updates README links to hosted documentation.

Fast Host gives trusted participants host-user access and is not a sandbox. Remote live directory control currently requires integrated Linux bash/zsh; uncertain completion intentionally stays gated rather than accepting unsafe submissions. Native first-terminal directory following and split isolation are preserved; browser ambient shell cwd does not automatically re-root the workspace. Servo and CEF browser workers remain separate experimental components and are not packaged.

This is a stable production release, available through plain `neoism update` after all required platform builds and packaging checks succeed.

## [0.7.126-nightly.20261015.2] - 2026-10-15

### Directory control, remote hydration, and interaction fixes

- Improves workspace restoration and remote attachment retries, distinguishes scoped inventories from authoritative trees, preserves endpoint ownership, and restores connection-local subscriptions without publishing a guest's workspace selection.
- Hydrates remote code and Markdown documents through their owning workspace's live daemon connection, with activation/attachment refreshes and ordinary/Fast transport contract coverage.
- Applies explicit project/directory selections to the existing focused or primary backing terminal, preserves composer drafts, defers busy-shell operations, and waits for host-observed cwd confirmation before submissions resume.
- Adds correlated PTY directory-control requests with capability/session/scope checks and literal path handling. Remote live control currently supports integrated Linux bash/zsh only; unsupported shells/platforms fail closed.
- Improves cursor ownership, Markdown handle hit-testing, pane containment, tool pointer feedback, and trailing conversation activity indicators.

Native first/root-terminal directory following and split isolation are preserved. Browser ambient shell cwd updates do not automatically re-root the workspace; explicit directory selection uses the confirmed control flow. This is an opt-in nightly: use `neoism update --nightly`. Stable Latest remains v0.7.125, Fast Host is for trusted participants, and browser-engine workers remain unpackaged.

## [0.7.126-nightly.20261015.1] - 2026-10-15

### Project conversations and unified navigation

- Adds project-grouped conversation navigation, global pins, activity ordering, folder collapse/expand, and independent paginated chat lists with retry and stale-request invalidation.
- Adds a shared conversation navigator with project, title, and message search, endpoint-aware opens, and saved-project discovery across desktop and browser hosts.
- Unifies directory and image browsing for workspace selection, Agent execution-directory changes, and attachments, including daemon-backed joined/web browsing and host-scoped recents.
- Improves composer hit targets, cursor behavior, occlusion handling, and blank-draft directory selection without creating a session.
- Adds shared vector wordmark animations and carries font-license files into source packaging.
- Includes the branch checkpoint's Agent submission/activity, provider onboarding, React composer, and file-tree dragging fixes. Preserves first-terminal shell directory following, explicit picker selections, and split-terminal isolation.

This is a real opt-in nightly release. Use `neoism update --nightly`; stable Latest remains v0.7.125. Fast Host is for trusted participants, not a sandbox. Browser-engine workers remain separate experimental components and are not packaged.

## [0.7.126-nightly.20261014.1] - 2026-10-14

### Hosted conversation access and connection startup

- Adopts only complete eligible conversation families into a hosted workspace; out-of-root historical tasks keep their family private without blocking unrelated eligible conversations. Ownership conflicts remain atomic failures.
- Restores local access after authoritative host revocation, preserves namespace continuity on rehosting, and checks session authorization for child routes and linked artifacts.
- Starts ordinary persistent hosts through the running desktop's standalone implementation rather than a potentially stale sibling executable. Verifies nonce/protocol/endpoint readiness and persists sidecar metadata before reporting success.
- Moves host revival off the render thread, preserves persistent host lifetime, and adds bounded startup diagnostics with credential redaction and owned-child cleanup on failed startup.
- Distinguishes ordinary Hello-only WebSocket authentication from explicitly identified Fast Host Bearer upgrades; rejected Fast authentication never downgrades. Includes headless real-router transport contract fixtures and hosting/access regression tests.

This is a real opt-in nightly release: use `neoism update --nightly`. Stable Latest remains v0.7.125. Fast Host is not a sandbox and is intended for trusted participants. Browser-engine workers remain separate and are not packaged.

## [0.7.126-nightly.20261013.2] - 2026-10-13

### Hosting reliability and Agent presentation

- Adds a headless desktop workspace-daemon entry path, versioned nonce/address readiness acknowledgements, bounded startup diagnostics, authenticated WebSocket forwarding, and reuse of the local Agent service instead of competing database ownership.
- Improves Fast Host progress notifications, ready-dialog invite copying, picker/modal coordination, connection failure handling, and shutdown/session cleanup.
- Adds independent response-footer reveal and motion state so completion metadata does not replay answer text. Preserves reader positions and cancels inappropriate footer replay during history navigation and user gestures.
- Renders composition child calls as typed tool rows with bounded retained output/metadata, stable identities, and independent expansion while retaining parent source/results. Interrupted or legacy records identify unavailable/truncated output explicitly.
- Refactors standalone daemon startup into a shared runner while preserving normal bootstrap, persistence, signals, and bounded shutdown. Includes focused hosting, composition, and response-footer regression coverage.

This is a real opt-in nightly release. Use `neoism update --nightly`; stable Latest remains v0.7.125. Fast Host remains for trusted participants and is not a sandbox. Browser workers remain separate experimental components and are not packaged in this release.

## [0.7.126-nightly.20261013.1] - 2026-10-13

### Tool composition, server invites, and Git controls

- Adds a bounded Rust tool-composition interpreter with Oxc parsing, native/MCP dispatch, schema validation, permissions, cancellation, and visible call traces. Includes cross-platform interpreter CI and integration/confinement tests.
- Adds temporary Fast Host servers, authenticated invite/deep-link workflows, TLS forwarding, connection recovery, leave handling, and a unified server modal. Fast Host is not a sandbox: guests' shells and agents execute with the host user's access. Only invite trusted participants and review provider/MCP credential exposure before hosting.
- Adds Git actions dropdown controls and improves panel/diff scrolling, Agent diff presentation, and modal/palette interaction.
- Improves Linux startup activation and registers invite URI handling in desktop and Windows installation metadata.
- Preserves first-terminal directory following, per-model Codex budgets, readable MCP titles, and Logan Settle's Windows fix and contributor credit. Keeps the cleaned contributor history and browser-worker packaging boundaries intact.

This is a real opt-in nightly release with platform artifacts, not a dry run. Use `neoism update --nightly`; stable Latest remains v0.7.125. Servo and CEF browser workers are not built or packaged in this release. Native cross-platform hosting behavior remains subject to platform validation.

## [0.7.125] - 2026-10-12

### Transcript stability, draft scrolling, and provider correctness

- Improves logical reader anchors and lazy timeline measurement so historical height corrections do not masquerade as live output or cause false follow-bottom motion. Includes desktop, shared, and WASM handling.
- Adds independent wheel-scrolling viewports for multiline Agent drafts and terminal composers, preserving manual positions while restoring caret visibility after edits and navigation.
- Fixes Anthropic initial thinking content and thinking-token updates, groups parallel tool results before accompanying media, and preserves replay/compaction ordering.
- Clarifies native-first file-tool guidance while retaining shell fallbacks when native tools cannot perform an operation.
- Adds experimental inline Chromium artifact source and a browser-neutral worker facade, with content-height reporting, fitted geometry, theme preservation, input/focus routing, and stale-frame barriers. Live CEF rendering requires a separately installed matching worker and runtime; this release does not package or validate CEF across platforms.
- Retains experimental Servo source improvements without building or packaging Servo. Preserves first-terminal directory following, model-specific Codex budgets, readable MCP labels, and Logan Settle's Windows upgrade fix and contribution credit.

This is a stable production release. Browser-engine workers remain separate experimental components; the ordinary platform packages do not contain them.

## [0.7.124] - 2026-10-10

### Windows updates and readable tool activity

- Includes Logan Settle's Windows MSI upgrade fix: normal installation selects features before a single bounded repair fallback, with payload verification, separate repair logs, and reboot/failure safeguards.
- Replaces generic MCP execution headers with readable service-and-tool titles such as `Firecrawl Search`. A generic formatter handles new services, duplicate prefixes, and identifier separators without company-specific rules; arguments and output are not exposed in headers.
- Applies the same title policy across shared/native/WASM and React timelines, with status, discovery, and malformed-input regression coverage.
- Adds Logan Settle's contributor credit and preserves his original commit authorship. Removes historical Claude co-author trailers from the default branch without changing source trees or published release tags.

This is a stable production release. First-terminal directory following and Codex model-specific budgeting are preserved; experimental Servo runtime remains excluded.

## [0.7.123] - 2026-10-10

### Codex model-specific context limits

- Replaces the blanket 272k Codex OAuth ceiling with selected-account, model-specific discovery metadata. Each model automatically uses its advertised maximum context, falling back to its advertised default and then a conservative 272k window when metadata is unavailable.
- Resolves usable input from the advertised effective context percentage, preserving smaller explicit user limits. Models advertising 872k total context and 95% allowance resolve to 828,400 input tokens before the server's existing additional reserve.
- Keeps picker and generation/compaction limits consistent with the selected authentication connection and actual wire model ID, without borrowing API or Copilot context limits.
- Bounds explicit automatic-compaction thresholds to the known usable budget and adds malformed-metadata, alias/mode, auth-path, and input-budget regression coverage.

These capacities are backed by model discovery metadata and local tests, not live near-limit request validation. API-key model limits remain separate. First-terminal directory following and release-time Servo exclusion are preserved.

## [0.7.122] - 2026-10-09

### Workspace workers, Agent activity, and rendering

- Adds cloud workspace-worker lifecycle libraries, generation fencing, reconciliation, signed bootstrap credentials, and authenticated readiness/connection grants. Cloud host/runtime deployment and production worker-image validation remain separate infrastructure responsibilities; this release does not launch a public hosted service.
- Adds cloud host/runtime OpenAPI contracts, TypeScript clients, refreshed-token HTTP namespaces, worker CLI support, and integration documentation.
- Replaces the per-tool execution-provider abstraction with workspace-worker/controller execution. Rust embedders using `ExecutionProvider`, `with_execution`, or `HostedAttestation` must migrate to the worker APIs.
- Improves root/child catalog activity, Task follow-up context, scoped connectors, viewed-conversation highlighting, and split-pane focus across desktop, daemon, and web.
- Updates OpenAI/Responses reasoning compatibility and Codex subscription-limit handling without increasing smaller model ceilings.
- Fixes generated-image rows with empty or filtered text, compaction reasoning presentation, reopened tool-trace scrolling, Agent text contrast, sidebar state during configuration reload, footer layout, and rounded-card clipping.
- Includes renderer batching, CPU rendering, and font fixes. Preserves first-terminal directory following, split-terminal isolation, and release-time Servo exclusion.

This is a stable production release, available through plain `neoism update` after the full platform matrix passes. Experimental Servo runtime is not built or packaged.

## [0.7.121] - 2026-10-08

### Search, conversation following, and native appearance

- Adds resumable file reads and query-bound grep pagination with bounded output, Unicode-safe continuation, stale-cursor checks, cancellation, and explicit case/mode handling.
- Smooths live Agent stream-follow while preserving manual scroll positions, tool-expansion anchors, and interruption by user input; history loading no longer behaves like new live output.
- Improves activity placement above the composer, wrapped status geometry, background-task interaction, and generated-image hydration.
- Adds a standalone native background picker with installed backgrounds, explicit images, pack inheritance, previews, and transactional persistence without changing the active Mash Up Pack.
- Supports translucent panel backgrounds while preserving foreground content, fixes style-only Lua configuration patches, and updates appearance documentation.
- Fixes modal preview-image layering and Vulkan multi-layer image handling, and improves web animation redraw parity.
- Adds host-path and emoji-presentation regression coverage. Retains first-terminal directory following, split-terminal isolation, and the release-time Servo exclusion guard.

This is a stable production release, available through plain `neoism update` after all Linux, macOS, and Windows release builds and packaging checks succeed. Experimental Servo runtime is not built or packaged.

## [0.7.120] - 2026-10-08

### Agent UI, tools, and workspace reliability

- Adds animated tool activity, streamed output reveal, smooth expansion transitions, and motion-aware diff/todo widgets while respecting the animation setting and viewport visibility.
- Groups adjacent read/search tools only when the server identifies them as part of the same model-response batch, preserving that identity across desktop, daemon, and web history.
- Makes Task rows open child transcripts and preserves navigation to completed or restored subagents without marking them active.
- Improves usage-picker loading, usage labels, footer branch fitting, and resize/DPI-dependent chrome and status-bar layout.
- Fixes scoped indexed search to honor literal directory names, include/exclude filters, search modes, and limits.
- Promotes the nightly frame-pacing, text-cache, avatar-geometry, streaming-text, tool-row, Codex usage, and Mash Up Pack improvements to stable. Retains the first-terminal directory-following hotfix and split-terminal isolation.
- Keeps experimental HTML/Servo source available without building or packaging the Servo runtime in the release stack. The CI dependency guard remains enabled.

This is a stable YOLO release, available through plain `neoism update` after all Linux, macOS, and Windows release builds and packaging checks succeed.

## [0.7.119-nightly.20261007.2] - 2026-10-07

### Fix first-terminal directory following

- Restores workspace and Explorer directory updates when the first/root terminal changes directory. The previous nightly incorrectly returned the cached workspace root before checking the shell's current directory.
- Keeps split terminals from re-rooting the workspace and preserves joined-workspace host-root behavior.
- Adds regression coverage for repeated first-terminal directory changes, split-terminal isolation, and missing-cwd fallback.
- Servo runtime remains excluded from release builds and packaging, with the existing CI dependency guard retained.

This is a real opt-in nightly release. Use `neoism update --nightly`; plain `neoism update` remains on stable.

## [0.7.119-nightly.20261007.1] - 2026-10-07

### Native Agent UI and frame pacing

- Fixes overdue redraws waiting an extra refresh interval, removes repeated workspace/Git filesystem probes on cache hits, and stops search watchers from feeding back on Neoism's own logs while preserving live workspace indexes.
- Reuses composer/message wrapping, text measurements, and static avatar geometry without disabling visible animations; adds frame-time percentiles and diagnostics for event-loop work and Vulkan waits.
- Adds streaming text reveal, compact tool rows, Codex usage inspection, and Agent navigation/rendering improvements.
- Expands Mash Up Pack background effects and refreshes the terminal splash layout.
- Includes experimental inline HTML artifact and Servo worker source behind explicit opt-in features; the experimental browser worker is not part of the default release stack.
- Retains the stable Windows Lua startup/error-unwinding fix and its release smoke test.

This is a real, opt-in nightly release with production platform artifacts, not a workflow dry run. Use `neoism update --nightly`; plain `neoism update` remains on stable. Assets become public only after the Linux, macOS, and Windows release matrix succeeds. Sustained 144 Hz has not been established by an end-to-end before/after benchmark.

## [0.7.118] - 2026-10-04

### Fixed

- Fixes the Windows release-only startup crash reporting "panic in a function that cannot unwind". Lua callback errors use Windows SEH unwinding; the release profile now preserves unwinding so those errors can be handled instead of aborting the desktop or Agent Lua runner.
- Retains the 8 MiB Windows desktop stack reserve introduced in 0.7.117 for graphics adapter initialization.
- Adds an actual release-executable Lua regression check to both Windows release workflows, covering callback errors, Lua `pcall`, execution-budget errors, and continued VM use. The check reproduces the crash with the old abort profile; a normal Rust test harness would mask that profile difference.

This is a stable release with the full desktop, workspace daemon, agent, and Agent Lua runner payloads for Windows, macOS, and Linux.

## [0.7.117] - 2026-10-04

### YOLO — Windows startup fix

- Fixes a reproduced Windows startup stack overflow during native graphics adapter enumeration by increasing the desktop executable's main-thread stack reserve from 1 MiB to 8 MiB. Stack pages remain committed on demand.
- Applies the linker setting only to the Windows desktop executable, with target-aware MSVC and GNU flags. Other platforms and helper executables are unchanged.

This is a stable release, available through plain `neoism update` after all platform builds and packaging checks succeed.

## [0.7.113-nightly.20261002.1] - 2026-10-02

### Mash Up Packs and plugin effects

- Adds atomic Mash Up Pack activation with reversible theme/font baselines and pack-scoped desktop editor Lua selection.
- Adds the Lucid Blocks showcase with a plugin-defined vector-particle effect: every Agent composer edit emits an independently seeded bird while Rust owns bounded physics, rendering, and retirement.
- Adds capability-gated `neoism.effect.emit`, privacy-safe composer revision metadata, and exact-owner validation without exposing draft text or running Lua on input/render threads.
- Fixes Agent New Chat keyboard navigation, child-to-main pointer switching, and stale workspace ownership reconciliation.

This is an opt-in prerelease. Use `neoism update --nightly`; plain `neoism update` stays on stable. Nightly assets become visible only after the full Linux, macOS, and Windows matrix succeeds.

## [0.7.112-nightly.20261002.1] - 2026-10-02

### Open plugin platform

- Adds sandboxed editor Lua packages, isolated Agent Lua packages, managed package discovery, transactional activation, capabilities and grants, retained plugin UI, commands, diagnostics, decorations, LSP, Tree-sitter, tasks, debugging, Git, Agent tools, providers, routes, hooks, prompts, context, MCP, and custom message parts.
- Keeps Rust authoritative for rendering, input, synchronization, processes, transport, mutations, and GPU work; Lua callbacks remain isolated and event-driven.
- Fixes editor panel registration, startup failure visibility, Agent plugin-generation acquisition, web/WASM plugin command routing, and idle plugin state polling.
- Ships and validates the Agent Lua runner across Linux, macOS, Windows MSI, source/download installers, transactional updaters, macOS bundles and DMGs, and Docker.

This is an opt-in prerelease. Use `neoism update --nightly`; plain `neoism update` stays on stable. Nightly assets become visible only after the full Linux, macOS, and Windows matrix succeeds.

## [0.7.106-nightly.20260917.2] - 2026-09-17

### Nightly validation fix

- Includes the same feature preview as nightly `.1`, with the Windows MSI validation corrected to compare its numeric installer version separately from the full nightly executable version. Exact binary-version and payload-hash checks remain enforced.
- Nightly `.1` stays an unpublished draft; its tag is not moved.

This is an opt-in prerelease. Use `neoism update --nightly`; older Linux/Windows builds can bootstrap with `neoism update --target-version v0.7.106-nightly.20260917.2`. Older macOS bundles should use the DMG once. Plain `neoism update` stays on stable.

## [0.7.106-nightly.20260917.1] - 2026-09-17

### Nightly preview

This is an opt-in prerelease, not the latest stable release. `neoism update --nightly` installs the latest published nightly; plain `neoism update` stays on stable. Older Linux/Windows builds can bootstrap with `neoism update --target-version v0.7.106-nightly.20260917.1`. For an older macOS app bundle, install this release's DMG once, then use `--nightly` for subsequent updates.

- Markdown tables, source/caret layout, links, code-fence pairing, spelling, Notes navigation, and context-menu fixes.
- Drawing creation, world-space text scaling and wrapping, resize behavior, and drag selection.
- Agent GUI/mobile improvements, browser computer-use work, MCP handling, and provider/compaction updates.
- Workspace reconnect and live-message synchronization fixes.
- Notebook creation remains disabled; existing notebook documents remain supported.

Nightlies may contain regressions. Platform assets are published together only after the full Linux, macOS, and Windows matrix succeeds.

## [0.7.62] - 2026-08-27

### Fixed

- Guests in a joined workspace now appear in the transcript under their
  presence name instead of `local-operator` or a device id; the
  credential subject remains the authorization and audit identity.
- Joined agent panes adopt the host's configured model and thinking
  variant instead of showing "server default": session metadata now
  flows through the event stream, and retargeting a pane to a host
  re-hydrates its configuration defaults.

## [0.7.61] - 2026-08-27

### Fixed

- Fixed watched sessions freezing while the activity pill kept moving.
  Three mechanisms were closed: transcript snapshots no longer run on the
  SSE reader thread (a slow store read was stalling token delivery for
  its whole duration), the scoped event stream caches foreign-session
  verdicts instead of walking storage per event, and a lagged event
  subscriber is disconnected for clean reconnect recovery instead of
  continuing with a hole in its timeline. Two client-side watchdogs
  remain as safety nets: a dead-socket detector and a stalled-stream
  force-resubscribe with full reconciliation.
- Fixed joined workspaces failing with daemon-credential errors after a
  token rotation: every place a daemon token is signed or compared (the
  websocket handshake, the agent proxy, credential minting, and agent
  verification) now treats the on-disk token as the live trust root with
  the startup environment as fallback.

### SDK and API

- Every message part now has a typed schema in the OpenAPI contract:
  discriminated part union, status-discriminated tool states, and typed
  step-finish token usage and cost. Part events carry the typed part.
- Live events carry a wire-monotone sequence (durable rows persist the
  same value), fixing SDK event streams that previously dropped every
  event after the first; the SDK dedupes by event id and its event
  subscription yields the typed union.
- Added a runnable headless embedding example and handbook coverage for
  embedding, hosted multi-tenant authentication, and API stability.

## [0.7.60] - 2026-08-27

### Fixed

- A watched agent session no longer freezes after a provider-overload
  retry. The event-stream reader now detects a dead connection (45
  seconds without server keep-alives), reconnects, and reconciles the
  transcript — live token streaming resumes without closing and
  reopening the session.
- Retried responses no longer double their text: the retry's message
  reset is honored so re-streamed tokens replace the failed partial
  reply instead of appending to it. Late empty snapshots outside a
  retry still never regress streamed text.
- Failed release build legs now save their compile caches, so release
  retries start warm.

## [0.7.59] - 2026-08-27

This release ships the Agent V2 replatform: the agent server is now a
plugin-first platform with one versioned API, one ordered event bus, a
third-party plugin runtime, and a typed TypeScript SDK.

### Agent V2 platform

- Rebuilt the agent server around internal plugins: providers, tools, agents,
  MCP, LSP, PTY, VCS, workflows, semantic search, configuration, and the
  system prompt all load as plugins in immutable per-workspace generations
  that reload live when configuration changes.
- Every route is served through `/v2/` and described by a committed OpenAPI
  document; a parity test keeps plugin-dispatched routes and the spec in
  lockstep.
- Replaced the split live/durable event channels with one ordered event bus:
  snapshots and deltas broadcast synchronously in publish order, ending
  freeze-then-double-stream artifacts and out-of-order thinking cards during
  live streams.
- Restored real-time token streaming cadence end to end.
- The session coordinator is the sole in-memory authority on run ownership;
  plugin session access is descriptor-validated.
- Plugin generations retire only after active leases release, so in-flight
  requests never race a configuration reload.
- The Agent supervisor starts with the workspace daemon, and persisted Agent
  settings project into V2 configuration.

### Third-party plugins

- Added the serve-plugin runtime: long-lived `neoism-plugin/2` processes that
  register tools, hooks, and event subscriptions over newline-delimited JSON
  stdio.
- Plugins load from a command, a local entry file, or an npm package; npm
  installs happen in the background and the generation rebuilds live when the
  install completes.
- A failing plugin degrades with a visible reason instead of failing the
  workspace.
- Added the `@neoism/plugin` authoring package (`definePlugin`/`runPlugin`)
  with an SDK client wired to the host server.
- Windows resolves npm and batch shims through `cmd /C` with PATHEXT-aware
  executable resolution.

### SDK and typed events

- Typed the V2 event stream: all 34 published event types form a
  discriminated union in the OpenAPI document, exhaustively tested against
  the server's event vocabulary.
- The TypeScript SDK yields that typed union from its event subscription,
  with automatic reconnect and a sequence cursor that deduplicates replays.
- Session, message, artifact, permission, question, provider, catalog, and
  plugin operations are all exposed through the generated typed client.
- Added a version-locked npm publish pipeline for the SDK packages.
- The desktop and shared frontends now consume `neoism-agent-core` types
  directly for event classification and turn assembly.
- Added TLS to the desktop agent transport for `https://` servers.

### Transcript search

- Session search in the agent side panel now searches full transcripts, not
  just titles: matching excerpt chunks render under each session,
  word-wrapped to the panel width.
- Every occurrence of the search terms highlights inside the excerpts.
- Semantic ranking blends in when an embeddings provider is configured;
  keyword search works without one.
- Multi-word searches fall back to per-term matches when no single message
  contains every word.

### Fixed

- New agent responses no longer inherit the previous response's execution
  timer: quiescence settles at queue-worker exit, exempts the admitting
  prompt's own worker, and reconciles leaked `running` run rows that
  silently blocked executions from ever finishing.
- Manual compaction durably finishes its run record instead of leaking a
  permanently running row.
- Transcript search no longer fails when plugin routes deliver numeric query
  parameters as strings.
- Subagent activity status, timing, and live token streaming stabilized;
  live agent timelines stay chronological and reasoning order survives
  metadata arrival.
- Notes vault tests no longer race process-global state.

### Documentation

- Documented the V2 platform in the bundled handbook: new Server and API,
  Plugins, and SDK pages, an architecture overview, and refreshed Configure,
  Tools, and MCP pages.
- GitHub releases now carry these notes automatically from the changelog.

## [0.7.55] - 2026-08-24

### Added

- Added scheduled agent workflows loaded from project or global `workflow/` and
  `workflows/` directories.
- Added one-time, hourly, daily, weekly, monthly, and interval schedules with
  local or IANA timezones, DST handling, month-end clamping, and missed-run
  coalescing.
- Added workflow activation, pausing, manual runs, previews, diagnostics,
  durable run history, overlap prevention, and filesystem hot reload.
- Added workflow API routes and OpenAPI definitions for listing, inspecting,
  activating, pausing, running, previewing, and reading history.
- Added unattended workflow permission policies with explicit allow and deny
  patterns. Interactive permission requests are denied instead of blocking a
  scheduled run indefinitely.
- Added a bundled Scheduled Workflows guide and linked it from the Neoism Agent
  documentation.
- Added a rectangular presence-avatar rendering primitive for future shared
  presence surfaces.

### Changed

- Redesigned the agent side-panel usage display as a compact System 7-style
  context meter.
- Token totals in the side panel now use the mode indicator's rainbow scramble
  transition when their values change.
- Clicking the side-panel usage meter now opens the complete input, output,
  cache, reasoning, cost, and model breakdown on desktop and web.
- The global status line remains free of token-usage UI.
- Each subagent now notifies its parent immediately when that child finishes,
  without waiting for sibling agents. Workflows that need all results can make
  that waiting policy explicit in their prompt.
- Reused subagent sessions can report each later execution independently.
- Local MCP servers now reconnect after process failure, restart when relevant
  configuration changes, and shut down when disabled or removed.
- MCP discovery now reconciles stale runtime state before listing tools.

### Fixed

- Made subagent completion delivery durable and exactly once per logical child
  execution using generation identities, stable message IDs, and serialized
  child and parent reconciliation.
- Prevented duplicate or quadruple subagent completion notifications from
  wrapper, queue-idle, abort, restart, and concurrent sibling races.
- Prevented queued follow-ups from publishing stale wrapper results; one final
  completion is emitted after the queued drain finishes.
- Delayed completion acknowledgement until the runtime notification is durably
  appended to parent history, while keeping crash recovery idempotent.
- Repaired legacy and malformed persisted subagent completion metadata without
  panicking the agent server or duplicating notifications.
- Prevented late permission request and reply cleanup from resurrecting a
  finished subagent in the sidebar. Genuine task continuations still reactivate
  the child normally.
- Fixed streaming conversation teleports while reading above the bottom by
  replacing ambiguous message-ID anchors with stable source and content
  identities.
- Fixed timeline anchoring across duplicate or empty IDs, optimistic-to-durable
  ID transitions, grouped rows, history prepends, tail appends, row removal,
  and active wheel motion.
- Assigned optimistic user prompts their outbound message IDs before display
  and reconciled identical prompt text one-to-one.
- Made scheduled-run claiming and schedule-cursor advancement atomic for SQLite
  and Turso, preventing a crash from repeating a scheduled occurrence and its
  possible side effects.
- Added bounded MCP process shutdown and exact failed-runtime invalidation.

### Tests

- Added and expanded coverage for workflow parsing, validation, recurrence,
  timezones, DST, permissions, execution directories, hot reload, atomic run
  claims, and restart recovery.
- Added concurrency and recovery coverage for immediate, repeated, and
  exactly-once subagent completion delivery.
- Added desktop and shared regressions for permission terminal locks, optimistic
  prompts, stable timeline anchors, wheel targets, usage animation, hit targets,
  and details presentation.
