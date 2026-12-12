//! Tandem's Windows capture helper. Speaks the JSON Lines protocol in `docs/PROTOCOL.md` on
//! stdin/stdout, like the macOS helper in `native/macos`.
//!
//! Capture: Windows.Graphics.Capture (screen, window), Media Foundation (camera, H.264/AAC
//! encoders, decoding for export), WASAPI (microphone, system audio loopback). Muxing and
//! compositing are platform-neutral and live in `tandem-media`.

#[cfg(windows)]
mod audio;
#[cfg(windows)]
mod bubble;
#[cfg(windows)]
mod camera;
#[cfg(windows)]
mod encode;
#[cfg(windows)]
mod export;
#[cfg(windows)]
mod gpu;
#[cfg(windows)]
mod helper;
#[cfg(windows)]
mod mf;
#[cfg(windows)]
mod output;
#[cfg(windows)]
mod permissions;
#[cfg(windows)]
mod screen;
#[cfg(windows)]
mod session;
#[cfg(windows)]
mod sources;
#[cfg(windows)]
mod track;
#[cfg(windows)]
mod util;

#[cfg(windows)]
fn main() {
    helper::run();
}

#[cfg(not(windows))]
fn main() {
    eprintln!("tandem-capture for Windows only runs on Windows; see docs/PORTING.md");
    std::process::exit(1);
}
