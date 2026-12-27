#!/usr/bin/env bash
# Production daemon routing contracts. No windows or public relay.
set -euo pipefail
repo_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$repo_root"
exec cargo test --locked -p neoism-workspace-daemon server::
