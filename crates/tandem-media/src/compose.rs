//! Draws a [`RenderPlan`] frame: background, then each layer's `src` crop into its `dst`
//! rectangle with rounded corners, mirroring and opacity, then the visible ink through the
//! screen layer. The rules are `RenderPlan::layers_at` and `docs/PROTOCOL.md` ("Ink in the
//! render plan"); this module makes no layout decisions.
//!
//! Implementation: the canvas is a tiny-skia pixmap holding BGRA bytes ("BGRA as RGBA": the
//! constant colours painted into it have R and B swapped, so no per-frame swizzle is needed and
//! the output is BGRA). Each layer is resampled straight from the borrowed source frame into the
//! canvas by a separable filter that folds crop, scale, mirroring and sub-pixel placement into
//! its weight tables (area averaging when shrinking, bilinear when growing), and blended through
//! an anti-aliased rounded-rectangle coverage mask rendered by tiny-skia. Ink is stroked by
//! tiny-skia, clipped by the screen layer's mask.

use tandem_protocol::{InkStroke, Layer, LayerSource, RenderPlan};
use tiny_skia::{Color, FillRule, LineCap, LineJoin, Mask, Paint, Path, PathBuilder, Pixmap, Rect, Stroke, Transform};

use crate::image::{valid, Resample};
use crate::FrameRef;

pub struct Compositor {
    width: u32,
    height: u32,
    canvas: Pixmap,
    /// Canvas-sized coverage mask, reused for every layer and for the ink clip.
    mask: Mask,
    resample: Resample,
    /// One resampled layer row.
    row: Vec<u8>,
}

impl Compositor {
    pub fn new(width: u32, height: u32) -> Self {
        let canvas = Pixmap::new(width, height).expect("canvas size must be non-zero");
        let mask = Mask::new(width, height).expect("canvas size must be non-zero");
        Self { width, height, canvas, mask, resample: Resample::default(), row: Vec::new() }
    }

    /// Draw the plan at output time `t` (ns). A missing source frame leaves its layer undrawn.
    /// Returns the canvas as BGRA8, `width * 4` bytes per row, opaque.
    ///
    /// Rectangles are mapped onto this compositor's size (normally `plan.width × plan.height`).
    /// Source alpha is ignored (sources are treated as opaque); a source with an invalid size or
    /// stride is treated as missing.
    pub fn render(&mut self, plan: &RenderPlan, t: i64, screen: Option<FrameRef>, camera: Option<FrameRef>) -> &[u8] {
        let [r, g, b] = hex_rgb(&plan.background);
        // Fill one row, then copy it down (much faster than a per-pixel fill).
        let row = self.width as usize * 4;
        let (first, rest) = self.canvas.data_mut().split_at_mut(row);
        for px in first.as_chunks_mut::<4>().0 {
            px.copy_from_slice(&[b, g, r, 255]);
        }
        for dst in rest.chunks_exact_mut(row) {
            dst.copy_from_slice(first);
        }
        let layers = plan.layers_at(t);
        for layer in layers.iter().filter(|l| l.opacity > 0.001) {
            let src = match layer.source {
                LayerSource::Screen => screen,
                LayerSource::Camera => camera,
            };
            if let Some(src) = src.filter(|s| s.width > 0 && s.height > 0 && valid(s)) {
                self.draw_layer(layer, src);
            }
        }
        if !plan.ink.is_empty() {
            if let Some(screen) = layers.iter().find(|l| l.source == LayerSource::Screen && l.opacity > 0.001) {
                self.draw_ink(&plan.ink, screen, t);
            }
        }
        self.canvas.data()
    }

    /// The layer's `dst` in canvas pixels.
    fn dst_px(&self, layer: &Layer) -> (f64, f64, f64, f64) {
        let (w, h) = (self.width as f64, self.height as f64);
        (layer.dst.x * w, layer.dst.y * h, layer.dst.w * w, layer.dst.h * h)
    }

    /// Fills the mask with the layer's anti-aliased rounded rectangle. False if it is empty.
    fn layer_mask(&mut self, layer: &Layer) -> bool {
        let (dx, dy, dw, dh) = self.dst_px(layer);
        self.mask.clear();
        match rounded_rect(dx, dy, dw, dh, layer.corner_radius * dw.min(dh)) {
            Some(path) => {
                self.mask.fill_path(&path, FillRule::Winding, true, Transform::identity());
                true
            }
            None => false,
        }
    }

