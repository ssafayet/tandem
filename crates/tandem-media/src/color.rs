//! Pixel format conversion. YUV is BT.709, limited (video) range, as the macOS helper records.
//!
//! All conversions use 16-bit fixed-point integer arithmetic.

use crate::FrameRef;

// RGB → YUV, ×2¹⁶. Y = 16 + 219/255·(Kr R + Kg G + Kb B); Cb, Cr = 128 ± 224/255·… (rows of the
// chroma matrices sum to zero, so greys map to exactly 128).
const YR: i32 = 11966;
const YG: i32 = 40254;
const YB: i32 = 4064;
const UR: i32 = -6596;
const UG: i32 = -22188;
const UB: i32 = 28784;
const VR: i32 = 28784;
const VG: i32 = -26145;
const VB: i32 = -2639;

// YUV → RGB, ×2¹⁶.
const KY: i32 = 76309; // 255/219
const KRV: i32 = 117489;
const KGU: i32 = 13975;
const KGV: i32 = 34925;
const KBU: i32 = 138438;

const HALF: i32 = 1 << 15;

#[inline(always)]
fn luma(b: i32, g: i32, r: i32) -> u8 {
    ((YR * r + YG * g + YB * b + (16 << 16) + HALF) >> 16) as u8
}

/// BGRA → NV12. `width` and `height` must be even. `y` has `width * height` bytes and `uv`
/// `width * height / 2` (interleaved U, V at half resolution, chroma averaged over 2×2).
pub fn bgra_to_nv12(src: FrameRef, y: &mut [u8], uv: &mut [u8]) {
    let (w, h) = (src.width as usize, src.height as usize);
    assert!(w % 2 == 0 && h % 2 == 0, "NV12 needs even dimensions");
    assert!(crate::image::valid(&src), "invalid source frame");
    assert!(y.len() >= w * h && uv.len() >= w * h / 2, "NV12 planes too small");
    for row in 0..h / 2 {
        let s0 = &src.data[2 * row * src.stride..][..w * 4];
        let s1 = &src.data[(2 * row + 1) * src.stride..][..w * 4];
        let (y01, _) = y[2 * row * w..].split_at_mut(2 * w);
        let (y0, y1) = y01.split_at_mut(w);
        let uv_row = &mut uv[row * w..][..w];
        for ((((p0, p1), y0), y1), uv) in s0
            .as_chunks::<8>().0.iter()
            .zip(s1.as_chunks::<8>().0.iter())
            .zip(y0.as_chunks_mut::<2>().0.iter_mut())
            .zip(y1.as_chunks_mut::<2>().0.iter_mut())
            .zip(uv_row.as_chunks_mut::<2>().0.iter_mut())
        {
            let px = |s: &[u8], i: usize| (s[i] as i32, s[i + 1] as i32, s[i + 2] as i32);
            let (b0, g0, r0) = px(p0, 0);
            let (b1, g1, r1) = px(p0, 4);
            let (b2, g2, r2) = px(p1, 0);
            let (b3, g3, r3) = px(p1, 4);
            y0[0] = luma(b0, g0, r0);
            y0[1] = luma(b1, g1, r1);
            y1[0] = luma(b2, g2, r2);
            y1[1] = luma(b3, g3, r3);
            let (b, g, r) = (b0 + b1 + b2 + b3, g0 + g1 + g2 + g3, r0 + r1 + r2 + r3);
            // Sums are 4× the average: shift by 18 instead of 16.
            uv[0] = ((UR * r + UG * g + UB * b + (128 << 18) + (1 << 17)) >> 18) as u8;
            uv[1] = ((VR * r + VG * g + VB * b + (128 << 18) + (1 << 17)) >> 18) as u8;
        }
    }
}

#[inline(always)]
fn clamp8(v: i32) -> u8 {
    (v >> 16).clamp(0, 255) as u8
}

/// Chroma terms shared by the pixels of a U, V pair: (R, G, B) offsets ×2¹⁶, rounding included.
#[inline(always)]
fn chroma(u: u8, v: u8) -> (i32, i32, i32) {
    let (u, v) = (u as i32 - 128, v as i32 - 128);
    (KRV * v + HALF, HALF - KGU * u - KGV * v, KBU * u + HALF)
}

