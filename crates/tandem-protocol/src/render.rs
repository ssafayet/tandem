//! Render plan: the only geometry a renderer (web review player, native exporter) consumes.
//!
//! Renderers do **no layout logic**. For each output time they pick the active keyframe,
//! linearly interpolate rectangles during `transition_nanos`, and draw:
//! background, then each layer in order: `src` crop of the source frame → `dst` rectangle,
//! with rounded corners and optional horizontal mirroring.

use serde::{Deserialize, Serialize};
use ts_rs::TS;

/// Normalized rectangle. Origin top-left, `0..=1` on both axes.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct NRect {
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
}

impl NRect {
    pub const FULL: NRect = NRect { x: 0.0, y: 0.0, w: 1.0, h: 1.0 };

    pub fn new(x: f64, y: f64, w: f64, h: f64) -> Self {
        Self { x, y, w, h }
    }

    pub fn lerp(&self, to: &NRect, t: f64) -> NRect {
        let l = |a: f64, b: f64| a + (b - a) * t;
        NRect { x: l(self.x, to.x), y: l(self.y, to.y), w: l(self.w, to.w), h: l(self.h, to.h) }
    }

    pub fn is_within_unit(&self, eps: f64) -> bool {
        self.x >= -eps
            && self.y >= -eps
            && self.w > 0.0
            && self.h > 0.0
            && self.x + self.w <= 1.0 + eps
            && self.y + self.h <= 1.0 + eps
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub enum LayerSource {
    Screen,
    Camera,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct Layer {
    pub source: LayerSource,
    /// Crop of the source frame, normalized to the source.
    pub src: NRect,
    /// Placement on the canvas, normalized to the canvas.
    pub dst: NRect,
    /// Corner radius as a fraction of `dst`'s shorter side in pixels (0.5 = circle/pill).
    pub corner_radius: f64,
    /// Flip the cropped source horizontally before drawing.
    pub mirror: bool,
    /// 0..=1. Lets a renderer fade a layer in/out during a transition.
    pub opacity: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct Keyframe {
    /// Output time at which this keyframe is fully applied.
    #[ts(type = "number")]
    pub at_nanos: i64,
    /// Duration of the interpolation from the previous keyframe that *ends* at `at_nanos`.
    #[ts(type = "number")]
    pub transition_nanos: i64,
    /// Bottom to top.
    pub layers: Vec<Layer>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct AudioMix {
    pub microphone_gain: f64,
    pub system_audio_gain: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct RenderPlan {
    /// Bumped whenever drawing rules change, so old exports stay reproducible.
    pub compositor_version: u32,
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    /// `#rrggbb`.
    pub background: String,
    /// Source-timeline time of output time 0 (trim in).
    #[ts(type = "number")]
    pub source_start_nanos: i64,
    /// Output duration (trim out − trim in).
    #[ts(type = "number")]
    pub duration_nanos: i64,
    /// Per-track offset of the first sample from the session origin.
    #[ts(type = "number")]
    pub screen_offset_nanos: i64,
    #[ts(type = "number")]
    pub camera_offset_nanos: i64,
    /// Sorted by `at_nanos`; the first is at 0.
    pub keyframes: Vec<Keyframe>,
    pub audio: AudioMix,
}

impl RenderPlan {
    /// Layers at output time `t`, interpolated. Reference implementation for renderers.
    pub fn layers_at(&self, t: i64) -> Vec<Layer> {
        let idx = match self.keyframes.iter().rposition(|k| k.at_nanos - k.transition_nanos <= t)
        {
            Some(i) => i,
            None => return self.keyframes.first().map(|k| k.layers.clone()).unwrap_or_default(),
        };
        let cur = &self.keyframes[idx];
        if idx == 0 || cur.transition_nanos <= 0 || t >= cur.at_nanos {
            return cur.layers.clone();
        }
        let prev = &self.keyframes[idx - 1];
        let p = 1.0 - (cur.at_nanos - t) as f64 / cur.transition_nanos as f64;
        let p = ease_in_out(p.clamp(0.0, 1.0));
        let mut out = Vec::new();
        for layer in &cur.layers {
            match prev.layers.iter().find(|l| l.source == layer.source) {
                Some(from) => out.push(Layer {
                    src: from.src.lerp(&layer.src, p),
                    dst: from.dst.lerp(&layer.dst, p),
                    corner_radius: from.corner_radius + (layer.corner_radius - from.corner_radius) * p,
                    opacity: from.opacity + (layer.opacity - from.opacity) * p,
                    ..layer.clone()
                }),
                None => out.push(Layer { opacity: layer.opacity * p, ..layer.clone() }),
            }
        }
        for from in &prev.layers {
            if !cur.layers.iter().any(|l| l.source == from.source) {
                out.insert(0, Layer { opacity: from.opacity * (1.0 - p), ..from.clone() });
            }
        }
        out
    }
}

/// Cubic ease used by every renderer for transitions.
pub fn ease_in_out(t: f64) -> f64 {
    if t < 0.5 {
        4.0 * t * t * t
    } else {
        1.0 - (-2.0 * t + 2.0).powi(3) / 2.0
    }
}
