# Configuration and local storage

`config.json` accepts comments and trailing commas. Use Settings or edit the file, then restart the app to pick up all changes. `mcp.json` describes integrations. Skills and user-provided images belong with configuration, not in the cache.

## Default locations

| Platform | Configuration | Persistent state | Agent cache |
| --- | --- | --- | --- |
| macOS | `~/.config/neoism` | `~/.local/state/neoism` | `~/.cache/neoism` |
| Linux | `~/.config/neoism` | `~/.local/state/neoism` | `~/.cache/neoism` |
| Windows | `%LOCALAPPDATA%\neoism` | `%LOCALAPPDATA%\neoism\state` | `%LOCALAPPDATA%\neoism\cache` |

Windows uses the OS local application data folder, not the roaming profile or the shell's `HOME`. An existing `config.json` at the former profile location is still recognized when the redirected location has none. On Linux, absolute `XDG_CONFIG_HOME` replaces `~/.config`. On Linux and macOS, absolute `XDG_STATE_HOME` and `XDG_CACHE_HOME` replace the corresponding base directories; Neoism appends `neoism`.

`NEOISM_CONFIG_HOME` names the exact config directory. An explicit profile defaults to `state/` and `cache/` inside that directory to avoid mixing profiles. `NEOISM_STATE_HOME` selects an absolute state directory and `NEOISM_AGENT_CACHE_DIR` selects the agent cache directly. Set the same overrides for the desktop, agent and daemon. A daemon's explicit `--state-dir` or `NEOISM_STATE_DIR` still takes precedence for its snapshot. `NEOISM_RUNE_STATE_PATH` overrides the window recovery file.

## Docker hosts

The daemon and cloud worker images use `/var/lib/neoism`. The Compose `server` profile runs the agent and daemon together under `/var/lib/neoism-serve` in the `neoism-serve-state` volume. The project is a separate bind mount at `project/`. The agent starts in that project. The container exits if either process stops so Compose can restart the pair.

Under the appropriate root, `config/` is the Neoism configuration directory (including `mcp.json`, plugins and skills), `state/neoism-agent/` holds agent state and provider credentials, `data/` is the data base directory, and `cache/` is disposable. Back up the project and durable volumes separately. Do not share state volumes between tenants. Node.js and npm are included; external MCP executables must be installed inside the container. Mac-only tools cannot run directly on a Linux host.

The standalone `neoism-agent serve` process reads `config/agent/agent.json` and project `.agent/agent.json`. Its installation workflows live in `config/agent/workflows/`; project definitions live in `.neoism/workflows/` inside the mounted workspace. Keep both the project and the state volume: scheduler activation and run history live in the agent database, not the Markdown. Older Compose server volumes with a database in `.local/state/neoism` continue using it when no new database exists.

The `server` profile and worker entrypoint set `NEOISM_AGENT_STARTUP_WORKSPACE` to initialize the mounted workspace without waiting for a desktop connection. This does not activate paused workflows or change permissions. Managed workers do not support scheduled shell actions, existing-chat targets or the local MCP event listener. Scheduling requires a running agent and a valid worker binding.

## Desktop and mobile

```json
{
  "appearance": { "theme": "neoism_dark", "fonts": { "size": 20 } },
  "chat": { "width": 60, "show-title": true, "input-bar": "unified" },
  "ui": { "status-bar": true, "workspace-tabs": true },
  "developer": { "enable-fps-counter": false },
  "mobile": {
    "theme": "neoism_light",
    "font-size": 21,
    "background-image-disabled": true
  }
}
```

iOS reads its **own** `Library/Application Support/Neoism/config.json` in the app sandbox. Pairing does not sync the Mac's file. The phone uses `mobile.theme`, `mobile.font-size`, `mobile.background-image` and `mobile.background-image-disabled`. Desktop zoom writes `appearance.fonts.size`; the desktop background uses `ui.window.background-image` and `ui.window.background-image-disabled`. New desktop imports go to `assets/backgrounds/`. Existing `bg/` images remain discoverable so absolute wallpaper paths keep working.

## Neo, plugins and workflows

The host stores Neo's name in `neo.name` and visual settings in `neo.appearance` in `config.json`. Phones follow the paired host's identity without receiving its full configuration. On upgrade, the host imports `neo-avatar.json` only if the `neo` section is absent and attempts to archive the original in `migrations/`. Window recovery and model favorites move from `rune/` to `desktop/` under state. Migration backups are not required on a fresh installation.

