//! Platform-neutral media building blocks for capture helpers whose OS has no ready-made
//! segment writer or compositor (Windows today, Linux next). The OS-specific code only
//! captures, encodes and decodes; everything here is plain Rust and tested on every platform.
//!
//! - [`mp4`]: fragmented-MP4 segment writer (the porting contract in `docs/PORTING.md`) and a
//!   fast-start MP4 writer for exports, both fed with encoded H.264 / AAC samples.
//! - [`compose`]: draws a [`tandem_protocol::RenderPlan`] frame, ink included.
//! - [`color`], [`image`]: pixel format conversion, scaling, PNG/JPEG files.
//! - [`audio`]: level meter, framing onto the session clock, mixing, resampling.
//! - [`timeline`]: maps host-clock times onto the session timeline (pauses removed).

pub mod audio;
pub mod color;
pub mod compose;
pub mod image;
pub mod mp4;
pub mod timeline;

/// A borrowed BGRA8 image (bytes B, G, R, A; alpha ignored unless stated).
#[derive(Clone, Copy, Debug)]
pub struct FrameRef<'a> {
    pub data: &'a [u8],
    pub width: u32,
    pub height: u32,
    /// Bytes per row, at least `width * 4`.
    pub stride: usize,
}

impl<'a> FrameRef<'a> {
    pub fn new(data: &'a [u8], width: u32, height: u32) -> Self {
        Self { data, width, height, stride: width as usize * 4 }
    }
}

/// An owned BGRA8 image, tightly packed (`stride == width * 4`).
#[derive(Clone, Debug, Default)]
pub struct Frame {
    pub data: Vec<u8>,
    pub width: u32,
    pub height: u32,
}

impl Frame {
    pub fn as_ref(&self) -> FrameRef<'_> {
        FrameRef::new(&self.data, self.width, self.height)
    }
}
