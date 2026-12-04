//! Composition model and layout rules — the single source of truth for geometry.
//!
//! The editable state is a [`Composition`]. [`resolve`] turns it into renderer [`Layer`]s;
//! [`build_render_plan`] turns a project's edits into a [`RenderPlan`] for any renderer.

use serde::{Deserialize, Serialize};
use tandem_protocol::{AudioMix, BubbleShape, InkStroke, Keyframe, Layer, LayerSource, NRect, RenderPlan};
use ts_rs::TS;

/// 2: split view matches camera height to the screen, with gap and rounded corners.
pub const COMPOSITOR_VERSION: u32 = 3;

pub const BUBBLE_MIN: f64 = 0.12;
pub const BUBBLE_MAX: f64 = 0.35;
pub const BUBBLE_DEFAULT: f64 = 0.18;
/// Corner inset as a fraction of the canvas's shorter edge.
pub const BUBBLE_INSET: f64 = 0.03;
/// Snap to a corner when the bubble centre is within this distance (in shorter-edge units).
pub const BUBBLE_SNAP_DISTANCE: f64 = 0.10;
pub const SPLIT_MIN: f64 = 0.25;
pub const SPLIT_MAX: f64 = 0.40;
pub const SPLIT_DEFAULT: f64 = 0.30;
/// Space between screen and camera in split view, as a fraction of the canvas width.
pub const SPLIT_GAP: f64 = 0.012;
/// Corner radius of split-view panes, as a fraction of the canvas's shorter edge.
pub const SPLIT_CORNER: f64 = 0.012;
/// Corner radius of a rounded-square bubble, as a fraction of its side.
pub const ROUNDED_SQUARE_RADIUS: f64 = 0.22;
/// Default interpolation when the layout changes mid-recording.
pub const LIVE_TRANSITION_NANOS: i64 = 250_000_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub enum LayoutKind {
    Bubble,
    Split,
    ScreenOnly,
    CameraOnly,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub enum Side {
    Left,
    Right,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct BubbleSettings {
    pub shape: BubbleShape,
    /// Diameter as a fraction of the canvas's shorter edge.
    pub size: f64,
    /// Centre, normalized to the canvas.
    pub center_x: f64,
    pub center_y: f64,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct SplitSettings {
    pub camera_side: Side,
    /// Camera pane width as a fraction of the canvas width.
    pub camera_fraction: f64,
}

/// Adjustable centre crop of the camera image. `zoom` ≥ 1.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct CameraCrop {
    pub zoom: f64,
    pub center_x: f64,
    pub center_y: f64,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct Composition {
    pub layout: LayoutKind,
    pub bubble: BubbleSettings,
    pub split: SplitSettings,
    pub camera_crop: CameraCrop,
    /// Hidden camera keeps recording; it is just not drawn.
    pub camera_visible: bool,
    /// Mirror the camera in the export (the live preview is always mirrored by default).
    pub mirror_camera: bool,
}

impl Default for Composition {
    fn default() -> Self {
        let mut c = Composition {
            layout: LayoutKind::Bubble,
            bubble: BubbleSettings {
                shape: BubbleShape::Circle,
                size: BUBBLE_DEFAULT,
                center_x: 0.0,
                center_y: 0.0,
            },
            split: SplitSettings { camera_side: Side::Right, camera_fraction: SPLIT_DEFAULT },
            camera_crop: CameraCrop { zoom: 1.0, center_x: 0.5, center_y: 0.5 },
            camera_visible: true,
            mirror_camera: false,
        };
        // Bottom-left corner of a 16:9 canvas until the real canvas is known.
        let (x, y) = corner_center(Corner::BottomLeft, c.bubble.size, 16.0 / 9.0);
        c.bubble.center_x = x;
        c.bubble.center_y = y;
        c
    }
}

impl Composition {
    /// Clamp every value into its legal range for a canvas of the given aspect ratio.
    pub fn normalized(mut self, canvas_aspect: f64) -> Self {
        let b = &mut self.bubble;
        b.size = finite_or(b.size, BUBBLE_DEFAULT).clamp(BUBBLE_MIN, BUBBLE_MAX);
        let (hw, hh) = bubble_half_extent(b.size, canvas_aspect);
        b.center_x = finite_or(b.center_x, 0.5).clamp(hw, 1.0 - hw);
        b.center_y = finite_or(b.center_y, 0.5).clamp(hh, 1.0 - hh);
        self.split.camera_fraction =
            finite_or(self.split.camera_fraction, SPLIT_DEFAULT).clamp(SPLIT_MIN, SPLIT_MAX);
        let c = &mut self.camera_crop;
        c.zoom = finite_or(c.zoom, 1.0).clamp(1.0, 4.0);
        c.center_x = finite_or(c.center_x, 0.5).clamp(0.0, 1.0);
        c.center_y = finite_or(c.center_y, 0.5).clamp(0.0, 1.0);
        self
    }
}

fn finite_or(v: f64, fallback: f64) -> f64 {
    if v.is_finite() {
        v
    } else {
        fallback
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub enum Corner {
    TopLeft,
    TopRight,
    BottomLeft,
    BottomRight,
}

/// Half the bubble's width and height in canvas-normalized units.
pub fn bubble_half_extent(size: f64, canvas_aspect: f64) -> (f64, f64) {
    // Diameter in pixels = size * min(W, H). Normalize by W and H respectively.
    let (w_unit, h_unit) = if canvas_aspect >= 1.0 {
        (size / canvas_aspect, size)
    } else {
        (size, size * canvas_aspect)
    };
    (w_unit / 2.0, h_unit / 2.0)
}

fn inset_extent(canvas_aspect: f64) -> (f64, f64) {
    bubble_half_extent(BUBBLE_INSET * 2.0, canvas_aspect)
}

/// Bubble centre for a corner, with the standard inset.
pub fn corner_center(corner: Corner, size: f64, canvas_aspect: f64) -> (f64, f64) {
    let (hw, hh) = bubble_half_extent(size, canvas_aspect);
    let (ix, iy) = inset_extent(canvas_aspect);
    let left = ix + hw;
    let right = 1.0 - ix - hw;
    let top = iy + hh;
    let bottom = 1.0 - iy - hh;
    match corner {
        Corner::TopLeft => (left, top),
        Corner::TopRight => (right, top),
        Corner::BottomLeft => (left, bottom),
        Corner::BottomRight => (right, bottom),
    }
}

/// Snap a dropped bubble to the nearest corner if it is close enough; otherwise clamp it.
pub fn snap_bubble(bubble: BubbleSettings, canvas_aspect: f64) -> BubbleSettings {
    let short = |dx: f64, dy: f64| {
        // Distance measured in shorter-edge units so snapping feels the same on any aspect.
        let (sx, sy) = if canvas_aspect >= 1.0 { (canvas_aspect, 1.0) } else { (1.0, 1.0 / canvas_aspect) };
        ((dx * sx).powi(2) + (dy * sy).powi(2)).sqrt()
    };
    let mut best: Option<(f64, (f64, f64))> = None;
    for corner in [Corner::TopLeft, Corner::TopRight, Corner::BottomLeft, Corner::BottomRight] {
        let c = corner_center(corner, bubble.size, canvas_aspect);
        let d = short(bubble.center_x - c.0, bubble.center_y - c.1);
        if best.map_or(true, |(bd, _)| d < bd) {
            best = Some((d, c));
        }
    }
    let mut out = bubble;
    if let Some((d, (x, y))) = best {
        if d <= BUBBLE_SNAP_DISTANCE {
            out.center_x = x;
            out.center_y = y;
        }
    }
    let (hw, hh) = bubble_half_extent(out.size, canvas_aspect);
    out.center_x = out.center_x.clamp(hw, 1.0 - hw);
    out.center_y = out.center_y.clamp(hh, 1.0 - hh);
    out
}

/// Pixel size of the output canvas, both dimensions even.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct CanvasSize {
    pub width: u32,
    pub height: u32,
}

impl CanvasSize {
    pub fn aspect(&self) -> f64 {
        self.width as f64 / self.height as f64
    }

    /// Largest canvas with `aspect` that fits a `long × short` box (oriented to the aspect).
    pub fn fit(aspect: f64, long: u32, short: u32) -> CanvasSize {
        let (bw, bh) = if aspect >= 1.0 { (long as f64, short as f64) } else { (short as f64, long as f64) };
        let (w, h) = if bw / bh > aspect { (bh * aspect, bh) } else { (bw, bw / aspect) };
        let even = |v: f64| ((v / 2.0).round() as u32 * 2).max(2);
        CanvasSize { width: even(w), height: even(h) }
    }
}

/// Fit a source of `src_aspect` inside `pane` (canvas-normalized), centred, no stretching.
fn fit_into(src_aspect: f64, pane: NRect, canvas_aspect: f64) -> NRect {
    let pane_aspect = pane.w / pane.h * canvas_aspect;
    if pane_aspect > src_aspect {
        let w = pane.w * src_aspect / pane_aspect;
        NRect::new(pane.x + (pane.w - w) / 2.0, pane.y, w, pane.h)
    } else {
        let h = pane.h * pane_aspect / src_aspect;
        NRect::new(pane.x, pane.y + (pane.h - h) / 2.0, pane.w, h)
    }
}

/// Source crop of a camera frame that covers a target of `target_aspect`.
fn cover_crop(src_aspect: f64, target_aspect: f64, crop: &CameraCrop) -> NRect {
    let zoom = crop.zoom.max(1.0);
    let (w, h) = if src_aspect > target_aspect {
        (target_aspect / src_aspect / zoom, 1.0 / zoom)
    } else {
        (1.0 / zoom, src_aspect / target_aspect / zoom)
    };
    let x = (crop.center_x - w / 2.0).clamp(0.0, 1.0 - w);
    let y = (crop.center_y - h / 2.0).clamp(0.0, 1.0 - h);
    NRect::new(x, y, w, h)
}

/// What media a project actually has.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MediaShape {
    pub canvas: CanvasSize,
    /// `None` when there is no screen track.
    pub screen_aspect: Option<f64>,
    /// `None` when there is no camera track.
    pub camera_aspect: Option<f64>,
}

/// Resolve a composition into drawable layers (bottom to top).
pub fn resolve(comp: &Composition, media: &MediaShape) -> Vec<Layer> {
    let canvas_aspect = media.canvas.aspect();
    let comp = comp.normalized(canvas_aspect);
    let camera = media.camera_aspect.filter(|_| comp.camera_visible);
    let layout = match (media.screen_aspect, camera) {
        (None, Some(_)) => LayoutKind::CameraOnly,
        (Some(_), None) => LayoutKind::ScreenOnly,
        (None, None) => return Vec::new(),
        (Some(_), Some(_)) => comp.layout,
    };
    let screen_layer = |pane: NRect| Layer {
        source: LayerSource::Screen,
        src: NRect::FULL,
        dst: fit_into(media.screen_aspect.unwrap_or(canvas_aspect), pane, canvas_aspect),
        corner_radius: 0.0,
        mirror: false,
        opacity: 1.0,
    };
    let camera_layer = |dst: NRect, radius: f64| {
        let target_aspect = dst.w / dst.h * canvas_aspect;
        Layer {
            source: LayerSource::Camera,
            src: cover_crop(camera.unwrap_or(target_aspect), target_aspect, &comp.camera_crop),
            dst,
            corner_radius: radius,
            mirror: comp.mirror_camera,
            opacity: 1.0,
        }
    };
    match layout {
        LayoutKind::ScreenOnly => vec![screen_layer(NRect::FULL)],
        LayoutKind::CameraOnly => vec![camera_layer(NRect::FULL, 0.0)],
        LayoutKind::Bubble => {
            let b = comp.bubble;
            let (hw, hh) = bubble_half_extent(b.size, canvas_aspect);
            let dst = NRect::new(b.center_x - hw, b.center_y - hh, hw * 2.0, hh * 2.0);
            let radius = match b.shape {
                BubbleShape::Circle => 0.5,
                BubbleShape::RoundedSquare => ROUNDED_SQUARE_RADIUS,
            };
            vec![screen_layer(NRect::FULL), camera_layer(dst, radius)]
        }
        LayoutKind::Split => {
            // Screen and camera sit side by side as one group: the camera matches the screen's
            // height exactly, the pair is centred, with a small gap and softly rounded corners.
            let f = comp.split.camera_fraction;
            let screen_aspect = media.screen_aspect.unwrap_or(canvas_aspect);
            let mut screen = fit_into(screen_aspect, NRect::new(0.0, 0.0, 1.0 - f - SPLIT_GAP, 1.0), canvas_aspect);
            let group = screen.w + SPLIT_GAP + f;
            let x0 = ((1.0 - group) / 2.0).max(0.0);
            let camera_x = match comp.split.camera_side {
                Side::Right => {
                    screen.x = x0;
                    x0 + screen.w + SPLIT_GAP
                }
                Side::Left => {
                    screen.x = x0 + f + SPLIT_GAP;
                    x0
                }
            };
            let camera = NRect::new(camera_x, screen.y, f, screen.h);
            // Radius in canvas-height units, converted to each pane's shorter side.
            let corner = |r: &NRect| SPLIT_CORNER * canvas_aspect.min(1.0) / (r.w * canvas_aspect).min(r.h);
            let mut s = screen_layer(NRect::FULL);
            s.dst = screen;
            s.corner_radius = corner(&screen);
            vec![s, camera_layer(camera, corner(&camera))]
        }
    }
}

/// A composition change at a point of the recorded (pause-free) source timeline.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct CompositionEvent {
    #[ts(type = "number")]
    pub at_nanos: i64,
    pub composition: Composition,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct Trim {
    #[ts(type = "number")]
    pub start_nanos: i64,
    #[ts(type = "number")]
    pub end_nanos: i64,
}

pub struct PlanInput<'a> {
    pub media: MediaShape,
    pub fps: u32,
    pub background: &'a str,
    pub source_duration_nanos: i64,
    pub trim: Option<Trim>,
    /// Sorted by time; the first entry (if any) normally sits at 0.
    pub events: &'a [CompositionEvent],
    pub fallback: Composition,
    pub audio: AudioMix,
    pub screen_offset_nanos: i64,
    pub camera_offset_nanos: i64,
    /// Strokes to draw, on the source timeline (already filtered by the edits).
    pub ink: &'a [InkStroke],
}

/// Intersect the trim with the source and return `(start, end)`.
pub fn effective_trim(trim: Option<Trim>, duration: i64) -> (i64, i64) {
    let (s, e) = trim.map_or((0, duration), |t| (t.start_nanos, t.end_nanos));
    let s = s.clamp(0, duration);
    let e = e.clamp(s, duration);
    (s, e)
}

pub fn build_render_plan(input: PlanInput<'_>) -> RenderPlan {
    let (start, end) = effective_trim(input.trim, input.source_duration_nanos);
    let mut events: Vec<&CompositionEvent> = input.events.iter().collect();
    events.sort_by_key(|e| e.at_nanos);

    // Composition in force at the trim start.
    let initial = events
        .iter()
        .rev()
        .find(|e| e.at_nanos <= start)
        .map(|e| e.composition)
        .unwrap_or(input.fallback);

    let mut keyframes = vec![Keyframe {
        at_nanos: 0,
        transition_nanos: 0,
        layers: resolve(&initial, &input.media),
    }];
    for ev in events.iter().filter(|e| e.at_nanos > start && e.at_nanos < end) {
        let at = ev.at_nanos - start;
        let layers = resolve(&ev.composition, &input.media);
        if keyframes.last().map_or(false, |k| k.layers == layers) {
            continue;
        }
        let prev_at = keyframes.last().map_or(0, |k| k.at_nanos);
        keyframes.push(Keyframe {
            at_nanos: at,
            transition_nanos: LIVE_TRANSITION_NANOS.min(at - prev_at).max(0),
            layers,
        });
    }

    RenderPlan {
        compositor_version: COMPOSITOR_VERSION,
        width: input.media.canvas.width,
        height: input.media.canvas.height,
        fps: input.fps,
        background: input.background.to_string(),
        source_start_nanos: start,
        duration_nanos: end - start,
        screen_offset_nanos: input.screen_offset_nanos,
        camera_offset_nanos: input.camera_offset_nanos,
        keyframes,
        audio: input.audio,
        // Keep strokes visible at some point of the trimmed range, moved to output time.
        ink: input
            .ink
            .iter()
            .filter(|k| !k.points.is_empty() && k.start_nanos() < end && k.gone_nanos() > start)
            .map(|k| k.shifted(-start))
            .collect(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const EPS: f64 = 1e-9;

    fn media(w: u32, h: u32, cam: Option<f64>) -> MediaShape {
        MediaShape {
            canvas: CanvasSize { width: w, height: h },
            screen_aspect: Some(w as f64 / h as f64),
            camera_aspect: cam,
        }
    }

    fn assert_close(a: f64, b: f64) {
        assert!((a - b).abs() < 1e-6, "{a} != {b}");
    }

    #[test]
    fn canvas_fit_even_and_within_box() {
        let c = CanvasSize::fit(3024.0 / 1964.0, 1920, 1080);
        assert_eq!(c.height, 1080);
        assert_eq!(c.width % 2, 0);
        assert!(c.width <= 1920);
        let p = CanvasSize::fit(9.0 / 16.0, 1920, 1080);
        assert_eq!((p.width, p.height), (1080, 1920));
    }

    #[test]
    fn bubble_is_circle_in_pixels_and_inside_canvas() {
        let m = media(1920, 1080, Some(16.0 / 9.0));
        let comp = Composition::default();
        let layers = resolve(&comp, &m);
        let cam = &layers[1];
        let px_w = cam.dst.w * 1920.0;
        let px_h = cam.dst.h * 1080.0;
        assert_close(px_w, px_h);
        assert_close(px_h, BUBBLE_DEFAULT * 1080.0);
        assert!(cam.dst.is_within_unit(EPS));
        // Square crop of a 16:9 camera.
        assert_close(cam.src.w * 16.0 / 9.0, cam.src.h);
        assert_eq!(cam.corner_radius, 0.5);
    }

    #[test]
    fn bubble_clamped_inside_canvas() {
        let m = media(1920, 1080, Some(4.0 / 3.0));
        let mut comp = Composition::default();
        comp.bubble.center_x = 5.0;
        comp.bubble.center_y = -3.0;
        comp.bubble.size = 9.0;
        let cam = &resolve(&comp, &m)[1];
        assert!(cam.dst.is_within_unit(EPS));
        assert_close(cam.dst.h, BUBBLE_MAX);
    }

    #[test]
    fn snapping_goes_to_nearest_corner_with_inset() {
        let aspect = 16.0 / 9.0;
        let b = BubbleSettings { shape: BubbleShape::Circle, size: 0.2, center_x: 0.93, center_y: 0.12 };
        let s = snap_bubble(b, aspect);
        let (x, y) = corner_center(Corner::TopRight, 0.2, aspect);
        assert_close(s.center_x, x);
        assert_close(s.center_y, y);
        // Inset is 3% of the shorter edge (1080px) on both axes.
        let top_px = (s.center_y - 0.1) * 1080.0;
        assert_close(top_px, 0.03 * 1080.0);
        let right_px = (1.0 - s.center_x - 0.1 / aspect) * 1920.0;
        assert_close(right_px, 0.03 * 1080.0);
    }

    #[test]
    fn far_from_corner_does_not_snap() {
        let b = BubbleSettings { shape: BubbleShape::Circle, size: 0.2, center_x: 0.5, center_y: 0.5 };
        assert_eq!(snap_bubble(b, 16.0 / 9.0), b);
    }

    #[test]
    fn split_camera_matches_screen_height() {
        let m = media(1920, 1080, Some(16.0 / 9.0));
        let mut comp = Composition { layout: LayoutKind::Split, ..Default::default() };
        let layers = resolve(&comp, &m);
        let (screen, cam) = (&layers[0], &layers[1]);
        // Camera spans exactly the screen's vertical extent.
        assert_close(cam.dst.y, screen.dst.y);
        assert_close(cam.dst.h, screen.dst.h);
        assert_close(cam.dst.w, SPLIT_DEFAULT);
        // Screen keeps its aspect ratio.
        assert_close(screen.dst.w * 1920.0 / (screen.dst.h * 1080.0), 16.0 / 9.0);
        // Camera to the right of the screen with the gap; the group is centred.
        assert_close(cam.dst.x, screen.dst.x + screen.dst.w + SPLIT_GAP);
        assert_close(screen.dst.x, 1.0 - (cam.dst.x + cam.dst.w));
        assert!(screen.dst.is_within_unit(EPS) && cam.dst.is_within_unit(EPS));
        // Camera covers its pane: crop aspect equals pane aspect.
        let pane_aspect = cam.dst.w * 1920.0 / (cam.dst.h * 1080.0);
        assert_close(cam.src.w * 16.0 / 9.0 / cam.src.h, pane_aspect);
        // Same corner radius in pixels on both panes.
        let px = |l: &Layer| l.corner_radius * (l.dst.w * 1920.0).min(l.dst.h * 1080.0);
        assert_close(px(screen), SPLIT_CORNER * 1080.0);
        assert_close(px(cam), SPLIT_CORNER * 1080.0);

        comp.split.camera_side = Side::Left;
        comp.split.camera_fraction = 0.9; // clamps to 0.40
        let layers = resolve(&comp, &m);
        assert_close(layers[1].dst.w, SPLIT_MAX);
        assert!(layers[1].dst.x < layers[0].dst.x);
        assert_close(layers[0].dst.x, layers[1].dst.x + SPLIT_MAX + SPLIT_GAP);
        assert_close(layers[1].dst.h, layers[0].dst.h);
    }

    #[test]
    fn split_with_tall_window_uses_full_height() {
        // A portrait window inside a portrait canvas: screen is height-limited.
        let m = MediaShape { canvas: CanvasSize { width: 1080, height: 1350 }, screen_aspect: Some(0.8), camera_aspect: Some(16.0 / 9.0) };
        let comp = Composition { layout: LayoutKind::Split, ..Default::default() };
        let l = resolve(&comp, &m);
        assert_close(l[1].dst.h, l[0].dst.h);
        assert!(l[0].dst.is_within_unit(EPS) && l[1].dst.is_within_unit(EPS));
    }

    #[test]
    fn missing_media_forces_layout() {
        let mut m = media(1280, 720, None);
        let comp = Composition::default();
        let l = resolve(&comp, &m);
        assert_eq!(l.len(), 1);
        assert_eq!(l[0].source, LayerSource::Screen);
        m.screen_aspect = None;
        m.camera_aspect = Some(16.0 / 9.0);
        let l = resolve(&comp, &m);
        assert_eq!(l.len(), 1);
        assert_eq!(l[0].source, LayerSource::Camera);
        assert_eq!(l[0].dst, NRect::FULL);
    }

    #[test]
    fn hidden_camera_is_not_drawn() {
        let m = media(1920, 1080, Some(16.0 / 9.0));
        let comp = Composition { camera_visible: false, ..Default::default() };
        assert_eq!(resolve(&comp, &m).len(), 1);
    }

    #[test]
    fn plan_applies_trim_and_events() {
        let m = media(1920, 1080, Some(16.0 / 9.0));
        let base = Composition::default();
        let split = Composition { layout: LayoutKind::Split, ..base };
        let hidden = Composition { camera_visible: false, ..base };
        let s = 1_000_000_000;
        let events = vec![
            CompositionEvent { at_nanos: 0, composition: base },
            CompositionEvent { at_nanos: 2 * s, composition: split },
            CompositionEvent { at_nanos: 5 * s, composition: hidden },
            CompositionEvent { at_nanos: 9 * s, composition: base },
        ];
        let plan = build_render_plan(PlanInput {
            media: m,
            fps: 30,
            background: "#000000",
            source_duration_nanos: 10 * s,
            trim: Some(Trim { start_nanos: 3 * s, end_nanos: 8 * s }),
            events: &events,
            fallback: base,
            audio: AudioMix { microphone_gain: 1.0, system_audio_gain: 1.0 },
            screen_offset_nanos: 0,
            camera_offset_nanos: 0,
            ink: &[],
        });
        assert_eq!(plan.source_start_nanos, 3 * s);
        assert_eq!(plan.duration_nanos, 5 * s);
        assert_eq!(plan.keyframes.len(), 2);
        // Split was in force at trim start.
        assert_close(plan.keyframes[0].layers[1].dst.w, SPLIT_DEFAULT);
        assert_eq!(plan.keyframes[1].at_nanos, 2 * s);
        assert_eq!(plan.keyframes[1].layers.len(), 1);
        // Mid-transition the camera fades out.
        let mid = plan.layers_at(2 * s - LIVE_TRANSITION_NANOS / 2);
        let cam = mid.iter().find(|l| l.source == LayerSource::Camera).unwrap();
        assert!(cam.opacity > 0.0 && cam.opacity < 1.0);
        assert_eq!(plan.layers_at(3 * s).len(), 1);
    }

    #[test]
    fn trim_outside_source_is_clamped() {
        assert_eq!(effective_trim(Some(Trim { start_nanos: -5, end_nanos: 99 }), 50), (0, 50));
        assert_eq!(effective_trim(Some(Trim { start_nanos: 40, end_nanos: 10 }), 50), (40, 40));
        assert_eq!(effective_trim(None, 50), (0, 50));
    }

    fn stroke(id: &str, from: i64, to: i64) -> InkStroke {
        use tandem_protocol::{InkPoint, InkTool};
        InkStroke {
            id: id.into(),
            tool: InkTool::Pen,
            color: "#7c5cff".into(),
            width: 0.004,
            points: vec![InkPoint { x: 0.1, y: 0.1, t_nanos: from }, InkPoint { x: 0.2, y: 0.2, t_nanos: to }],
            persistent: false,
            cleared_nanos: None,
        }
    }

    #[test]
    fn locked_ink_stays_until_cleared_and_clears_cut_fading_ink() {
        use tandem_protocol::{clear_ink, INK_FADE_NANOS};
        let s = 1_000_000_000;
        let locked = InkStroke { persistent: true, ..stroke("locked", s, 2 * s) };
        assert_eq!(locked.opacity_at(60 * s), 1.0);
        assert_eq!(locked.gone_nanos(), i64::MAX);
        let mut all = vec![locked, stroke("fading", 9 * s, 9 * s + 1), stroke("later", 20 * s, 21 * s)];
        clear_ink(&mut all, 10 * s);
        assert_eq!(all[0].cleared_nanos, Some(10 * s));
        assert_eq!(all[1].cleared_nanos, Some(10 * s)); // cut short of its 3 s hold
        assert_eq!(all[2].cleared_nanos, None); // not drawn yet
        assert_close(all[0].opacity_at(10 * s + INK_FADE_NANOS / 2), 0.5);
        assert_eq!(all[0].gone_nanos(), 10 * s + INK_FADE_NANOS);
        // Trimming moves the clear with the stroke.
        assert_eq!(all[0].shifted(-5 * s).cleared_nanos, Some(5 * s));
    }

    #[test]
    fn plan_keeps_ink_visible_in_trim_on_output_time() {
        use tandem_protocol::{INK_FADE_NANOS, INK_HOLD_NANOS};
        let s = 1_000_000_000;
        let base = Composition::default();
        let ink = vec![
            stroke("before", 0, s / 2), // gone at 4.1 s: before the trim
            stroke("fading", s, 1_800_000_000), // fades 4.8–5.4 s: mid-fade at the trim start
            stroke("inside", 6 * s, 7 * s),
            stroke("after", 9 * s, 9 * s + 1), // starts after trim end
        ];
        let plan = build_render_plan(PlanInput {
            media: media(1920, 1080, None),
            fps: 30,
            background: "#000000",
            source_duration_nanos: 10 * s,
            trim: Some(Trim { start_nanos: 5 * s, end_nanos: 8 * s }),
            events: &[],
            fallback: base,
            audio: AudioMix { microphone_gain: 1.0, system_audio_gain: 1.0 },
            screen_offset_nanos: 0,
            camera_offset_nanos: 0,
            ink: &ink,
        });
        let ids: Vec<&str> = plan.ink.iter().map(|k| k.id.as_str()).collect();
        assert_eq!(ids, ["fading", "inside"]);
        assert_eq!(plan.ink[1].start_nanos(), s);
        // The fading stroke is part-way through its fade at output 0.
        let o = plan.ink[0].opacity_at(0);
        assert!(o > 0.0 && o < 1.0, "{o}");
        assert_eq!(plan.ink[0].opacity_at(INK_FADE_NANOS + INK_HOLD_NANOS), 0.0);
    }

    #[test]
    fn ink_appears_as_drawn_and_fades_after_hold() {
        use tandem_protocol::{INK_FADE_NANOS, INK_HOLD_NANOS};
        let k = stroke("a", 100, 200);
        assert_eq!(k.opacity_at(99), 0.0);
        assert_eq!(k.visible_points(150), 1);
        assert_eq!(k.visible_points(200), 2);
        assert_eq!(k.opacity_at(200 + INK_HOLD_NANOS), 1.0);
        assert_close(k.opacity_at(200 + INK_HOLD_NANOS + INK_FADE_NANOS / 2), 0.5);
        assert_eq!(k.opacity_at(k.gone_nanos()), 0.0);
    }
}
