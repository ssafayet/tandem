#!/usr/bin/env bash
# Print or set Tandem's version in every file that records it.
# Usage: scripts/set-version.sh            print the version (fails if the files disagree)
#        scripts/set-version.sh 0.2.0      set it; a pre-release such as 0.2.0-beta.3 is accepted
set -euo pipefail
root="$(cd "$(dirname "$0")/.." && pwd)"
cd "$root"

cargo_toml=Cargo.toml
tauri_conf=apps/desktop/src-tauri/tauri.conf.json
desktop_pkg=apps/desktop/package.json
helper_swift=native/macos/TandemCapture/Sources/TandemCapture/Protocol.swift
helper_plist=native/macos/TandemCapture/Support/Info.plist

json_version() { node -p "require('./$1').version"; }

if [ $# -eq 0 ]; then
  v="$(sed -n 's/^version = "\(.*\)"$/\1/p' "$cargo_toml" | head -1)"
  found=("$v" "$(json_version "$tauri_conf")" "$(json_version "$desktop_pkg")"
    "$(sed -n 's/^let helperVersion = "\(.*\)"$/\1/p' "$helper_swift")"
    "$(plutil -extract CFBundleShortVersionString raw "$helper_plist" 2>/dev/null || echo "$v")")
  for other in "${found[@]}"; do
    if [ "$other" != "$v" ]; then
      echo "error: versions disagree (${found[*]}); run scripts/set-version.sh <version>" >&2
      exit 1
    fi
  done
  echo "$v"
  exit 0
fi

v="$1"
if ! [[ "$v" =~ ^[0-9]+\.[0-9]+\.[0-9]+(-[0-9A-Za-z.]+)?$ ]]; then
  echo "error: '$v' is not a version like 1.2.3 or 1.2.3-beta.4" >&2
  exit 1
fi

# `version = ` at the start of a line is only the [workspace.package] one; dependencies are inline.
sed -i.bak "s/^version = \".*\"$/version = \"$v\"/" "$cargo_toml"
sed -i.bak "s/^let helperVersion = \".*\"$/let helperVersion = \"$v\"/" "$helper_swift"
rm -f "$cargo_toml.bak" "$helper_swift.bak"
# plutil would rewrite the whole file; edit the one string after the key instead.
perl -0pi -e "s|(<key>CFBundleShortVersionString</key>\s*<string>)[^<]*|\${1}$v|" "$helper_plist"
for f in "$tauri_conf" "$desktop_pkg"; do
  # shellcheck disable=SC2016  # JavaScript, not shell
  node -e '
    const fs = require("fs"), [f, v] = process.argv.slice(1);
    const text = fs.readFileSync(f, "utf8");
    fs.writeFileSync(f, text.replace(/("version":\s*)"[^"]*"/, `$1"${v}"`));
  ' "$f" "$v"
done
# Keep Cargo.lock in step for the workspace's own crates (offline if the registry is cached).
cargo update --workspace --offline --quiet 2>/dev/null || cargo update --workspace --quiet

"$0" >/dev/null
echo "$v"
