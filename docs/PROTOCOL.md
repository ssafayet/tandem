# Helper protocol v1

The authoritative types are in `crates/tandem-protocol` (Rust, with TypeScript bindings generated
by ts-rs). This page states the behaviour those types cannot.

## Transport

- The core spawns the helper with piped stdin/stdout. One JSON object per line, UTF-8.
- stdout carries protocol lines only. Logs go to stderr.
- Request: `{"id": 1, "method": "listSources", "params": {}}` (always send `params`).
- Response: `{"id": 1, "result": {...}}` or `{"id": 1, "error": {code, message, recoverable, action?}}`.
- Event: `{"event": "segmentCommitted", "data": {...}}`.
- Requests are handled **in order**. A long request (e.g. a permission prompt) delays later ones.
- When stdin closes, the helper stops any active session (finishing committed segments) and exits.
- Field names are camelCase. Times are integer nanoseconds. Geometry is normalized `0..1`,
  origin top-left.

## Session lifecycle

`prepareSession` → `startSession` → (`pauseSession` ↔ `resumeSession`)* → `stopSession`
or `prepareSession` → `cancelSession`.

- `prepareSession` must not return until each enabled source has produced a real frame/sample
  (error `noFrames` otherwise). Nothing is persisted yet.
- `startSession` is idempotent; the session clock starts at 0 now.
- `pauseSession`/`resumeSession` remove the interval from every track.
- `stopSession` returns only after every writer has finished and every segment is committed.
- Only one session at a time (`sessionState` error otherwise).

## Error codes

| Code | Meaning | Typical action |
|---|---|---|
| `unknownMethod` | Method not implemented | — |
| `invalidParams` | Params did not match the contract | — |
| `protocolMismatch` | Different protocol version | Update the app |
| `permissionDenied` | OS permission missing | `openPermissionSettings` |
| `sourceNotFound` | Display/window/device gone | `chooseSource` |
| `deviceBusy` | Device could not be opened | `chooseSource` |
| `noFrames` | Source produced nothing during prepare | `chooseSource` |
| `destinationUnavailable` | Project directory not writable | `chooseFolder` |
| `captureFailed` | Capture could not start | retry |
| `encoderFailed` | Encoder could not be configured or stopped | retry |
| `writeFailed` | Disk write failed | `checkDisk` |
| `sessionNotFound` / `sessionState` | Wrong session id or state | — |
| `exportFailed` / `cancelled` | Export problems | retry |
| `internal` | Bug | report |

## Events

| Event | When |
|---|---|
| `segmentCommitted` | After a segment file is durable under its final name (`index: null` = init segment) |
| `micLevel` | ~15 Hz while a meter or session uses the microphone |
| `cameraPreviewMoved` | The person released the bubble after a drag or resize |
| `deviceLost` | A device/source disappeared. Microphone and screen loss pause the session first |
| `captureWarning` | Something degraded but recording continues |
| `sessionFailed` | Recording cannot continue; committed segments stay valid |
| `exportProgress` / `exportFinished` | Export job status |

## Sources

`listSources` reports each display's and window's origin (`x`, `y`) in global desktop points with
the main display's top-left at (0, 0) and y pointing down, next to its size. The app uses them to
place its drawing overlay over the recorded area.

## Ink in the render plan

`RenderPlan.ink` lists strokes drawn over the screen. A stroke's points are normalized to the
screen source frame (top-left origin) and carry output-timeline times. For an output time `t`,
an exporter must:

1. take the screen layer from `layers(at: t)`; with no screen layer, draw no ink;
2. draw only strokes whose `opacity(at: t)` is above zero: 1 from the first point until the fade
   start, then linearly to 0 over 0.6 s. The fade starts 3 s after the last point, or at
   `clearedNanos` if that is sooner; a `persistent` (locked) stroke has no 3 s limit and only
   fades once cleared;
3. use the first `visiblePoints(at: t)` points (those with time ≤ `t`), so strokes appear as drawn;
4. map each point through the screen layer: `dst + (p − src) / src.size × dst.size`;
5. clip to the screen layer's rounded rectangle and stroke quadratic curves through the midpoints
   of consecutive points, round caps and joins, width `width × dst.height / src.h`, colour
   `color` at `alpha(tool) × opacity × layer.opacity` (pen 1, highlighter 0.4).

The conformance export includes a test stroke.