    fn draw_layer(&mut self, layer: &Layer, src: FrameRef) {
        let (dx, dy, dw, dh) = self.dst_px(layer);
        let (cw, ch) = (layer.src.w * src.width as f64, layer.src.h * src.height as f64);
        if !(dw > 0.0 && dh > 0.0 && cw > 0.0 && ch > 0.0) {
            return;
        }
        // Canvas pixels touched by dst.
        let x0 = dx.floor().max(0.0) as u32;
        let y0 = dy.floor().max(0.0) as u32;
        let x1 = ((dx + dw).ceil() as u32).min(self.width);
        let y1 = ((dy + dh).ceil() as u32).min(self.height);
        if x1 <= x0 || y1 <= y0 || !self.layer_mask(layer) {
            return;
        }
        let (cx, cy) = (layer.src.x * src.width as f64, layer.src.y * src.height as f64);
        let (kx, ky) = (cw / dw, ch / dh);
        // Output pixel i covers canvas [x0+i, x0+i+1) → source cx + (canvas − dx)·kx, or measured
        // from dst's right edge when mirrored.
        let (ox, sx) = if layer.mirror { (cx + (dx + dw - x0 as f64) * kx, -kx) } else { (cx + (x0 as f64 - dx) * kx, kx) };
        let Self { width, canvas, mask, resample, row: line, .. } = self;
        let (bw, bh) = ((x1 - x0) as usize, (y1 - y0) as usize);
        resample.x.build(bw as u32, src.width, ox, sx);
        resample.x.pad(src.width);
        resample.y.build(bh as u32, src.height, cy + (y0 as f64 - dy) * ky, ky);

        let w = *width as usize;
        let (x0, y0) = (x0 as usize, y0 as usize);
        let op = (layer.opacity.clamp(0.0, 1.0) * 256.0).round() as u32;
        let mask = mask.data();
        let canvas = canvas.data_mut();
        let mask_row = |r: usize| &mask[(y0 + r) * w + x0..][..bw];
        line.resize(bw * 4, 0);
        resample.rows(
            src,
            |r| mask_row(r).iter().any(|&c| c != 0),
            |r, row| {
                row.write(line);
                let out = &mut canvas[((y0 + r) * w + x0) * 4..][..bw * 4];
                for ((&c, o), p) in mask_row(r).iter().zip(out.as_chunks_mut::<4>().0.iter_mut()).zip(line.as_chunks::<4>().0.iter()) {
                    if c == 0 {
                        continue;
                    }
                    let a = (c as u32 * op + 128) >> 8;
                    if a >= 255 {
                        o.copy_from_slice(&[p[0], p[1], p[2], 255]);
                    } else {
                        let blend = |s: u8, d: u8| {
                            let v = s as u32 * a + d as u32 * (255 - a) + 128;
                            ((v + (v >> 8)) >> 8) as u8
                        };
                        o[0] = blend(p[0], o[0]);
                        o[1] = blend(p[1], o[1]);
                        o[2] = blend(p[2], o[2]);
                    }
                }
            },
        );
    }

    fn draw_ink(&mut self, strokes: &[InkStroke], screen: &Layer, t: i64) {
        let mut visible = strokes.iter().filter(|s| s.opacity_at(t) > 0.001 && s.visible_points(t) > 0).peekable();
        if visible.peek().is_none() || !(screen.src.w > 0.0 && screen.src.h > 0.0) || !self.layer_mask(screen) {
            return;
        }
        let (dx, dy, dw, dh) = self.dst_px(screen);
        let map = |x: f64, y: f64| {
            ((dx + (x - screen.src.x) / screen.src.w * dw) as f32, (dy + (y - screen.src.y) / screen.src.h * dh) as f32)
        };
        let mut pts = Vec::new();
        for s in visible {
            pts.clear();
            pts.extend(s.points[..s.visible_points(t)].iter().map(|p| map(p.x, p.y)));
            let alpha = (s.alpha() * s.opacity_at(t) * screen.opacity).clamp(0.0, 1.0) as f32;
            let width = (s.width * dh / screen.src.h).max(1.0) as f32;
            let [r, g, b] = hex_rgb(&s.color);
            let mut paint = Paint { anti_alias: true, ..Paint::default() };
            let c = |v: u8| v as f32 / 255.0;
            paint.set_color(Color::from_rgba(c(b), c(g), c(r), alpha).unwrap_or(Color::BLACK));
            let first = pts[0];
            if pts.iter().all(|&p| p == first) {
                // A dot: what a zero-length segment with round caps draws.
                if let Some(dot) = PathBuilder::from_circle(first.0, first.1, width / 2.0) {
                    self.canvas.fill_path(&dot, &paint, FillRule::Winding, Transform::identity(), Some(&self.mask));
                }
                continue;
            }
            let Some(path) = ink_path(&pts) else { continue };
            let stroke = Stroke { width, line_cap: LineCap::Round, line_join: LineJoin::Round, ..Stroke::default() };
            self.canvas.stroke_path(&path, &paint, &stroke, Transform::identity(), Some(&self.mask));
        }
    }
}

