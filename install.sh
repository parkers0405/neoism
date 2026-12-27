#!/usr/bin/env bash
# Build and install the native Linux bundle.
set -euo pipefail
repo_root="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)"
while (($#)); do
    case "$1" in
        --prefix) export NEOISM_PREFIX="${2:?missing prefix}"; shift 2 ;;
        --bin-dir) export NEOISM_BIN_DIR="${2:?missing bin directory}"; shift 2 ;;
        -h|--help) echo 'Usage: ./install.sh [--prefix DIR] [--bin-dir DIR]'; exit 0 ;;
        *) echo "Unknown option: $1" >&2; exit 2 ;;
    esac
done
exec "${PYTHON:-python3}" "$repo_root/scripts/build-rune-release.py" --install-linux
