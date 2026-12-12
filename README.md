<p align="center"><img src="assets/brand/logo.svg" width="96" alt="Tandem logo"></p>

<h1 align="center">Tandem</h1>

<p align="center">A small, fast, free screen + camera recorder. Everything stays on your computer.</p>

- **Two in one.** Record your screen and camera together. Show the camera as a bubble you can drag
  anywhere, or side by side with your screen — and change it while recording or afterwards.
- **Local and private.** No account, no uploads, no watermark, no time limit, works offline.
- **Safe by design.** Recordings are written in 5-second checkpoints; a crash loses seconds, not the take.
- **Tiny.** Native capture (no bundled FFmpeg) and a Tauri shell.
- **Scriptable.** `tandem record start` / `stop` / `export` drive the app from a terminal, a
  script or an AI agent, with JSON output. See [docs/CLI.md](docs/CLI.md).

Status: early development. macOS 14+ on Apple Silicon is the reference platform. Windows 10 (2004)+
and 11 (x64) builds exist but are new and untested on real hardware. Linux follows behind the same
helper contract — see [docs/PORTING.md](docs/PORTING.md).

## Download

Get the latest DMG from [Releases](https://github.com/ssafayet/tandem/releases/latest) (Apple
Silicon, macOS 14+). Betas of the next version are published there as pre-releases. Tandem isn't
notarized yet, so the first launch needs **Open Anyway** in System Settings → Privacy & Security.

## Build from source (macOS)

Requirements: Xcode command-line tools (Swift 5.10+), Rust 1.80+, Node 22+, pnpm 10.

```sh
pnpm install
scripts/build-helper.sh release     # builds + signs the Swift capture helper, builds the CLI
pnpm build                          # builds Tandem.app (apps/desktop/src-tauri/target/…)
```

For development: `pnpm dev`.

## Build for Windows

On Windows, with Rust (`x86_64-pc-windows-gnu` or `-msvc`), Node 22+ and pnpm:

```sh
pnpm install
scripts/build-helper.sh release x86_64-pc-windows-msvc   # Git Bash
pnpm tauri build --target x86_64-pc-windows-msvc --bundles nsis
```

From macOS or Linux (cross build, unsigned installer):

```sh
brew install mingw-w64 nsis          # or your distribution's packages
rustup target add x86_64-pc-windows-gnu
scripts/build-windows.sh             # → Tandem_<version>_x64-setup.exe
```

The installer is not code-signed yet, so SmartScreen warns on first run ("More info → Run anyway").

**Signing.** macOS ties camera, microphone and screen permissions to the app's signature. Without a
stable identity, permissions reset on every rebuild. Create a self-signed code-signing certificate
named `Tandem Developer` in Keychain Access (Certificate Assistant → Create a Certificate →
Code Signing), or set `TANDEM_SIGN_IDENTITY` to your own identity.

## Layout

| Path | What |
|---|---|
| `apps/desktop/src` | React + TypeScript UI |
| `apps/desktop/src-tauri` | Tauri shell, session controller, library, export orchestration |
| `crates/tandem-core` | Layout rules, session state machine, project format, recovery (platform-neutral) |
| `crates/tandem-protocol` | Contract between the app and a platform capture helper |
| `crates/tandem-conformance` | Test driver every capture helper must pass |
| `crates/tandem-media` | MP4 muxing, compositing, colour and audio for helpers without a system muxer (Windows, later Linux) |
| `crates/tandem-control` | The `tandem` command line and its contract with the running app |
| `native/macos/TandemCapture` | macOS helper: ScreenCaptureKit + AVFoundation |
| `native/windows` | Windows helper: Windows.Graphics.Capture, Media Foundation, WASAPI |
| `docs/` | Plan, protocol, porting guide, [branches and releases](docs/RELEASING.md) |

## Tests

```sh
cargo test --workspace
cargo run -p tandem-conformance -- apps/desktop/src-tauri/binaries/tandem-capture-aarch64-apple-darwin
```

## License

MIT. Commercial use is welcome; there is no paid tier.