/// Quadratic curves through the midpoints of consecutive points (the shared ink path rule).
fn ink_path(pts: &[(f32, f32)]) -> Option<Path> {
    let mut pb = PathBuilder::new();
    let (first, last) = (pts[0], pts[pts.len() - 1]);
    pb.move_to(first.0, first.1);
    for i in 1..pts.len().saturating_sub(1) {
        let (p, q) = (pts[i], pts[i + 1]);
        pb.quad_to(p.0, p.1, (p.0 + q.0) / 2.0, (p.1 + q.1) / 2.0);
    }
    pb.line_to(last.0, last.1);
    pb.finish()
}

/// Rounded rectangle; the radius is clamped to half the shorter side.
fn rounded_rect(x: f64, y: f64, w: f64, h: f64, radius: f64) -> Option<Path> {
    let r = radius.clamp(0.0, w.min(h) / 2.0) as f32;
    let (x, y, w, h) = (x as f32, y as f32, w as f32, h as f32);
    if r < 0.01 {
        return Some(PathBuilder::from_rect(Rect::from_xywh(x, y, w, h)?));
    }
    // Cubic approximation of a quarter circle.
    let k = r * 0.552_284_8;
    let (r1, b1) = (x + w, y + h);
    let mut pb = PathBuilder::new();
    pb.move_to(x + r, y);
    pb.line_to(r1 - r, y);
    pb.cubic_to(r1 - r + k, y, r1, y + r - k, r1, y + r);
    pb.line_to(r1, b1 - r);
    pb.cubic_to(r1, b1 - r + k, r1 - r + k, b1, r1 - r, b1);
    pb.line_to(x + r, b1);
    pb.cubic_to(x + r - k, b1, x, b1 - r + k, x, b1 - r);
    pb.line_to(x, y + r);
    pb.cubic_to(x, y + r - k, x + r - k, y, x + r, y);
    pb.close();
    pb.finish()
}

/// `#rrggbb` → RGB; anything else is black (as in the macOS exporter).
pub fn hex_rgb(hex: &str) -> [u8; 3] {
    let s = hex.trim();
    let s = s.strip_prefix('#').unwrap_or(s);
    if s.len() != 6 || !s.bytes().all(|c| c.is_ascii_hexdigit()) {
        return [0, 0, 0];
    }
    let v = u32::from_str_radix(s, 16).unwrap_or(0);
    [(v >> 16) as u8, (v >> 8) as u8, v as u8]
}

#[cfg(test)]
mod tests {
    use super::*;
    use tandem_protocol::{AudioMix, InkPoint, InkTool, Keyframe, NRect, INK_FADE_NANOS, INK_HOLD_NANOS};

    const S: i64 = 1_000_000_000;

    fn layer(source: LayerSource, src: NRect, dst: NRect) -> Layer {
        Layer { source, src, dst, corner_radius: 0.0, mirror: false, opacity: 1.0 }
    }

    fn plan(w: u32, h: u32, layers: Vec<Layer>) -> RenderPlan {
        RenderPlan {
            compositor_version: 1,
            width: w,
            height: h,
            fps: 30,
            background: "#102030".into(),
            source_start_nanos: 0,
            duration_nanos: 10 * S,
            screen_offset_nanos: 0,
            camera_offset_nanos: 0,
            keyframes: vec![Keyframe { at_nanos: 0, transition_nanos: 0, layers }],
            audio: AudioMix { microphone_gain: 1.0, system_audio_gain: 1.0 },
            ink: vec![],
        }
    }

