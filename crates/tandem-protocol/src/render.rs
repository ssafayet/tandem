//! Render plan: the only geometry a renderer (web review player, native exporter) consumes.
//!
//! Renderers do **no layout logic**. For each output time they pick the active keyframe,
//! linearly interpolate rectangles during `transition_nanos`, and draw:
//! background, then each layer in order: `src` crop of the source frame → `dst` rectangle,
//! with rounded corners and optional horizontal mirroring, and finally the ink strokes
//! visible at that time, mapped through the screen layer (see [`InkStroke`]).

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
    /// Drawings made over the screen, on the output timeline. Drawn last, on top of the
    /// screen layer only.
    #[serde(default)]
    pub ink: Vec<InkStroke>,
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

/// How long a finished stroke stays fully visible before fading.
pub const INK_HOLD_NANOS: i64 = 3_000_000_000;
/// How long the fade-out takes.
pub const INK_FADE_NANOS: i64 = 600_000_000;
/// Opacity of the highlighter; the pen is opaque.
pub const INK_HIGHLIGHTER_ALPHA: f64 = 0.4;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub enum InkTool {
    Pen,
    Highlighter,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct InkPoint {
    /// Normalized to the screen source frame, origin top-left.
    pub x: f64,
    pub y: f64,
    #[ts(type = "number")]
    pub t_nanos: i64,
}

/// A freehand stroke drawn over the screen while recording.
///
/// Renderers map points through the screen layer at the current time
/// (`dst + (p − src) / src.size × dst.size`), clip to that layer's rounded rectangle, and
/// stroke the points joined by quadratic curves through their midpoints, with round caps and
/// joins. Points appear as they were drawn (`visible_points`) and the whole stroke fades
/// together (`opacity_at`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct InkStroke {
    pub id: String,
    pub tool: InkTool,
    /// `#rrggbb`.
    pub color: String,
    /// Line width as a fraction of the screen source's height.
    pub width: f64,
    /// Sorted by time.
    pub points: Vec<InkPoint>,
    /// Drawn in "lock" mode: stays on screen until cleared instead of fading on its own.
    #[serde(default)]
    pub persistent: bool,
    /// When a clear removed it from the screen; it fades out from that moment.
    #[serde(default)]
    #[ts(type = "number | null")]
    pub cleared_nanos: Option<i64>,
}

impl InkStroke {
    pub fn start_nanos(&self) -> i64 {
        self.points.first().map_or(0, |p| p.t_nanos)
    }

    pub fn end_nanos(&self) -> i64 {
        self.points.last().map_or(0, |p| p.t_nanos)
    }

    /// When the fade-out begins: 3 s after the last point, or at a clear if that comes first.
    /// A persistent stroke only fades when cleared; `None` means it never does.
    pub fn fade_start_nanos(&self) -> Option<i64> {
        let natural = (!self.persistent).then(|| self.end_nanos() + INK_HOLD_NANOS);
        match (natural, self.cleared_nanos) {
            (Some(n), Some(c)) => Some(n.min(c)),
            (n, c) => n.or(c),
        }
    }

    /// Last time at which any of the stroke is visible (`i64::MAX` if it never goes).
    pub fn gone_nanos(&self) -> i64 {
        self.fade_start_nanos().map_or(i64::MAX, |f| f.saturating_add(INK_FADE_NANOS))
    }

    /// Stroke opacity at `t` before the tool's own alpha: 0 before it starts and after it fades.
    pub fn opacity_at(&self, t: i64) -> f64 {
        if self.points.is_empty() || t < self.start_nanos() {
            return 0.0;
        }
        match self.fade_start_nanos() {
            Some(f) if t > f => (1.0 - (t - f) as f64 / INK_FADE_NANOS as f64).clamp(0.0, 1.0),
            _ => 1.0,
        }
    }

    /// How many leading points have been drawn by `t`.
    pub fn visible_points(&self, t: i64) -> usize {
        self.points.partition_point(|p| p.t_nanos <= t)
    }

    pub fn alpha(&self) -> f64 {
        match self.tool {
            InkTool::Pen => 1.0,
            InkTool::Highlighter => INK_HIGHLIGHTER_ALPHA,
        }
    }

    /// The same stroke `offset` later on the timeline.
    pub fn shifted(&self, offset: i64) -> InkStroke {
        InkStroke {
            points: self.points.iter().map(|p| InkPoint { t_nanos: p.t_nanos + offset, ..*p }).collect(),
            cleared_nanos: self.cleared_nanos.map(|c| c + offset),
            ..self.clone()
        }
    }
}

/// A clear at `at`: every stroke still on screen then starts fading out.
pub fn clear_ink(strokes: &mut [InkStroke], at: i64) {
    for k in strokes.iter_mut() {
        if k.cleared_nanos.is_none() && k.start_nanos() <= at && k.gone_nanos() > at {
            k.cleared_nanos = Some(at);
        }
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
