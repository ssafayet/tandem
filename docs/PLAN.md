# Tandem — Implementation plan

Tandem is a free, open-source (MIT), local-first screen + camera recorder.
macOS first; Windows and Linux follow behind the same helper contract.

Baseline spec: `Local-Screen-Camera-Recorder-Spec-v1.md` (v1.0, 3 Dec 2026). This plan records
where we deviate and the decisions taken.

## Decisions (4 Dec 2026)

| Topic | Decision |
|---|---|
| Shell | Tauri 2 + React + TypeScript + Vite; Rust core |
| Media | One **native helper process per platform** (`tandem-capture`), spawned by the app, spoken to over a JSON-Lines protocol on stdio. macOS helper: Swift, ScreenCaptureKit + AVFoundation |
| Signing | No Apple Developer ID yet. Dev builds are signed with the self-signed **"Tandem Developer"** identity so macOS privacy permissions survive rebuilds. Notarization is deferred until an ID exists |
| Brand | Purple accent. Logo = a rounded square (screen) and a circle (camera) overlapping: two sources, one recording |
| Project format | Directory package with `.tandem` extension |
| Portability | Everything that is not capture, encoding, OS permission or the native camera bubble lives in platform-neutral Rust or TypeScript. See `PORTING.md` |

## Deviations from the spec

1. **Single layout source of truth.** Layout rules (bubble size/snap/clamp, split panes, fit/crop) live
   in `tandem-core::layout`. Renderers (web review player, native exporter) receive *resolved*
   normalized rectangles (a `RenderPlan`) and only draw them, so review and export cannot drift.
2. **Review player is web-rendered** (WebGL/Canvas over the per-track MP4 files) to keep it portable;
   only export is native. Pixel equivalence is enforced by the shared `RenderPlan`.
3. **Segment format is the porting contract.** Every backend writes fragmented-MP4 (CMAF style)
   `init.mp4` + `seg-NNNNN.m4s` per track. Finalize/recovery (concatenation, journal) is in Rust.
4. **Capture exclusion** uses the capture API's own exclusion list (macOS: `SCContentFilter`
   excluding Tandem's processes), never per-window "sharing type" flags.
5. **Layouts** add split view in both orders (screen|camera, camera|screen) and a rounded-square
   bubble, per product direction.
6. SQLite library index is deferred: the recordings folder is scanned directly until that proves slow.
7. **Live drawing is a track, not pixels.** Strokes drawn over the screen while recording are saved
   with their timing (`ink.json`, journaled live) and drawn at render time through the screen layer,
   so they follow layout changes and can be hidden or removed after recording. The overlay that
   shows them live is a Tandem window and therefore excluded from capture like every other.
8. **Teleprompter cues run on recorded time.** A script (SRT with its own timings, or plain text
   timed at a speaking rate) becomes cues in `tandem-core::prompter`, fixed when recording starts.
   The prompter shows the cue at recorded time plus an offset that next/previous line moves, so
   pausing holds the script and nothing about the recording itself changes. The prompter is a
   Tandem window, so it is excluded from capture like the others (on Windows, by asking for it
   when the window is created). It can be dragged and resized anywhere; it reopens where it was
   left, or top-centre of the recorded display if that spot is no longer on a screen. macOS
   cannot resize a borderless window, so its edges are handles that set the window's frame
   themselves.
9. **The command line drives the app; it does not capture.** `tandem` (crates/tandem-control)
   talks to the running app over a token-protected loopback socket, and the app records through
   the same session controller as the UI. Capture permissions belong to the app, so a CLI that
   captured by itself would need its own grant in every terminal and agent. Options given to
   `record start` apply to that recording only and are never saved. See `CLI.md`.
10. **Windows helper in Rust, with shared media code.** Windows has no AVAssetWriter equivalent that
    writes our segment format, so muxing (fragmented and fast-start MP4), compositing (tiny-skia),
    colour conversion and audio framing live in the platform-neutral `tandem-media` crate, tested on
    every OS. The Windows helper drives Windows.Graphics.Capture, Media Foundation and WASAPI only.
    Shell windows exclude themselves from capture with `WDA_EXCLUDEFROMCAPTURE` (deviation 4 still
    holds: it is the capture system's own exclusion, applied per window because Windows has no
    per-process filter).

## Milestones

| # | Scope | Exit |
|---|---|---|
| M0 | Repo, workspace, helper contract, conformance tool, app shell | App launches helper; `hello` round-trips |
| M1 | Concurrent screen/camera/mic capture into segments, exclusion, bubble, first export | 30-min sync ≤ 80 ms; kill -9 loses ≤ 10 s; no recorder UI in output |
| M2 | Permission onboarding, recorder panel, countdown, toolbar, pause/mute/hide, shortcuts, basic review | Repeatable walkthrough recording without dev tools |
| M3 | Split view, system audio, trim, layout editing, library, presets, Finder actions, live drawing | Finished MP4 without another tool |
| M4 | Interruption handling, disk, endurance, a11y, signing/notarization, DMG + Homebrew | Spec §10 targets measured |
| M5 | Windows helper (built, awaiting hardware runs), Linux helper, optional publishing | Same conformance suite passes |