    /// BGRA frame filled by `f(x, y)` → (b, g, r); alpha left at 0 to prove it is ignored.
    fn frame(w: u32, h: u32, f: impl Fn(u32, u32) -> [u8; 3]) -> Vec<u8> {
        let mut v = Vec::with_capacity((w * h * 4) as usize);
        for y in 0..h {
            for x in 0..w {
                let [b, g, r] = f(x, y);
                v.extend_from_slice(&[b, g, r, 0]);
            }
        }
        v
    }

    fn px(out: &[u8], w: u32, x: u32, y: u32) -> [u8; 4] {
        let i = ((y * w + x) * 4) as usize;
        [out[i], out[i + 1], out[i + 2], out[i + 3]]
    }

    const BG: [u8; 4] = [0x30, 0x20, 0x10, 255];

    fn close(a: [u8; 4], b: [u8; 4], tol: i32) -> bool {
        a.iter().zip(&b).all(|(x, y)| (*x as i32 - *y as i32).abs() <= tol)
    }

    #[test]
    fn background_only_and_missing_frames() {
        let p = plan(8, 6, vec![layer(LayerSource::Screen, NRect::FULL, NRect::FULL)]);
        let mut c = Compositor::new(8, 6);
        let out = c.render(&p, 0, None, None);
        assert_eq!(out.len(), 8 * 6 * 4);
        assert!(out.as_chunks::<4>().0.iter().all(|p| *p == BG));
        let mut bad = plan(2, 2, vec![]);
        bad.background = "nope".into();
        assert!(Compositor::new(2, 2).render(&bad, 0, None, None).as_chunks::<4>().0.iter().all(|p| *p == [0, 0, 0, 255]));
    }

    #[test]
    fn layer_fills_dst_and_ignores_alpha() {
        let src = frame(4, 4, |_, _| [200, 100, 50]);
        let p = plan(40, 20, vec![layer(LayerSource::Screen, NRect::FULL, NRect::new(0.25, 0.25, 0.5, 0.5))]);
        let mut c = Compositor::new(40, 20);
        let out = c.render(&p, 0, Some(FrameRef::new(&src, 4, 4)), None).to_vec();
        assert_eq!(px(&out, 40, 20, 10), [200, 100, 50, 255]);
        assert_eq!(px(&out, 40, 10, 5), [200, 100, 50, 255]); // top-left pixel of dst
        assert_eq!(px(&out, 40, 29, 14), [200, 100, 50, 255]); // bottom-right pixel of dst
        assert_eq!(px(&out, 40, 9, 5), BG);
        assert_eq!(px(&out, 40, 30, 10), BG);
        assert_eq!(px(&out, 40, 20, 4), BG);
        assert!(out.as_chunks::<4>().0.iter().all(|p| p[3] == 255));
    }

    #[test]
    fn rounded_corners() {
        let src = frame(10, 10, |_, _| [0, 255, 0]);
        let mut l = layer(LayerSource::Camera, NRect::FULL, NRect::new(0.0, 0.0, 1.0, 1.0));
        l.corner_radius = 0.5; // a circle
        let p = plan(40, 40, vec![l]);
        let mut c = Compositor::new(40, 40);
        let out = c.render(&p, 0, None, Some(FrameRef::new(&src, 10, 10))).to_vec();
        assert_eq!(px(&out, 40, 0, 0), BG);
        assert_eq!(px(&out, 40, 39, 39), BG);
        assert_eq!(px(&out, 40, 3, 3), BG);
        assert_eq!(px(&out, 40, 20, 20), [0, 255, 0, 255]);
        assert_eq!(px(&out, 40, 20, 0), [0, 255, 0, 255]);
        assert_eq!(px(&out, 40, 0, 20), [0, 255, 0, 255]);
        // Anti-aliased edge: some pixel on the diagonal is a mix.
        let edge = (0..20).map(|i| px(&out, 40, i, i)).find(|p| *p != BG && *p != [0, 255, 0, 255]);
        assert!(edge.is_some());
        // Radius beyond half the side is clamped (same circle).
        let mut l2 = p.keyframes[0].layers[0].clone();
        l2.corner_radius = 3.0;
        let out2 = c.render(&plan(40, 40, vec![l2]), 0, None, Some(FrameRef::new(&src, 10, 10))).to_vec();
        assert_eq!(out, out2);
    }

