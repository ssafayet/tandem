# Porting Tandem to a new platform

Tandem is split so that a new platform needs **one new program**: a capture helper. Everything
else — UI, session state machine, layout rules, project format, crash recovery, export planning —
is shared and already tested.

```
┌───────────── shared, unchanged on every platform ─────────────┐
│ React UI (apps/desktop/src)                                    │
│ Tauri shell + session controller (apps/desktop/src-tauri)      │
│ tandem-core: layout, session, project, recovery                │
│ tandem-protocol: the contract below                            │
└──────────────────────────────┬────────────────────────────────┘
                               │ JSON Lines over stdin/stdout
┌──────────────────────────────┴────────────────────────────────┐
│ native/<platform>/  — the only platform-specific code          │
│ macOS: Swift, ScreenCaptureKit + AVFoundation   (done)         │
│ Windows: Windows.Graphics.Capture + MF + WASAPI (new, untested)│
│ Linux: PipeWire + xdg-desktop-portal + GStreamer (planned)     │
└───────────────────────────────────────────────────────────────┘
```

## What a helper must do

Implement every method in `crates/tandem-protocol/src/lib.rs` (`Request`), emit the `Event`s, and
follow `docs/PROTOCOL.md`. In short:

1. **Permissions**: report `granted / denied / notDetermined / restricted / notRequired`. Where the OS
   has no gate (Windows screen capture), return `notRequired`. Never prompt from `checkPermissions`.
2. **Sources**: list displays, windows, cameras, microphones. Never list Tandem's own windows.
3. **Capture**: open devices in `prepareSession`, verify real frames arrive, and begin persisting
   only at `startSession`. Paused material never reaches disk. Muted microphone audio is replaced by
   silence before encoding.
4. **Segments**: per track, write `tracks/<kind>/init.mp4` then `seg-00000.m4s`, `seg-00001.m4s`, …
   as fragmented MP4 (CMAF style: H.264 video / AAC audio, each segment starting on a keyframe,
   ~5 s). Write each file to `<name>.part`, fsync, rename, *then* emit `segmentCommitted`.
   The core joins `init.mp4 + segments` into `<kind>.mp4`; no muxing logic is needed in Rust.
5. **Timeline**: all tracks share one session clock starting at 0 at `startSession`, with pauses
   removed. Convert every device clock to one monotonic host clock before mapping.
6. **Exclusion**: Tandem's windows and the camera bubble must never appear in display capture.
   Use the capture API's exclusion list; if impossible, hide those windows while capturing.
7. **Camera bubble**: a borderless, always-on-top, capture-excluded window showing the live camera
   (mirrored), draggable and resizable. On drop, emit `cameraPreviewMoved` with a placement
   normalized to the captured source; the core snaps it and calls `showCameraPreview` back.
8. **Export**: draw the `RenderPlan` exactly as `RenderPlan::layers_at` describes (no layout logic of
   your own), mix audio with the given gains, write MP4 (H.264 + AAC, fast start) to `outputPath`.

## Checklist for a new port

- [ ] `native/<platform>/` builds a single executable named `tandem-capture[.exe]`.
- [ ] `scripts/build-helper.sh` gets a case for the platform and copies the binary to
      `apps/desktop/src-tauri/binaries/tandem-capture-<target-triple>[.exe]`.
- [ ] `cargo run -p tandem-conformance -- <helper>` passes (read-only checks).
- [ ] `cargo run -p tandem-conformance -- <helper> --record 12 --export` passes on real hardware.
- [ ] The spec's verification scenarios (`Local-Screen-Camera-Recorder-Spec-v1.md` §10) are run and
      logged before the platform is announced.

The `tandem` command line (`crates/tandem-control`) is shared too. Its only platform code opens
the app when it is not running: on macOS through Launch Services, elsewhere by starting the app's
executable next to the CLI. Check `tandem status` opens the app on a new platform.

Nothing under `apps/` or `crates/` should need an `if platform` branch for capture behaviour. If you
find you need one, extend the protocol (bump `PROTOCOL_VERSION` for breaking changes) instead.

## Platform notes

**Windows** (`native/windows`, Rust): implemented, not yet run through the hardware checklist above.
Muxing, compositing, colour conversion and audio framing come from `crates/tandem-media`, so the
helper only captures, encodes and decodes. Choices made:

- Encoding uses Media Foundation transforms directly (hardware H.264 when a short trial encode
  works, else the Microsoft software encoder; `TANDEM_SOFTWARE_ENCODER=1` forces software). Frames
  are converted to NV12 on the CPU and keyframes are forced every 2 s of media time.
- The app's own windows call `SetWindowDisplayAffinity(WDA_EXCLUDEFROMCAPTURE)`; the camera bubble
  (a layered Win32 window in the helper) does the same.
- Displays and windows are reported in points: physical pixels divided by their monitor's scale.
  The app finds the monitor under the drawing layer or the teleprompter by that rule and places
  them in physical pixels.
- The command line ships as `tandem-cli.exe` beside `tandem-desktop.exe`, which it starts when the
  app is not running; `docs/CLI.md` shows how to put it on `PATH`.
- System audio is WASAPI loopback of the default output, with a silent render stream so loopback
  keeps delivering while nothing plays.
- The helper logs to `%LOCALAPPDATA%\app.tandem.recorder\logs\helper.log`.
- Windows "N" editions need the Media Feature Pack (Media Foundation).
- Cross builds from macOS/Linux use `x86_64-pc-windows-gnu`; mingw's `dlltool` cannot handle
  spaces in paths, so `scripts/build-helper.sh` then builds in `~/.cache/tandem/target`.

Original notes: `GraphicsCaptureItem` + `Direct3D11CaptureFramePool` for screen;
`IsBorderRequired = false` (Win 11) and `SetWindowDisplayAffinity(WDA_EXCLUDEFROMCAPTURE)` on our
windows for exclusion; Media Foundation `IMFSinkWriter` with fragmented MP4 for segments; WASAPI
loopback for system audio; camera via Media Foundation. Camera may be exclusive per process — the
bubble and the recorder must share one capture source.

**Linux**: ScreenCast portal (`org.freedesktop.portal.ScreenCast`) with restore tokens to avoid
re-prompting, PipeWire for frames and system audio, GStreamer (`cmafmux`/`splitmuxsink`) for
segments, V4L2 for camera. The portal's own picker may replace the source list on Wayland; report
`windowCapture: false` if individual windows cannot be enumerated.