#[inline(always)]
fn put(out: &mut [u8], y: u8, (cr, cg, cb): (i32, i32, i32)) {
    let l = KY * (y as i32 - 16);
    out[..4].copy_from_slice(&[clamp8(l + cb), clamp8(l + cg), clamp8(l + cr), 255]);
}

/// NV12 → BGRA (opaque). Strides are in bytes.
pub fn nv12_to_bgra(y: &[u8], y_stride: usize, uv: &[u8], uv_stride: usize, width: u32, height: u32, out: &mut [u8]) {
    let (w, h) = (width as usize, height as usize);
    assert!(out.len() >= w * h * 4, "output too small");
    let cw = w.div_ceil(2);
    for row in 0..h {
        let yr = &y[row * y_stride..][..w];
        let uvr = &uv[(row / 2) * uv_stride..][..cw * 2];
        let o = &mut out[row * w * 4..][..w * 4];
        for ((ys, c), o) in yr.as_chunks::<2>().0.iter().zip(uvr.as_chunks::<2>().0.iter()).zip(o.as_chunks_mut::<8>().0.iter_mut()) {
            let k = chroma(c[0], c[1]);
            put(&mut o[..4], ys[0], k);
            put(&mut o[4..], ys[1], k);
        }
        if w % 2 == 1 {
            put(&mut o[(w - 1) * 4..], yr[w - 1], chroma(uvr[cw * 2 - 2], uvr[cw * 2 - 1]));
        }
    }
}