    #[test]
    fn crop_and_mirror_mapping() {
        // Source: four vertical bands 0..3 (values 10, 20, 30, 40 in blue).
        let src = frame(8, 2, |x, _| [10 * (x / 2 + 1) as u8, 0, 0]);
        let crop = NRect::new(0.5, 0.0, 0.5, 1.0); // bands 2 and 3
        let p = plan(20, 4, vec![layer(LayerSource::Screen, crop, NRect::FULL)]);
        let mut c = Compositor::new(20, 4);
        let out = c.render(&p, 0, Some(FrameRef::new(&src, 8, 2)), None).to_vec();
        assert_eq!(px(&out, 20, 2, 2)[0], 30);
        assert_eq!(px(&out, 20, 17, 2)[0], 40);
        let mut m = p.keyframes[0].layers[0].clone();
        m.mirror = true;
        let out = c.render(&plan(20, 4, vec![m]), 0, Some(FrameRef::new(&src, 8, 2)), None).to_vec();
        assert_eq!(px(&out, 20, 2, 2)[0], 40, "mirrored: right band now on the left");
        assert_eq!(px(&out, 20, 17, 2)[0], 30);
    }

    #[test]
    fn opacity_blends_and_order_is_bottom_to_top() {
        let red = frame(2, 2, |_, _| [0, 0, 255]);
        let white = frame(2, 2, |_, _| [255, 255, 255]);
        let mut cam = layer(LayerSource::Camera, NRect::FULL, NRect::new(0.0, 0.0, 0.5, 1.0));
        cam.opacity = 0.5;
        let p = plan(10, 10, vec![layer(LayerSource::Screen, NRect::FULL, NRect::FULL), cam]);
        let mut c = Compositor::new(10, 10);
        let out = c.render(&p, 0, Some(FrameRef::new(&red, 2, 2)), Some(FrameRef::new(&white, 2, 2))).to_vec();
        assert!(close(px(&out, 10, 2, 5), [128, 128, 255, 255], 1), "{:?}", px(&out, 10, 2, 5));
        assert_eq!(px(&out, 10, 7, 5), [0, 0, 255, 255]);
        // Opacity ≤ 0.001 is not drawn.
        let mut hidden = p.clone();
        hidden.keyframes[0].layers[1].opacity = 0.0005;
        let out = c.render(&hidden, 0, Some(FrameRef::new(&red, 2, 2)), Some(FrameRef::new(&white, 2, 2))).to_vec();
        assert_eq!(px(&out, 10, 2, 5), [0, 0, 255, 255]);
    }

    #[test]
    fn strided_source_and_downscale() {
        // 64×32 checkerboard of 1-pixel cells shrunk 8×: area averaging gives flat grey.
        let (w, h, stride) = (64u32, 32u32, 64 * 4 + 16);
        let mut data = vec![0u8; stride * h as usize];
        for y in 0..h as usize {
            for x in 0..w as usize {
                let v = if (x + y) % 2 == 0 { 255 } else { 0 };
                data[y * stride + x * 4..][..4].copy_from_slice(&[v, v, v, 0]);
            }
        }
        let src = FrameRef { data: &data, width: w, height: h, stride };
        let p = plan(8, 4, vec![layer(LayerSource::Screen, NRect::FULL, NRect::FULL)]);
        let out = Compositor::new(8, 4).render(&p, 0, Some(src), None).to_vec();
        assert!(out.as_chunks::<4>().0.iter().all(|p| close([p[0], p[1], p[2], p[3]], [128, 128, 128, 255], 1)));
    }

    #[test]
    fn transition_interpolates() {
        let src = frame(2, 2, |_, _| [0, 0, 255]);
        let mut p = plan(100, 10, vec![layer(LayerSource::Screen, NRect::FULL, NRect::new(0.0, 0.0, 0.1, 1.0))]);
        p.keyframes.push(Keyframe {
            at_nanos: 2 * S,
            transition_nanos: S,
            layers: vec![layer(LayerSource::Screen, NRect::FULL, NRect::new(0.9, 0.0, 0.1, 1.0))],
        });
        let mut c = Compositor::new(100, 10);
        let mid = c.render(&p, 3 * S / 2, Some(FrameRef::new(&src, 2, 2)), None).to_vec();
        assert_eq!(px(&mid, 100, 50, 5), [0, 0, 255, 255]);
        assert_eq!(px(&mid, 100, 5, 5), BG);
        assert_eq!(px(&mid, 100, 95, 5), BG);
    }

