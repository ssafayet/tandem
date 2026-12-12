# Branches and releases

| Branch | Holds | Publishes |
|---|---|---|
| `develop` | the next version, as work is merged | a **beta** pre-release on every merge |
| `main` | what was last released | a **release** for every `vX.Y.Z` tag |

Feature branches start from `develop` and come back through a pull request. `develop` is the
repository's default branch, so new pull requests target it without extra steps.

```
feat/… ──PR──▶ develop ──(every merge)──▶ v0.2.0-beta.14  (pre-release)
                  │
                  └──PR──▶ main ──(tag v0.2.0)──▶ v0.2.0  (release, "Latest")
```

## Versions

The version is stored in six files. `scripts/set-version.sh` reads it, and fails if the files
disagree. `scripts/set-version.sh 0.2.0` sets it in all of them:

- `Cargo.toml` and `Cargo.lock`
- `apps/desktop/src-tauri/tauri.conf.json`
- `apps/desktop/package.json`
- the helper's `Protocol.swift` and `Info.plist`

`develop` always holds the **next** version, a plain `x.y.z`. Betas add their own suffix, so they
sort before the release they lead up to: `0.2.0-beta.14 < 0.2.0`.

## Betas (automatic)

When a pull request merges into `develop`, [beta.yml](../.github/workflows/beta.yml) does this:

1. Checks that `develop`'s version has not been released yet. If `v0.2.0` already exists, a
   `0.2.0` beta would look older than the release. The job fails and asks for a version bump.
2. Runs CI.
3. Builds `Tandem-0.2.0-beta.<run>-macos-arm64.dmg` and
   `Tandem-0.2.0-beta.<run>-windows-x64-setup.exe`, side by side. The version inside the app, the
   CLI and the helper is stamped to match.
4. Publishes a GitHub **pre-release** tagged `v0.2.0-beta.<run>` on that commit.

A newer merge cancels a beta that is still building.

## A release

1. Open a pull request from `develop` into `main` and merge it once CI is green.
2. Tag the merged commit on `main` and push the tag:

   ```sh
   git switch main && git pull
   git tag -a v0.2.0 -m "Tandem 0.2.0"
   git push origin v0.2.0
   ```

   [release.yml](../.github/workflows/release.yml) then checks that the tag equals the repo's
   version and is on `main`. It runs CI, builds the DMG and the Windows installer, and publishes
   the release with install steps and notes generated since the previous release.
3. Start the next version on `develop`:

   ```sh
   git switch develop && git pull
   git switch -c chore/bump-0.3.0
   scripts/set-version.sh 0.3.0
   git commit -am "chore: start 0.3.0"   # then open a pull request into develop
   ```

**Hotfix.** Branch from `main`, fix, bump the patch version (`scripts/set-version.sh 0.2.1`), and
open a pull request into `main`. After it merges, tag `v0.2.1`, then merge `main` back into
`develop`.

If a tag was pushed by mistake, or with the wrong version, the release job stops before it
publishes anything. Delete the tag (`git push origin :refs/tags/v0.2.0`), fix the problem, and tag
again.

## Signing

macOS ties a user's camera, microphone and screen permissions to the app's signature. CI signs
with the certificate in the repository secrets:

| Secret | Value |
|---|---|
| `MACOS_CERTIFICATE` | base64 of a `.p12` with the **Tandem Developer** certificate and its private key |
| `MACOS_CERTIFICATE_PASSWORD` | the `.p12`'s password |

Without these secrets, builds are still published, but they are signed **ad-hoc** and the run shows
a warning. With an ad-hoc signature, users must grant permissions again after every update.

To add them, in Keychain Access, find the **Tandem Developer** certificate under *My Certificates*.
Right-click it → **Export "Tandem Developer"…** and save it as `.p12` with a password. Export only
that one certificate, not a selection that includes other identities. Then:

```sh
base64 -i TandemDeveloper.p12 | gh secret set MACOS_CERTIFICATE
gh secret set MACOS_CERTIFICATE_PASSWORD    # paste the password when prompted
rm TandemDeveloper.p12
```

`scripts/ci/import-signing-cert.sh` loads the certificate into a temporary keychain on the runner
and trusts it there for code signing. Without that trust, `codesign` refuses a self-signed
certificate. To sign with a different certificate, set the `TANDEM_SIGN_IDENTITY` variable in
[build-macos.yml](../.github/workflows/build-macos.yml) to its name.

The app is not notarized, so the first launch needs **Open Anyway** in System Settings → Privacy &
Security. Every release explains this.

The Windows installer is not signed. Windows privacy settings are not tied to a signature, so
updates keep the camera and microphone access already given; the cost is a SmartScreen warning
on download, which the release notes explain. Signing needs a code-signing certificate, which
`tauri build` uses when `bundle.windows.certificateThumbprint` or a `signCommand` is set. Notarization needs an Apple Developer ID. Once there is
one, add its certificate and `APPLE_ID`, `APPLE_PASSWORD` and `APPLE_TEAM_ID`; `tauri build`
notarizes automatically when those are set.

## What a build contains

- One DMG for Apple Silicon (macOS 14+), built on GitHub's `macos-15` runner
  ([build-macos.yml](../.github/workflows/build-macos.yml)). It holds `Tandem.app` with the capture
  helper and the `tandem` CLI inside.
- One NSIS installer for Windows 10 (2004+) on x64, built on `windows-latest` with the MSVC
  toolchain ([build-windows.yml](../.github/workflows/build-windows.yml)). It installs per user into
  `%LOCALAPPDATA%\Tandem`, with `tandem-capture.exe` and `tandem-cli.exe` beside the app.

Each comes with a `.sha256` checksum file. A Linux build will be added to the callers of these
workflows when its helper exists (see [PORTING.md](PORTING.md)).
