#!/usr/bin/env bash
# Build the platform capture helper and the `tandem` command line, and place them where Tauri
# expects sidecar binaries.
# Usage: scripts/build-helper.sh [debug|release]
set -euo pipefail
root="$(cd "$(dirname "$0")/.." && pwd)"
config="${1:-release}"
triple="$(rustc -vV | sed -n 's/^host: //p')"
out="$root/apps/desktop/src-tauri/binaries"
mkdir -p "$out"

case "$(uname -s)" in
  Darwin)
    pkg="$root/native/macos/TandemCapture"
    swift build --package-path "$pkg" -c "$config"
    bin="$pkg/.build/$config/tandem-capture"
    # A stable signing identity keeps macOS privacy grants across rebuilds.
    # TANDEM_SIGN_IDENTITY=- asks for an ad-hoc signature on purpose (CI without a certificate).
    identity="${TANDEM_SIGN_IDENTITY:-Tandem Developer}"
    if [ "$identity" = "-" ]; then
      codesign --force --sign - --identifier app.tandem.recorder.capture \
        --entitlements "$pkg/Support/entitlements.plist" --options runtime "$bin"
    elif security find-identity -v -p codesigning | grep -q "\"$identity\""; then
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

# The command line ships inside the app as `tandem-cli` (not `tandem`: on a case-insensitive
# disk that would collide with the app's own `Tandem` executable). Tauri signs it when bundling.
cargo_profile=$([ "$config" = release ] && echo --release || true)
cargo build --manifest-path "$root/Cargo.toml" -p tandem-control --bin tandem $cargo_profile
ext=""; case "$triple" in *windows*) ext=".exe";; esac
cp "$root/target/$config/tandem$ext" "$out/tandem-cli-$triple$ext"
echo "cli    → $out/tandem-cli-$triple$ext"
