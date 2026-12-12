# Command line

`tandem` records and exports with Tandem from a terminal, a script or an AI agent. It drives the
running app instead of capturing by itself, so a recording made from the command line is the same
as one made from the recorder panel: same permissions, countdown, toolbar, bubble, crash-safe
checkpoints and project format.

## Install

The CLI ships inside the app as `tandem-cli`. Put it on your `PATH` as `tandem`:

```sh
ln -s /Applications/Tandem.app/Contents/MacOS/tandem-cli /usr/local/bin/tandem
```

On Windows it is `tandem-cli.exe` beside `tandem-desktop.exe` in `%LOCALAPPDATA%\Tandem`. A copy
would not find the app to open it, so put a small `tandem.cmd` that calls it on your `PATH`
(PowerShell; open a new terminal afterwards):

```powershell
$bin = "$env:LOCALAPPDATA\Tandem\bin"
New-Item -ItemType Directory -Force $bin | Out-Null
Set-Content "$bin\tandem.cmd" '@"%LOCALAPPDATA%\Tandem\tandem-cli.exe" %*' -Encoding ascii
$path = [Environment]::GetEnvironmentVariable("Path", "User")
if (($path -split ";") -notcontains $bin) { [Environment]::SetEnvironmentVariable("Path", "$path;$bin", "User") }
```

From source: `cargo install --path crates/tandem-control` (installs `tandem`). It still needs the
Tandem app, which it opens when it is not running (`--no-launch` turns that off).

## Output

- Success: one JSON value on stdout, exit status 0. `--pretty` indents it.
- Failure: `{"error": {"code", "message", "action"?}}` on stderr, and exit status
  1 (Tandem refused or failed: wrong state, missing permission, unknown source),
  2 (bad usage) or 3 (Tandem could not be reached).
- `action` suggests the fix: `openPermissionSettings`, `chooseSource`, `chooseFolder`,
  `openTandem`, …

Times are integer nanoseconds (`durationNanos`, `activeNanos`), as in the project format.

## Recording

```sh
tandem record start --mode screen --display main --no-mic --countdown 0
# … do the thing being recorded …
tandem record stop                  # → {"dir": ".../Tandem 2026-12-10 10.10.23.tandem", "manifest": {...}, ...}
```

Or record a fixed length in one command, which prints the saved recording:

```sh
tandem record start --mode screen --countdown 0 --duration 30s
```

`record start` answers once recording has actually begun (devices opened, countdown over), with
the session snapshot; `--no-wait` answers when the countdown starts. While recording:
`record pause`, `record resume`, `record mute`, `record unmute`. `record cancel` abandons a
recording that is still counting down. `record stop` saves it and answers with the recording.

Options apply to that recording only; the app's settings are not changed:

| Option | Effect |
|---|---|
| `--mode screen\|camera\|both` | What to record |
| `--display <id\|name\|main>` | Display to record |
| `--window <id>` | A window instead of a display |
| `--camera <id\|name\|default>` | Camera |
| `--mic <id\|name\|default>`, `--no-mic` | Microphone, or none |
| `--system-audio`, `--no-system-audio` | The computer's sound |
| `--cursor`, `--no-cursor` | The pointer |
| `--countdown <0..10>` | Seconds before recording |
| `--no-prompter` | Keep the teleprompter closed |

Anything not given comes from the app's settings. If a source those settings name is no longer
connected, or none was ever chosen, the main display and the default camera and microphone are
used, so a fresh install can record without choosing anything. `tandem sources` lists ids and
names; `tandem permissions` shows what the system has granted. Permission is granted to the
Tandem app, once, in System Settings (Windows: Settings → Privacy & security, for the camera and
microphone) — never to the terminal or agent running `tandem`.

## Recordings and export

```sh
tandem list                                   # newest first
tandem show latest                            # files, edits, previous exports
tandem export latest -o ~/Desktop/demo.mp4    # → {"jobId", "path", "projectDir"} once written
tandem export latest -o ~/Desktop             # a folder: named after the recording
tandem export "<id>" --no-wait                # → job id at once; `export-cancel <id>` stops it
```

A recording is named by its folder, its `manifest.id`, its exact title, or `latest` (the most
recently started). Exports use the recording's saved edits (trim, layout changes, drawings,
audio levels), exactly as the Review screen's Export does. By default the MP4 goes next to the
recording in the recordings folder.

## For agents

A typical loop:

1. `tandem status` → check `session.phase` is `idle` (or `completed`).
2. `tandem record start --countdown 0 [...]` → recording has begun when it returns.
3. Drive the screen.
4. `tandem record stop` → keep `dir`.
5. `tandem export "<dir>" -o <path>.mp4` → the file exists when it returns.

On exit status 1, read `error.code`: `permissionDenied` needs a person to grant access in System
Settings (`tandem permissions` says which); `sessionState` means the phase was wrong for the
command (see `tandem status`); `sourceNotFound` means re-run `tandem sources`.

The app shows its usual recording toolbar, and the review window after stopping. Both are
excluded from the recording, like every Tandem window.

## How it works

The app listens on `127.0.0.1` on a random port and writes the port and a random token to
`control.json` in its config folder (macOS: `~/Library/Application Support/app.tandem.recorder/`,
Windows: `%APPDATA%\app.tandem.recorder\`), readable only by you (on Windows, through your user
profile's permissions). Each command is one connection: a JSON request line with the token, then one
JSON response line. The contract is `crates/tandem-control` (`Command`, `Response`), served by
`apps/desktop/src-tauri/src/control.rs`, which calls the same session controller and library as the
UI.

The app records, not the CLI, because operating systems grant screen, camera and microphone
access to an app. A CLI capturing by itself would need its own grant for every terminal and agent
that runs it. For the same reason the CLI opens Tandem through Launch Services (`open`) on macOS
rather than starting its executable.