| Feature | User config directory | Project directory |
| --- | --- | --- |
| Agent plugin package | `plugins/<package>/neoism-plugin.json` | `.neoism/plugins/<package>/neoism-plugin.json` |
| Standalone agent plugin | `plugins/<name>.ts` or `.js` | `.neoism/plugins/<name>.ts` or `.js` |
| Workflow definition | `workflows/<id>.md` for installation workflows | `.neoism/workflows/<id>.md` |
| Skill | `skills/<name>/SKILL.md` | `.neoism/skills/<name>/SKILL.md` |

Discovery does not grant a plugin permission to run. A project workflow belongs to that project; its Markdown definition is separate from scheduler history. MCP server commands are registered in `mcp.json`. A folder called `mcp/` is an optional place for custom executables or scripts, not an auto-loader.

Minister and Governor appointments are not host preferences. Each `session_cabinet` database row belongs to a session and directory. The serialized Minister record includes its name, responsibility and packed avatar (character or shape, colors and motion); the governor column identifies a Governor appointment. Both use the same visual model as Neo without sharing the host's identity.

### Local JavaScript and TypeScript plugins

Use Node 22.13+ with `node:module` type stripping support. Use a lowercase name starting with a letter, e.g. `.neoism/plugins/greet.ts` (ID `local.greet`). A directory named `greet/` can instead contain `index.ts`, `index.js` or `index.mjs`, in that order. A native `neoism-plugin.json` takes precedence. Do not reuse a plugin ID. Discovery does not evaluate JavaScript.

```ts
export default {
  tools: [{
    id: "hello",
    description: "Greet someone",
    parameters: { type: "object", properties: { name: { type: "string" } }, required: ["name"] },
    execute({ name }: { name: string }) { return `Hello ${name}` }
  }]
}
```

Export an object or an async factory receiving the initialization context. The lightweight runner supports `initialize`, `tools`, `hooks`, `events.namespaces`, `events.handler` and `shutdown`. Use a self-contained module, with erasable TypeScript syntax only. Bundle dependencies first or use the existing process SDK and explicit npm package configuration for larger plugins. This is Neoism's plugin protocol, not the OpenCode SDK.

Review the code before enabling the plugin. Use the discovered `packageRevision` and plugin ID with the existing `plugins` configuration and `options.trust` record for that workspace (`workspaceId`, `packageId`, `revision`, `scope: "workspace"`, `capabilities: []`, `executableApproved: true`). Approval permits executable code, not just configuration. Changing a script or package invalidates its revision. User-directory scripts are discovered across projects but still require workspace approval.

## Upgrade and backup

The chat-first settings schema no longer defines the old renderer and platform sections, workspace navigation and sidebars, terminal rendering and bell options, inline Git blame, minimap, agent panels, cursor trails or legacy logging controls. Old entries in hand-edited files are ignored, not erased. The shell program and arguments, keybindings, Vim mode, spellcheck, wallpaper, fonts and visual effects remain supported. Use **System > Show FPS** for the single FPS toggle (`developer.enable-fps-counter`).

Quit old clients and daemons before upgrading. Each component migrates the files it owns on first use. Legacy zoom, theme, chat layout and mobile background settings are imported into JSONC; the old files are backed up under `migrations/preferences/` in state. The previously effective zoom and layout take precedence during this one-time import. Unrelated keys and comments are preserved. Migration does not delete unknown settings from hand-edited documents or move custom MCP executables.

Back up both configuration and state. State includes `devices/` (pairing and sender identity), `servers/` (registries, locks and credentials), `desktop/` (window recovery and favorites), queued work and logs. Treat the whole state directory as private. Credentials remain file-based. Existing agent workspaces and provider credentials in `~/.local/state/neoism-agent/` can stay there to preserve stored paths. Explicit `NEOISM_AGENT_AUTH_PATH` and `NEOISM_AGENT_MCP_AUTH_PATH` take precedence. Do not publish config files containing secrets.

The agent cache holds disposable downloads and tool output. Removing it can invalidate earlier output references. Do not clear state to reclaim cache space. If a move fails or both the old and new locations already contain files, inspect both before deleting anything.