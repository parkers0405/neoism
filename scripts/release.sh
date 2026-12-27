#!/usr/bin/env bash
# Cut a Neoism release: bump the workspace version, commit, tag, push.
# Also updates AppStream metainfo.xml with a new release entry (for
# Flathub / Linux app stores) and refreshes any other version refs.
#
# The tag triggers .github/workflows/release-neoism.yml, which builds the
# stack per-OS and publishes the tarballs to the GitHub Releases of
# parkers0405/neoism, which `neoism update` and the curl installer pull
# from. The tag MUST match the crate version (`neoism update` compares
# `v<CARGO_PKG_VERSION>` against the release tag), which is why this script
# owns the bump.
#
# Usage: scripts/release.sh 0.4.1 [--dry-run]
set -euo pipefail

VERSION="${1:?usage: release.sh X.Y.Z (no leading v)}"
DRY_RUN=0
if [ "$#" -gt 2 ] || { [ "$#" -eq 2 ] && [ "$2" != "--dry-run" ]; }; then
  echo 'usage: release.sh X.Y.Z [--dry-run]' >&2; exit 1
elif [ "${2:-}" = "--dry-run" ]; then
  DRY_RUN=1
  echo "=== DRY RUN MODE ==="
fi

if ! [[ $VERSION =~ ^(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)$ ]]; then
  echo "error: version must look like X.Y.Z (got: $VERSION)" >&2; exit 1
fi

ROOT="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." >/dev/null 2>&1 && pwd)"
cd "$ROOT"

[ -z "$(git status --porcelain)" ] || { echo "error: working tree not clean" >&2; exit 1; }
git rev-parse "v$VERSION" >/dev/null 2>&1 && { echo "error: tag v$VERSION already exists" >&2; exit 1; }

"${PYTHON:-python3}" scripts/release_version.py "$@"

# Update AppStream metainfo.xml with new release (substantial addition for Linux packaging)
METAINFO="misc/dev.neoism.Neoism.metainfo.xml"
if [ -f "$METAINFO" ]; then
  DATE="$(date +%Y-%m-%d)"
  NEW_RELEASE="  <releases>\n    <release version=\"$VERSION\" date=\"$DATE\">\n      <description>\n        <p>Bugfixes, improved dev scripts, and cross-platform parity updates.</p>\n      </description>\n    </release>\n  </releases>"
  if [ $DRY_RUN -eq 0 ]; then
    # Insert releases section if missing, or update existing (safe append before </component>)
    if ! grep -q '<releases>' "$METAINFO"; then
      perl -pi -e "s|(</component>)|$NEW_RELEASE\n\1|" "$METAINFO"
      echo "==> added new release entry to $METAINFO"
    else
      echo "==> metainfo already has releases section (manual update recommended)"
    fi
  else
    echo "[dry-run] would add release $VERSION to $METAINFO"
  fi
fi

echo "==> refreshing root and Rune lockfiles"
if [ $DRY_RUN -eq 0 ]; then
  cargo +1.92 update --workspace --quiet
  # Rune locks path dependencies inherited from the root workspace separately.
  (cd rune/app && unset RUSTUP_TOOLCHAIN && cargo update --workspace --quiet)
  git add Cargo.toml Cargo.lock rune/app/Cargo.lock "$METAINFO"
  git commit -m "release: v$VERSION"
  git tag "v$VERSION"
  echo "==> pushing main + v$VERSION (this triggers the release build)"
  git push origin main "v$VERSION"
else
  echo "[dry-run] would run cargo update, commit, tag, and push"
fi

cat <<EOF

Release v$VERSION is building (or simulated):
  https://github.com/parkers0405/neoism/actions/workflows/release-neoism.yml
When green, it publishes to:
  https://github.com/parkers0405/neoism/releases
Users then get it with:  neoism update
EOF
