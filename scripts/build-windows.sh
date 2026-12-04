#!/usr/bin/env bash
# Cross-build the Windows installer (NSIS, unsigned) from macOS or Linux.
# Needs: rustup target x86_64-pc-windows-gnu, mingw-w64, nsis (makensis), pnpm.
# Usage: scripts/build-windows.sh [target-triple]   (default x86_64-pc-windows-gnu)
set -euo pipefail
root="$(cd "$(dirname "$0")/.." && pwd)"
triple="${1:-x86_64-pc-windows-gnu}"
# mingw's dlltool cannot handle spaces in paths.
if [ -z "${CARGO_TARGET_DIR:-}" ] && [[ "$root" == *" "* ]]; then
  export CARGO_TARGET_DIR="$HOME/.cache/tandem/target"
fi
"$root/scripts/build-helper.sh" release "$triple"
(cd "$root/apps/desktop" && pnpm tauri build --target "$triple" --bundles nsis)
bundle="${CARGO_TARGET_DIR:-$root/target}/$triple/release/bundle/nsis"
echo "installer → $(ls "$bundle"/*-setup.exe)"
