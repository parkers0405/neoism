#!/usr/bin/env bash
# Test the resolved graphs, including transitive dependencies.
set -euo pipefail
repo_root="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$repo_root"
check_graph() {
  local graph
  graph="$(cargo tree --locked "$@" -e normal --prefix none --format '{p}')"
  if grep -E '^(sugarloaf|mlua|mlua-sys|lua-src|luajit-src|neoism-lua|neoism-terminal-core|neoism-window|neoism-notifier|neoism-proc-macros|rio|crosswords|copa) v' <<< "$graph"; then
    echo 'Retired frontend/runtime dependency found.' >&2
    return 1
  else
    # Only a clean no-match is a pass.
    [[ $? == 1 ]] || return 1
  fi
}
(cd rune/app && unset RUSTUP_TOOLCHAIN && check_graph)
check_graph -p neoism-workspace-daemon
echo 'Rune and the daemon have no retired renderer, window host, VT emulator, or Lua runtime dependencies.'