/// YUY2 (Y0 U Y1 V) → BGRA (opaque). `stride` in bytes.
pub fn yuy2_to_bgra(src: &[u8], stride: usize, width: u32, height: u32, out: &mut [u8]) {
    let (w, h) = (width as usize, height as usize);
    assert!(out.len() >= w * h * 4, "output too small");
    let pairs = w.div_ceil(2);
    for row in 0..h {
        let s = &src[row * stride..][..pairs * 4];
        let o = &mut out[row * w * 4..][..w * 4];
        for (q, o) in s.as_chunks::<4>().0.iter().zip(o.as_chunks_mut::<8>().0.iter_mut()) {
            let k = chroma(q[1], q[3]);
            put(&mut o[..4], q[0], k);
            put(&mut o[4..], q[2], k);
        }
        if w % 2 == 1 {
            let q = &s[(pairs - 1) * 4..];
            put(&mut o[(w - 1) * 4..], q[0], chroma(q[1], q[3]));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn image(w: u32, h: u32, f: impl Fn(u32, u32) -> [u8; 4]) -> Vec<u8> {
        (0..h).flat_map(|y| (0..w).map(move |x| (x, y))).flat_map(|(x, y)| f(x, y)).collect()
    }

    fn to_nv12(data: &[u8], w: u32, h: u32) -> (Vec<u8>, Vec<u8>) {
        let mut y = vec![0; (w * h) as usize];
        let mut uv = vec![0; (w * h / 2) as usize];
        bgra_to_nv12(FrameRef::new(data, w, h), &mut y, &mut uv);
        (y, uv)
    }

    #[test]
    fn known_values() {
        for (px, yv, u, v) in [
            ([255, 255, 255, 255], 235, 128, 128),
            ([0, 0, 0, 255], 16, 128, 128),
            ([128, 128, 128, 0], 126, 128, 128),
            // BT.709 primaries (B, G, R): red, green, blue.
            ([0, 0, 255, 255], 63, 102, 240),
            ([0, 255, 0, 255], 173, 42, 26),
            ([255, 0, 0, 255], 32, 240, 118),
        ] {
            let data = px.repeat(4);
            let (y, uv) = to_nv12(&data, 2, 2);
            assert_eq!(y, vec![yv; 4], "{px:?}");
            assert_eq!(uv, vec![u, v], "{px:?}");
        }
    }

    #[test]
    fn chroma_is_averaged_over_2x2() {
        // Left column red, right column blue: one chroma sample = average of the four.
        let data = image(2, 2, |x, _| if x == 0 { [0, 0, 255, 255] } else { [255, 0, 0, 255] });
        let (y, uv) = to_nv12(&data, 2, 2);
        assert_eq!(y, vec![63, 32, 63, 32]);
        let avg = image(2, 2, |_, _| [128, 0, 128, 255]);
        let (_, uv_avg) = to_nv12(&avg, 2, 2);
        for (a, b) in uv.iter().zip(&uv_avg) {
            assert!((*a as i32 - *b as i32).abs() <= 1);
        }
    }

    fn round_trip_err(px: [u8; 4]) -> i32 {
        let data = px.repeat(16);
        let (y, uv) = to_nv12(&data, 4, 4);
        let mut out = vec![0; 64];
        nv12_to_bgra(&y, 4, &uv, 4, 4, 4, &mut out);
        out.as_chunks::<4>().0.iter().map(|o| (0..3).map(|c| (o[c] as i32 - px[c] as i32).abs()).max().unwrap()).max().unwrap()
    }

    #[test]
    fn round_trip_greys_and_primaries() {
        for v in (0..=255).step_by(5) {
            assert!(round_trip_err([v, v, v, 255]) <= 1, "grey {v}");
        }
        for px in [
            [0, 0, 255, 255],
            [0, 255, 0, 255],
            [255, 0, 0, 255],
            [255, 255, 0, 255],
            [0, 255, 255, 255],
            [255, 0, 255, 255],
            [40, 120, 200, 255],
        ] {
            assert!(round_trip_err(px) <= 3, "{px:?}: {}", round_trip_err(px));
        }
    }

    #[test]
    fn nv12_honours_strides_and_alpha() {
        let (w, h) = (4u32, 2u32);
        let data = image(w, h, |x, _| [x as u8 * 60, 100, 50, 7]);
        let (y, uv) = to_nv12(&data, w, h);
        // Re-pack with padding.
        let mut yp = vec![0; 8 * 2];
        let mut uvp = vec![0; 6];
        for r in 0..2 {
            yp[r * 8..r * 8 + 4].copy_from_slice(&y[r * 4..r * 4 + 4]);
        }
        uvp[..4].copy_from_slice(&uv);
        let mut a = vec![0; 32];
        let mut b = vec![0; 32];
        nv12_to_bgra(&y, 4, &uv, 4, w, h, &mut a);
        nv12_to_bgra(&yp, 8, &uvp, 6, w, h, &mut b);
        assert_eq!(a, b);
        assert!(a.as_chunks::<4>().0.iter().all(|p| p[3] == 255));
    }

    /// `cargo test -p tandem-media --release -- --ignored --nocapture bench_`
    #[test]
    #[ignore]
    fn bench_nv12_1440p() {
        let (w, h) = (2560u32, 1440u32);
        let data = image(w, h, |x, y| [(x % 251) as u8, (y % 241) as u8, ((x ^ y) % 256) as u8, 255]);
        let (mut y, mut uv) = (vec![0; (w * h) as usize], vec![0; (w * h / 2) as usize]);
        let mut out = vec![0; (w * h * 4) as usize];
        let n = 60;
        let t0 = std::time::Instant::now();
        for _ in 0..n {
            bgra_to_nv12(FrameRef::new(std::hint::black_box(&data), w, h), &mut y, &mut uv);
            std::hint::black_box((&mut y, &mut uv));
        }
        let fwd = t0.elapsed().as_secs_f64() * 1000.0 / n as f64;
        let t0 = std::time::Instant::now();
        for _ in 0..n {
            nv12_to_bgra(std::hint::black_box(&y), w as usize, &uv, w as usize, w, h, &mut out);
            std::hint::black_box(&mut out);
        }
        let back = t0.elapsed().as_secs_f64() * 1000.0 / n as f64;
        println!("2560x1440: bgra_to_nv12 {fwd:.2} ms, nv12_to_bgra {back:.2} ms");
    }

    #[test]
    fn yuy2_matches_nv12() {
        // White, black, then mid grey and a colour pair.
        let src = [235, 128, 16, 128, 126, 102, 126, 240];
        let mut out = vec![0; 16];
        yuy2_to_bgra(&src, 8, 4, 1, &mut out);
        assert_eq!(&out[..8], &[255, 255, 255, 255, 0, 0, 0, 255]);
        let (y, uv) = ([126u8, 126], [102u8, 240]);
        let mut nv = vec![0; 8];
        nv12_to_bgra(&y, 2, &uv, 2, 2, 1, &mut nv);
        assert_eq!(&out[8..], &nv[..]);
        // Odd width: the last pair's second luma is ignored.
        let mut odd = vec![0; 12];
        yuy2_to_bgra(&src, 8, 3, 1, &mut odd);
        assert_eq!(&odd[..], &out[..12]);
    }
}