    fn stroke(points: &[(f64, f64)], t0: i64) -> InkStroke {
        InkStroke {
            id: "s".into(),
            tool: InkTool::Pen,
            color: "#ff0000".into(),
            width: 0.05,
            points: points.iter().enumerate().map(|(i, &(x, y))| InkPoint { x, y, t_nanos: t0 + i as i64 * 10_000_000 }).collect(),
            persistent: false,
            cleared_nanos: None,
        }
    }

    const RED: [u8; 4] = [0, 0, 255, 255];

    #[test]
    fn ink_drawn_through_screen_layer_and_clipped() {
        let src = frame(4, 4, |_, _| [255, 255, 255]);
        // Screen shows the left half of the source in the right half of the canvas.
        let screen = layer(LayerSource::Screen, NRect::new(0.0, 0.0, 0.5, 1.0), NRect::new(0.5, 0.0, 0.5, 1.0));
        let mut p = plan(100, 100, vec![screen]);
        // Horizontal line across the source at y = 0.5, from x = 0.1 to 0.9 (past the crop).
        p.ink = vec![stroke(&[(0.1, 0.5), (0.3, 0.5), (0.9, 0.5)], 0)];
        let mut c = Compositor::new(100, 100);
        let t = S;
        let out = c.render(&p, t, Some(FrameRef::new(&src, 4, 4)), None).to_vec();
        // x = 0.1 of the source → canvas 50 + 0.1/0.5·50 = 60.
        assert_eq!(px(&out, 100, 70, 50), RED);
        assert_eq!(px(&out, 100, 95, 50), RED);
        assert_eq!(px(&out, 100, 70, 60), [255, 255, 255, 255]);
        // Clipped to the screen layer: nothing on the background half.
        assert!((0..50).all(|x| px(&out, 100, x, 50) == BG));
        // Width = 0.05 × dst_h / src.h = 5 px: rows 48..52 are covered, 45 is not.
        assert_eq!(px(&out, 100, 80, 48), RED);
        assert_eq!(px(&out, 100, 80, 45), [255, 255, 255, 255]);

        // Faded away after hold + fade.
        let gone = p.ink[0].end_nanos() + INK_HOLD_NANOS + INK_FADE_NANOS + 1;
        let out = c.render(&p, gone, Some(FrameRef::new(&src, 4, 4)), None).to_vec();
        assert_eq!(px(&out, 100, 70, 50), [255, 255, 255, 255]);
        // Half-way through the fade: a pink blend.
        let half = p.ink[0].end_nanos() + INK_HOLD_NANOS + INK_FADE_NANOS / 2;
        let out = c.render(&p, half, Some(FrameRef::new(&src, 4, 4)), None).to_vec();
        assert!(close(px(&out, 100, 70, 50), [128, 128, 255, 255], 2), "{:?}", px(&out, 100, 70, 50));
        // Before it starts: nothing.
        let mut late = p.clone();
        late.ink = vec![stroke(&[(0.1, 0.5), (0.3, 0.5)], 5 * S)];
        let out = c.render(&late, S, Some(FrameRef::new(&src, 4, 4)), None).to_vec();
        assert_eq!(px(&out, 100, 70, 50), [255, 255, 255, 255]);
    }

    #[test]
    fn ink_progressive_dot_and_highlighter() {
        let src = frame(4, 4, |_, _| [255, 255, 255]);
        let mut p = plan(100, 100, vec![layer(LayerSource::Screen, NRect::FULL, NRect::FULL)]);
        p.ink = vec![stroke(&[(0.2, 0.2), (0.8, 0.2)], 0)];
        let mut c = Compositor::new(100, 100);
        // Only the first point is visible: a round dot of diameter 5 at (20, 20).
        let out = c.render(&p, 5_000_000, Some(FrameRef::new(&src, 4, 4)), None).to_vec();
        assert_eq!(px(&out, 100, 20, 20), RED);
        assert_eq!(px(&out, 100, 50, 20), [255, 255, 255, 255]);
        let out = c.render(&p, 10_000_000, Some(FrameRef::new(&src, 4, 4)), None).to_vec();
        assert_eq!(px(&out, 100, 50, 20), RED);
        // Highlighter at 40 %.
        p.ink[0].tool = InkTool::Highlighter;
        let out = c.render(&p, S, Some(FrameRef::new(&src, 4, 4)), None).to_vec();
        assert!(close(px(&out, 100, 50, 20), [153, 153, 255, 255], 2), "{:?}", px(&out, 100, 50, 20));
        // No screen layer: no ink.
        let mut cam_only = plan(100, 100, vec![layer(LayerSource::Camera, NRect::FULL, NRect::FULL)]);
        cam_only.ink = p.ink.clone();
        let out = c.render(&cam_only, S, None, Some(FrameRef::new(&src, 4, 4))).to_vec();
        assert_eq!(px(&out, 100, 50, 20), [255, 255, 255, 255]);
    }

