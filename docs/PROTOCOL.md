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
