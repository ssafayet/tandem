#!/usr/bin/env bash
# Build the platform capture helper and place it where Tauri expects a sidecar binary.
# Usage: scripts/build-helper.sh [debug|release] [target-triple]
#   With no triple, builds for this machine. A Windows triple (e.g. x86_64-pc-windows-gnu)
#   builds the Windows helper, also from macOS or Linux (needs mingw-w64 for -gnu).
set -euo pipefail
root="$(cd "$(dirname "$0")/.." && pwd)"
config="${1:-release}"
triple="${2:-$(rustc -vV | sed -n 's/^host: //p')}"
out="$root/apps/desktop/src-tauri/binaries"
mkdir -p "$out"

# mingw's dlltool cannot handle spaces in paths, so Windows cross builds use a build
# folder without any when the checkout has one.
windows_target_dir() {
  if [ -n "${CARGO_TARGET_DIR:-}" ]; then echo "$CARGO_TARGET_DIR"
  elif [[ "$root" == *" "* ]]; then echo "$HOME/.cache/tandem/target"
  else echo "$root/target"; fi
}

case "$triple" in
  *-windows-*)
    flag=""
    [ "$config" = "release" ] && flag="--release"
    target_dir="$(windows_target_dir)"
    CARGO_TARGET_DIR="$target_dir" cargo build --manifest-path "$root/Cargo.toml" -p tandem-capture-windows $flag --target "$triple"
    cp "$target_dir/$triple/$config/tandem-capture.exe" "$out/tandem-capture-$triple.exe"
    echo "helper → $out/tandem-capture-$triple.exe"
    exit 0
    ;;
esac

case "$(uname -s)" in
  Darwin)
    pkg="$root/native/macos/TandemCapture"
    swift build --package-path "$pkg" -c "$config"
    bin="$pkg/.build/$config/tandem-capture"
    # A stable signing identity keeps macOS privacy grants across rebuilds.
    identity="${TANDEM_SIGN_IDENTITY:-Tandem Developer}"
    if security find-identity -v -p codesigning | grep -q "\"$identity\""; then
      codesign --force --sign "$identity" --identifier app.tandem.recorder.capture \
        --entitlements "$pkg/Support/entitlements.plist" --options runtime "$bin"
    else
      echo "warning: signing identity '$identity' not found; using ad-hoc signature (permissions may reset on rebuild)" >&2
      codesign --force --sign - --identifier app.tandem.recorder.capture "$bin"
    fi
    cp "$bin" "$out/tandem-capture-$triple"
    ;;
  *)
    echo "No capture helper for $(uname -s) yet — see docs/PORTING.md" >&2
    exit 1
    ;;
esac
echo "helper → $out/tandem-capture-$triple"
