#!/bin/bash
# Build with Rune's pinned toolchain even when PATH points at another rustc.
# Usage: ./build.sh [cargo args...]   (defaults to `build --release`)
set -e
export PATH="$HOME/.cargo/bin:$PATH"
if ! command -v rustup >/dev/null && command -v brew >/dev/null; then
    export PATH="$(brew --prefix rustup)/bin:$PATH"
fi
cd "$(dirname "$0")"
TC="$(dirname "$(rustup which rustc)")"
export PATH="$TC:$PATH" RUSTC="$TC/rustc"
export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-${XDG_CACHE_HOME:-$HOME/.cache}/neoism-rune-target}"
# The About card names the commit a build came from.
export GIT_HASH="${GIT_HASH:-$(git rev-parse --short HEAD 2>/dev/null || echo dev)}"
# The app tests drive the real VT through dlopen, so Cargo alone doesn't build it.
# Use the release builder on fresh Actions runners. Local downloads are opt-in:
# NEOISM_TEST_GHOSTTY=1 PYTHON=python3.13 ./build.sh test (Python >= 3.11).
if [[ $1 == test && ( $GITHUB_ACTIONS == true || $NEOISM_TEST_GHOSTTY == 1 ) &&
      -z $NEOISM_GHOSTTY_VT && -z $NEOISM_GPUIX_GHOSTTY ]]; then
    NEOISM_GHOSTTY_VT=$("${PYTHON:-python3}" -B - 3>&1 1>&2 <<'PY'
import importlib, os, sys
from pathlib import Path

sys.path.insert(0, '../../scripts')
release = importlib.import_module('build-rune-release')
release.ARTIFACTS = Path(os.environ['CARGO_TARGET_DIR']).resolve() / 'ghostty-test/artifacts'
print(release.build_ghostty(), file=os.fdopen(3, 'w'))
PY
    )
    export NEOISM_GHOSTTY_VT
fi
exec "$TC/cargo" "${@:-build}" ${@:+} $( [ $# -eq 0 ] && echo --release )
