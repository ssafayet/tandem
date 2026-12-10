//! `tandem`: record and export with the Tandem app from a terminal, a script or an agent.
//! Prints JSON on stdout; errors go to stderr as `{"error": {...}}`. See `docs/CLI.md`.

use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::{Duration, Instant};

use serde_json::{json, Value};
use tandem_control::{codes, endpoint_path, Client, Command, ControlError, Mode, RecordOptions};

const USAGE: &str = "\
tandem: record and export with Tandem from the command line.
Output is JSON on stdout. Errors are JSON on stderr: {\"error\": {\"code\", \"message\", \"action\"?}}.

USAGE
  tandem status                       Session state, app version, recordings folder
  tandem sources                      Displays, windows, cameras and microphones (with ids)
  tandem permissions                  Screen, camera and microphone permission status
  tandem record start [OPTIONS]       Start recording; returns once recording has begun
  tandem record pause|resume          Pause or resume the recording
  tandem record mute|unmute           Mute or unmute the microphone
  tandem record stop                  Stop and save; returns the saved recording
  tandem record cancel                Abandon a recording that is still counting down
  tandem list                         Every recording, newest first
  tandem show <RECORDING>             One recording: files, edits, exports
  tandem export <RECORDING> [-o PATH] [--no-wait]
                                      Render to MP4; returns the file once it is written
  tandem export-cancel <JOB_ID>       Stop an export started with --no-wait

  <RECORDING> is a recording folder, its id, its title, or `latest`.

RECORD OPTIONS (used for this recording only; the app's settings are not changed)
  --mode screen|camera|both           What to record
  --display <ID|main>                 Display to record
  --window <ID>                       Window to record instead of a display
  --camera <ID|default>               Camera to use
  --mic <ID|default>                  Microphone to use
  --no-mic                            Record without a microphone
  --system-audio, --no-system-audio   Include the computer's sound
  --cursor, --no-cursor               Show the pointer in the recording
  --countdown <SECONDS>               Countdown before recording (0 to 10)
  --no-prompter                       Keep the teleprompter closed
  --duration <TIME>                   Record for TIME (e.g. 30, 30s, 2m), then stop and save
  --no-wait                           Return when the countdown starts, not when recording does

EXPORT OPTIONS
  -o, --output <PATH>                 An .mp4 file, or an existing folder to put it in.
                                      Default: next to the recording in the recordings folder.
  --no-wait                           Return the job id at once instead of waiting

GLOBAL OPTIONS
  --no-launch                         Fail if Tandem is not running instead of opening it
  --pretty                            Indent the JSON output
  -h, --help                          Show this help
  -V, --version                       Show the CLI version

EXIT STATUS
  0 success, 1 Tandem reported an error, 2 bad usage, 3 Tandem could not be reached

ENVIRONMENT
  TANDEM_APP           The app to open when Tandem is not running (a .app bundle or executable)
  TANDEM_CONTROL_FILE  Where the running app publishes its address (for tests)
";

enum Failure {
    Usage(String),
    Control(ControlError),
}

impl From<ControlError> for Failure {
    fn from(e: ControlError) -> Self {
        Failure::Control(e)
    }
}

type Outcome = Result<Value, Failure>;

fn main() -> ExitCode {
    let mut args: Vec<String> = std::env::args().skip(1).collect();
    let pretty = take_flag(&mut args, "--pretty");
    let no_launch = take_flag(&mut args, "--no-launch") || std::env::var_os("TANDEM_NO_LAUNCH").is_some();
    if args.is_empty() || args.iter().any(|a| a == "-h" || a == "--help" || a == "help") {
        print!("{USAGE}");
        return ExitCode::SUCCESS;
    }
    if args.iter().any(|a| a == "-V" || a == "--version") {
        println!("tandem {}", env!("CARGO_PKG_VERSION"));
        return ExitCode::SUCCESS;
    }
    match run(args, no_launch) {
        Ok(v) => {
            let out = if pretty { serde_json::to_string_pretty(&v) } else { serde_json::to_string(&v) };
            println!("{}", out.unwrap_or_default());
            ExitCode::SUCCESS
        }
        Err(Failure::Usage(msg)) => {
            let e = ControlError::new("usage", format!("{msg} (see `tandem --help`)"));
            eprintln!("{}", json!({ "error": e }));
            ExitCode::from(2)
        }
        Err(Failure::Control(e)) => {
            eprintln!("{}", json!({ "error": e }));
            let unreachable = [codes::NOT_RUNNING, codes::BAD_RESPONSE, codes::VERSION_MISMATCH].contains(&e.code.as_str());
            ExitCode::from(if unreachable { 3 } else { 1 })
        }
    }
}

fn run(args: Vec<String>, no_launch: bool) -> Outcome {
    let mut args = args.into_iter();
    let cmd = args.next().unwrap_or_default();
    let rest: Vec<String> = args.collect();
    let simple = |command: Command, rest: &[String]| -> Outcome {
        no_extra(rest)?;
        Ok(connect(no_launch)?.call(command)?)
    };
    match cmd.as_str() {
        "status" => simple(Command::Status, &rest),
        "sources" => simple(Command::Sources, &rest),
        "permissions" => simple(Command::Permissions, &rest),
        "list" => simple(Command::List, &rest),
        "show" => {
            let [project] = one_positional(rest, "show needs a recording")?;
            simple(Command::Project { project: project_ref(&project) }, &[])
        }
        "export" => export(rest, no_launch),
        "export-cancel" => {
            let [job_id] = one_positional(rest, "export-cancel needs a job id")?;
            simple(Command::CancelExport { job_id }, &[])
        }
        "record" => {
            let mut rest = rest.into_iter();
            let sub = rest.next().unwrap_or_default();
            let rest: Vec<String> = rest.collect();
            match sub.as_str() {
                "start" => record_start(rest, no_launch),
                "pause" => simple(Command::RecordPause, &rest),
                "resume" => simple(Command::RecordResume, &rest),
                "stop" => simple(Command::RecordStop, &rest),
                "cancel" => simple(Command::RecordCancel, &rest),
                "mute" => simple(Command::SetMute { muted: true }, &rest),
                "unmute" => simple(Command::SetMute { muted: false }, &rest),
                "" => Err(Failure::Usage("record needs start, pause, resume, mute, unmute, stop or cancel".into())),
                other => Err(Failure::Usage(format!("unknown record command `{other}`"))),
            }
        }
        other => Err(Failure::Usage(format!("unknown command `{other}`"))),
    }
}

fn record_start(args: Vec<String>, no_launch: bool) -> Outcome {
    let mut options = RecordOptions::default();
    let mut wait = true;
    let mut duration = None;
    let mut it = args.into_iter();
    while let Some(arg) = it.next() {
        let (name, inline) = split_inline(&arg);
        let value = |it: &mut std::vec::IntoIter<String>| -> Result<String, Failure> {
            inline.clone().or_else(|| it.next()).ok_or_else(|| Failure::Usage(format!("{name} needs a value")))
        };
        match name {
            "--mode" => {
                options.mode = Some(match value(&mut it)?.as_str() {
                    "screen" | "screen-only" => Mode::ScreenOnly,
                    "camera" | "camera-only" => Mode::CameraOnly,
                    "both" | "screen-and-camera" => Mode::ScreenAndCamera,
                    other => return Err(Failure::Usage(format!("--mode is screen, camera or both, not `{other}`"))),
                })
            }
            "--display" => options.display = Some(value(&mut it)?),
            "--window" => options.window = Some(value(&mut it)?),
            "--camera" => options.camera = Some(value(&mut it)?),
            "--mic" | "--microphone" => options.microphone = Some(value(&mut it)?),
            "--no-mic" | "--no-microphone" => options.no_microphone = true,
            "--system-audio" => options.system_audio = Some(true),
            "--no-system-audio" => options.system_audio = Some(false),
            "--cursor" => options.show_cursor = Some(true),
            "--no-cursor" => options.show_cursor = Some(false),
            "--no-prompter" => options.prompter = Some(false),
            "--countdown" => {
                let v = value(&mut it)?;
                let n: u32 = v.parse().map_err(|_| Failure::Usage(format!("--countdown takes whole seconds, not `{v}`")))?;
                if n > 10 {
                    return Err(Failure::Usage("--countdown is at most 10 seconds".into()));
                }
                options.countdown = Some(n);
            }
            "--duration" => duration = Some(parse_duration(&value(&mut it)?)?),
            "--no-wait" => wait = false,
            other => return Err(Failure::Usage(format!("unknown option `{other}` for record start"))),
        }
    }
    if options.display.is_some() && options.window.is_some() {
        return Err(Failure::Usage("choose --display or --window, not both".into()));
    }
    if options.no_microphone && options.microphone.is_some() {
        return Err(Failure::Usage("choose --mic or --no-mic, not both".into()));
    }
    if duration.is_some() && !wait {
        return Err(Failure::Usage("--duration waits for the recording; drop --no-wait".into()));
    }
    let client = connect(no_launch)?;
    let started = client.call(Command::RecordStart { options, wait })?;
    let Some(duration) = duration else { return Ok(started) };
    // Recording has begun (the countdown is over): time the take from here.
    std::thread::sleep(duration);
    Ok(client.call(Command::RecordStop)?)
}

fn export(args: Vec<String>, no_launch: bool) -> Outcome {
    let mut project = None;
    let mut output = None;
    let mut wait = true;
    let mut it = args.into_iter();
    while let Some(arg) = it.next() {
        let (name, inline) = split_inline(&arg);
        match name {
            "-o" | "--output" => {
                let v = inline.or_else(|| it.next()).ok_or_else(|| Failure::Usage(format!("{name} needs a path")))?;
                output = Some(absolute(Path::new(&v)).to_string_lossy().into_owned());
            }
            "--no-wait" => wait = false,
            other if other.starts_with('-') && other.len() > 1 => {
                return Err(Failure::Usage(format!("unknown option `{other}` for export")))
            }
            _ if project.is_none() => project = Some(project_ref(&arg)),
            _ => return Err(Failure::Usage(format!("unexpected argument `{arg}`"))),
        }
    }
    let project = project.ok_or_else(|| Failure::Usage("export needs a recording (a folder, id, title or `latest`)".into()))?;
    Ok(connect(no_launch)?.call(Command::Export { project, output, wait })?)
}

/// Reach the running app, opening it first unless told not to.
fn connect(no_launch: bool) -> Result<Client, ControlError> {
    let path = endpoint_path();
    match Client::find(&path) {
        Ok(c) => return Ok(c),
        Err(e) if e.code != codes::NOT_RUNNING => return Err(e),
        Err(mut e) if no_launch => {
            e.action = Some("openTandem".into());
            return Err(e);
        }
        Err(_) => {}
    }
    // Left behind by an app that did not quit cleanly.
    let _ = std::fs::remove_file(&path);
    launch()?;
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        std::thread::sleep(Duration::from_millis(250));
        match Client::find(&path) {
            Ok(c) => return Ok(c),
            Err(e) if e.code != codes::NOT_RUNNING => return Err(e),
            Err(e) if Instant::now() > deadline => {
                return Err(ControlError { action: Some("openTandem".into()), ..ControlError::new(&e.code, "Opened Tandem, but it did not answer within 30 seconds.") })
            }
            Err(_) => {}
        }
    }
}

/// Open the Tandem app in the background.
fn launch() -> Result<(), ControlError> {
    let failed = |detail: String| ControlError {
        action: Some("openTandem".into()),
        ..ControlError::new(codes::NOT_RUNNING, format!("Tandem is not running and could not be opened ({detail}). Open it and try again."))
    };
    if let Some(app) = std::env::var_os("TANDEM_APP") {
        return open_app(Path::new(&app)).map_err(failed);
    }
    #[cfg(target_os = "macos")]
    {
        // The app bundle this CLI ships in, if any (it may be reached through a symlink).
        let bundle = std::env::current_exe()
            .and_then(|p| p.canonicalize())
            .ok()
            .and_then(|p| p.ancestors().find(|a| a.extension().is_some_and(|e| e == "app")).map(Path::to_path_buf));
        match bundle {
            Some(b) => open_app(&b),
            None => run_open(&["-g", "-b", tandem_control::APP_IDENTIFIER]),
        }
        .map_err(failed)
    }
    #[cfg(not(target_os = "macos"))]
    {
        // The CLI is installed beside the app's executable.
        let dir = std::env::current_exe().ok().and_then(|p| p.parent().map(Path::to_path_buf)).unwrap_or_default();
        let ext = std::env::consts::EXE_SUFFIX;
        ["tandem-desktop", "Tandem", "tandem-app"]
            .iter()
            .map(|n| dir.join(format!("{n}{ext}")))
            .find(|p| p.is_file())
            .ok_or_else(|| "the app was not found next to this command".to_string())
            .and_then(|p| open_app(&p))
            .map_err(failed)
    }
}

fn open_app(app: &Path) -> Result<(), String> {
    // On macOS an app must be opened through Launch Services, so that the system asks
    // permission for Tandem rather than for this terminal.
    #[cfg(target_os = "macos")]
    if app.extension().is_some_and(|e| e == "app") {
        return run_open(&["-g", "-a", &app.to_string_lossy()]);
    }
    std::process::Command::new(app)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .map(|_| ())
        .map_err(|e| format!("{}: {e}", app.display()))
}

#[cfg(target_os = "macos")]
fn run_open(args: &[&str]) -> Result<(), String> {
    let out = std::process::Command::new("/usr/bin/open").args(args).output().map_err(|e| e.to_string())?;
    if out.status.success() {
        Ok(())
    } else {
        Err(String::from_utf8_lossy(&out.stderr).trim().to_string())
    }
}

fn take_flag(args: &mut Vec<String>, flag: &str) -> bool {
    let before = args.len();
    args.retain(|a| a != flag);
    args.len() != before
}

/// `--name=value` → (`--name`, Some(value)).
fn split_inline(arg: &str) -> (&str, Option<String>) {
    match arg.split_once('=') {
        Some((n, v)) if n.starts_with("--") => (n, Some(v.to_string())),
        _ => (arg, None),
    }
}

fn no_extra(rest: &[String]) -> Result<(), Failure> {
    match rest.first() {
        Some(a) => Err(Failure::Usage(format!("unexpected argument `{a}`"))),
        None => Ok(()),
    }
}

fn one_positional(rest: Vec<String>, missing: &str) -> Result<[String; 1], Failure> {
    match <[String; 1]>::try_from(rest) {
        Ok(one) => Ok(one),
        Err(v) if v.is_empty() => Err(Failure::Usage(missing.into())),
        Err(v) => Err(Failure::Usage(format!("unexpected argument `{}`", v[1]))),
    }
}

/// A recording reference as the app expects it: existing paths made absolute (the app does
/// not share this process's working folder), anything else passed through as an id or title.
fn project_ref(arg: &str) -> String {
    let p = Path::new(arg);
    if arg != "latest" && p.exists() {
        absolute(p).to_string_lossy().into_owned()
    } else {
        arg.to_string()
    }
}

fn absolute(p: &Path) -> PathBuf {
    std::path::absolute(p).unwrap_or_else(|_| p.to_path_buf())
}

/// `30`, `30s`, `1.5m`, `500ms`, `1h`: one number and one unit.
fn parse_duration(s: &str) -> Result<Duration, Failure> {
    let bad = || Failure::Usage(format!("--duration takes a time like 30, 30s or 2m, not `{s}`"));
    let (num, scale) = match s.trim() {
        t if t.ends_with("ms") => (&t[..t.len() - 2], 0.001),
        t if t.ends_with('s') => (&t[..t.len() - 1], 1.0),
        t if t.ends_with('m') => (&t[..t.len() - 1], 60.0),
        t if t.ends_with('h') => (&t[..t.len() - 1], 3600.0),
        t => (t, 1.0),
    };
    let secs = num.trim().parse::<f64>().map_err(|_| bad())? * scale;
    if !secs.is_finite() || secs <= 0.0 {
        return Err(bad());
    }
    Ok(Duration::from_secs_f64(secs))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn durations() {
        assert_eq!(parse_duration("30").ok(), Some(Duration::from_secs(30)));
        assert_eq!(parse_duration("30s").ok(), Some(Duration::from_secs(30)));
        assert_eq!(parse_duration("1.5m").ok(), Some(Duration::from_secs(90)));
        assert_eq!(parse_duration("500ms").ok(), Some(Duration::from_millis(500)));
        assert!(parse_duration("0").is_err());
        assert!(parse_duration("soon").is_err());
    }

    #[test]
    fn inline_values() {
        assert_eq!(split_inline("--mode=screen"), ("--mode", Some("screen".into())));
        assert_eq!(split_inline("--no-mic"), ("--no-mic", None));
        assert_eq!(split_inline("a=b"), ("a=b", None));
    }

    #[test]
    fn usage_errors_need_no_app() {
        let usage = |args: &[&str]| matches!(run(args.iter().map(|s| s.to_string()).collect(), true), Err(Failure::Usage(_)));
        assert!(usage(&["record"]));
        assert!(usage(&["record", "start", "--mode", "tv"]));
        assert!(usage(&["record", "start", "--display", "1", "--window", "2"]));
        assert!(usage(&["record", "start", "--countdown", "11"]));
        assert!(usage(&["record", "start", "--duration", "5", "--no-wait"]));
        assert!(usage(&["export"]));
        assert!(usage(&["status", "extra"]));
        assert!(usage(&["frobnicate"]));
    }
}