    #[test]
    fn ink_clipped_to_rounded_corner() {
        let src = frame(4, 4, |_, _| [255, 255, 255]);
        let mut l = layer(LayerSource::Screen, NRect::FULL, NRect::FULL);
        l.corner_radius = 0.5;
        let mut p = plan(100, 100, vec![l]);
        p.ink = vec![stroke(&[(0.0, 0.0), (0.1, 0.1), (0.5, 0.5)], 0)];
        let out = Compositor::new(100, 100).render(&p, S, Some(FrameRef::new(&src, 4, 4)), None).to_vec();
        assert_eq!(px(&out, 100, 2, 2), BG, "outside the circle");
        assert_eq!(px(&out, 100, 40, 40), RED);
    }

    /// `cargo test -p tandem-media --release -- --ignored --nocapture bench_`
    #[test]
    #[ignore]
    fn bench_render_1080p() {
        let screen = frame(2560, 1600, |x, y| [(x % 251) as u8, (y % 241) as u8, ((x + y) % 239) as u8]);
        let camera = frame(1280, 720, |x, y| [(y % 200) as u8, (x % 180) as u8, 90]);
        // 16:10 screen letterboxed into 16:9 with rounded corners, square-cropped mirrored
        // camera circle bottom-right.
        let mut scr = layer(LayerSource::Screen, NRect::FULL, NRect::new(0.0625, 0.025, 0.875, 0.95 * 0.98));
        scr.corner_radius = 0.02;
        let mut cam = layer(LayerSource::Camera, NRect::new(0.21875, 0.0, 0.5625, 1.0), NRect::new(0.78, 0.66, 0.18, 0.32));
        cam.corner_radius = 0.5;
        cam.mirror = true;
        let mut p = plan(1920, 1080, vec![scr, cam]);
        let mut c = Compositor::new(1920, 1080);
        let (s, k) = (FrameRef::new(&screen, 2560, 1600), FrameRef::new(&camera, 1280, 720));
        let time = |c: &mut Compositor, p: &RenderPlan, n: u32| {
            let t0 = std::time::Instant::now();
            for i in 0..n {
                std::hint::black_box(c.render(p, 2 * S + i as i64, Some(s), Some(k)));
            }
            t0.elapsed().as_secs_f64() * 1000.0 / n as f64
        };
        let first = time(&mut c, &p, 1);
        let steady = time(&mut c, &p, 60);
        p.ink = vec![stroke(&(0..200).map(|i| (0.1 + i as f64 * 0.004, 0.5 + (i as f64 * 0.1).sin() * 0.1)).collect::<Vec<_>>(), 0)];
        let ink = time(&mut c, &p, 30);
        // A 4K screen into a small window (heavy downscale).
        let big = frame(3840, 2160, |x, y| [(x % 251) as u8, (y % 241) as u8, 7]);
        let small = plan(1280, 720, vec![layer(LayerSource::Screen, NRect::FULL, NRect::new(0.3, 0.3, 0.4, 0.4))]);
        let mut c2 = Compositor::new(1280, 720);
        let t0 = std::time::Instant::now();
        for _ in 0..30 {
            std::hint::black_box(c2.render(&small, 0, Some(FrameRef::new(&big, 3840, 2160)), None));
        }
        let shrink = t0.elapsed().as_secs_f64() * 1000.0 / 30.0;
        println!("render 1920x1080 (2560x1600 screen + 1280x720 camera): first {first:.2} ms, steady {steady:.2} ms/frame, with 200-point ink {ink:.2} ms/frame; 3840x2160 into 512x288 on 1280x720: {shrink:.2} ms/frame");
    }

    #[test]
    fn hex_parsing() {
        assert_eq!(hex_rgb("#ff8000"), [255, 128, 0]);
        assert_eq!(hex_rgb(" 0a0B0c "), [10, 11, 12]);
        assert_eq!(hex_rgb("#fff"), [0, 0, 0]);
        assert_eq!(hex_rgb("+12345"), [0, 0, 0]);
    }
}
