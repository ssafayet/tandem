#!/usr/bin/env bash
# On a CI runner: put the release code-signing identity in a throwaway keychain and tell later steps
# to sign with it. Without a certificate, sign ad-hoc and warn.
#
# Inputs (environment):
#   MACOS_CERTIFICATE           base64 of a .p12 holding the identity and its private key
#   MACOS_CERTIFICATE_PASSWORD  the .p12's password
#   TANDEM_SIGN_IDENTITY        certificate name (default "Tandem Developer")
# Output: APPLE_SIGNING_IDENTITY (read by `tauri build`) and TANDEM_SIGN_IDENTITY (read by
# scripts/build-helper.sh), appended to $GITHUB_ENV.
#
# Only for disposable runners: it trusts the certificate system-wide.
set -euo pipefail
identity="${TANDEM_SIGN_IDENTITY:-Tandem Developer}"
env_out="${GITHUB_ENV:?GITHUB_ENV is not set; this script is for CI}"
tmp="${RUNNER_TEMP:?RUNNER_TEMP is not set; this script is for CI}"

if [ -z "${MACOS_CERTIFICATE:-}" ]; then
  echo "::warning title=Ad-hoc signature::MACOS_CERTIFICATE is not set, so this build is signed ad-hoc. Users' camera, microphone and screen permissions will reset with every update. See docs/RELEASING.md."
  printf 'APPLE_SIGNING_IDENTITY=-\nTANDEM_SIGN_IDENTITY=-\n' >> "$env_out"
  exit 0
fi

keychain="$tmp/tandem-signing.keychain-db"
keychain_pass="$(openssl rand -hex 24)"
p12="$tmp/tandem-signing.p12"
pem="$tmp/tandem-signing.pem"
trap 'rm -f "$p12" "$pem"' EXIT

printf '%s' "$MACOS_CERTIFICATE" | base64 --decode > "$p12"
security create-keychain -p "$keychain_pass" "$keychain"
security set-keychain-settings -lut 21600 "$keychain"
security unlock-keychain -p "$keychain_pass" "$keychain"
security import "$p12" -k "$keychain" -P "${MACOS_CERTIFICATE_PASSWORD:-}" \
  -T /usr/bin/codesign -T /usr/bin/security >/dev/null
security set-key-partition-list -S apple-tool:,apple:,codesign: -s -k "$keychain_pass" "$keychain" >/dev/null
# Put it first in the search list so codesign and Tauri find it without --keychain.
# shellcheck disable=SC2046
security list-keychains -d user -s "$keychain" $(security list-keychains -d user | tr -d '"')

# codesign refuses a self-signed certificate (CSSMERR_TP_NOT_TRUSTED) until it is trusted for code
# signing. A certificate Apple issued is already trusted, and trusting it again is harmless.
security find-certificate -c "$identity" -p "$keychain" > "$pem"
sudo security authorizationdb write com.apple.trust-settings.admin allow >/dev/null
sudo security add-trusted-cert -d -r trustRoot -p codeSign \
  -k /Library/Keychains/System.keychain "$pem"

if ! security find-identity -v -p codesigning "$keychain" | grep -q "\"$identity\""; then
  echo "::error::The certificate does not hold a valid code-signing identity named \"$identity\"."
  security find-identity -p codesigning "$keychain" >&2
  exit 1
fi
echo "Signing with \"$identity\"."
printf 'APPLE_SIGNING_IDENTITY=%s\nTANDEM_SIGN_IDENTITY=%s\n' "$identity" "$identity" >> "$env_out"
