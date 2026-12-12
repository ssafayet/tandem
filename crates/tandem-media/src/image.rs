//! Scaling and still images.

use std::fs;
use std::io::{self, BufWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use crate::{Frame, FrameRef};

/// Fit `width`×`height` inside a `max_w`×`max_h` box oriented like the source (the larger
/// bound applies to the longer side), never upscaling, rounded to even sizes ≥ 2. Same rule as
/// `fitEven` in the macOS helper.
pub fn fit_even(width: u32, height: u32, max_w: u32, max_h: u32) -> (u32, u32) {
    let (w, h) = (width as f64, height as f64);
    let landscape = w >= h;
    let (lo, hi) = (max_w.min(max_h) as f64, max_w.max(max_h) as f64);
    let (bw, bh) = if landscape { (hi, lo) } else { (lo, hi) };
    let scale = (bw / w).min(bh / h).min(1.0);
    // Swift's `rounded()` rounds half away from zero, like `f64::round`.
    let even = |v: f64| ((v * scale / 2.0).round() as u32 * 2).max(2);
    (even(w), even(h))
}

/// Resize to `width`×`height`: area averaging when shrinking, bilinear when growing.
pub fn scale(src: FrameRef, width: u32, height: u32) -> Frame {
    assert!(valid(&src), "invalid source frame");
    let mut out = Frame { data: vec![0; width as usize * height as usize * 4], width, height };
    if width == 0 || height == 0 {
        return out;
    }
    let mut rs = Resample::default();
    rs.x.build(width, src.width, 0.0, src.width as f64 / width as f64);
    rs.x.pad(src.width);
    rs.y.build(height, src.height, 0.0, src.height as f64 / height as f64);
    let row_len = width as usize * 4;
    rs.rows(src, |_| true, |r, row| row.write(&mut out.data[r * row_len..(r + 1) * row_len]));
    out
}

/// Flip horizontally in place.
pub fn mirror(frame: &mut Frame) {
    let row_len = frame.width as usize * 4;
    if row_len == 0 {
        return;
    }
    for row in frame.data.chunks_exact_mut(row_len) {
        let w = row.len() / 4;
        for i in 0..w / 2 {
            let (a, b) = (i * 4, (w - 1 - i) * 4);
            for c in 0..4 {
                row.swap(a + c, b + c);
            }
        }
    }
}

/// Write an opaque PNG (atomically: temporary file, then rename).
pub fn write_png(path: &Path, src: FrameRef) -> io::Result<()> {
    check(&src)?;
    let rgb = to_rgb(src);
    write_atomic(path, |file| {
        let mut enc = png::Encoder::new(file, src.width, src.height);
        enc.set_color(png::ColorType::Rgb);
        enc.set_depth(png::BitDepth::Eight);
        let mut w = enc.write_header().map_err(io::Error::other)?;
        w.write_image_data(&rgb).map_err(io::Error::other)?;
        w.finish().map_err(io::Error::other)
    })
}

/// Write a JPEG, `quality` 1–100 (atomically).
pub fn write_jpeg(path: &Path, src: FrameRef, quality: u8) -> io::Result<()> {
    check(&src)?;
    let (w, h) = match (u16::try_from(src.width), u16::try_from(src.height)) {
        (Ok(w), Ok(h)) => (w, h),
        _ => return Err(io::Error::new(io::ErrorKind::InvalidInput, "image too large for JPEG")),
    };
    let rgb = to_rgb(src);
    write_atomic(path, |file| {
        let enc = jpeg_encoder::Encoder::new(file, quality.clamp(1, 100));
        enc.encode(&rgb, w, h, jpeg_encoder::ColorType::Rgb).map_err(|e| match e {
            jpeg_encoder::EncodingError::IoError(e) => e,
            e => io::Error::other(e.to_string()),
        })
    })
}

pub(crate) fn valid(f: &FrameRef) -> bool {
    let row = f.width as usize * 4;
    f.stride >= row && (f.height == 0 || f.data.len() >= f.stride * (f.height as usize - 1) + row)
}

fn check(f: &FrameRef) -> io::Result<()> {
    if f.width == 0 || f.height == 0 || !valid(f) {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "invalid image"));
    }
    Ok(())
}

fn to_rgb(src: FrameRef) -> Vec<u8> {
    let w = src.width as usize;
    let mut out = Vec::with_capacity(w * src.height as usize * 3);
    for y in 0..src.height as usize {
        let row = &src.data[y * src.stride..y * src.stride + w * 4];
        for px in row.as_chunks::<4>().0 {
            out.extend_from_slice(&[px[2], px[1], px[0]]);
        }
    }
    out
}

/// Writes to a temporary file next to `path`, then renames it over `path`, so readers never
/// see a partial file. The temporary file is removed on failure.
fn write_atomic(path: &Path, write: impl FnOnce(&mut BufWriter<fs::File>) -> io::Result<()>) -> io::Result<()> {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let name = path.file_name().ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "no file name"))?;
    let mut tmp_name = std::ffi::OsString::from(".");
    tmp_name.push(name);
    tmp_name.push(format!(".{}-{}.tmp", std::process::id(), COUNTER.fetch_add(1, Ordering::Relaxed)));
    let tmp: PathBuf = path.with_file_name(tmp_name);
    let result = (|| {
        let mut file = BufWriter::new(fs::File::create(&tmp)?);
        write(&mut file)?;
        file.flush()?;
        file.into_inner().map_err(|e| e.into_error())?.sync_all()?;
        fs::rename(&tmp, path)
    })();
    if result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    result
}

// ---------------------------------------------------------------------------------------------
// Separable resampler shared with the compositor.
//
// Each output pixel along an axis covers an interval of the source. Wider than one source pixel
// (shrinking), the output is the area average over that interval; otherwise it is the bilinear
// sample at the interval's centre (both agree at 1:1). Weights are 12-bit fixed point summing to
// exactly 4096, so the two passes fit in u32: vertical sums ≤ 255·4096, horizontal sums ≤
// 255·4096·4096 + rounding < 2³².

const WEIGHT_BITS: u32 = 12;
const ONE: u32 = 1 << WEIGHT_BITS;

/// Weight table for one axis.
#[derive(Default)]
pub(crate) struct Taps {
    /// Per output pixel: first source index, offset into `w`, tap count.
    idx: Vec<(u32, u32, u32)>,
    w: Vec<u16>,
    /// Source index range touched by all taps.
    min: u32,
    max: u32,
    scratch: Vec<f64>,
    /// The same table with every pixel padded (zero weights) to `fixed` taps, so the hot loop
    /// has no per-pixel branch on the tap count (which mispredicts when 2 and 3 alternate).
    fixed: usize,
    pfirst: Vec<u32>,
    pw: Vec<u16>,
}

impl Taps {
    /// `n_out` output pixels over a source axis of `src_len` pixels. Output pixel `i` covers
    /// source coordinates `origin + i·step .. origin + (i+1)·step` (`step < 0` mirrors).
    pub(crate) fn build(&mut self, n_out: u32, src_len: u32, origin: f64, step: f64) {
        self.idx.clear();
        self.w.clear();
        self.min = u32::MAX;
        self.max = 0;
        let len = src_len as f64;
        let last = src_len as i64 - 1;
        for i in 0..n_out as usize {
            let p0 = origin + i as f64 * step;
            let p1 = p0 + step;
            let (a, b) = if p0 <= p1 { (p0, p1) } else { (p1, p0) };
            self.scratch.clear();
            let first: i64;
            if b - a > 1.0 + 1e-9 {
                let (a, b) = (a.clamp(0.0, len), b.clamp(0.0, len));
                if b - a < 1e-6 {
                    first = (a.floor() as i64).clamp(0, last);
                    self.scratch.push(1.0);
                } else {
                    first = a.floor() as i64;
                    let end = (b.ceil() as i64).min(src_len as i64);
                    for k in first..end {
                        let k = k as f64;
                        self.scratch.push((b.min(k + 1.0) - a.max(k)).max(0.0));
                    }
                }
            } else {
                let c = (a + b) / 2.0 - 0.5;
                let k0 = c.floor();
                let f = c - k0;
                let (i0, i1) = ((k0 as i64).clamp(0, last), (k0 as i64 + 1).clamp(0, last));
                first = i0;
                if i0 == i1 {
                    self.scratch.push(1.0);
                } else {
                    self.scratch.push(1.0 - f);
                    self.scratch.push(f);
                }
            }
            // Quantize to exactly ONE, the rounding residue going to the largest tap.
            let total: f64 = self.scratch.iter().sum();
            let off = self.w.len();
            let mut sum = 0i64;
            let mut big = 0;
            for (t, &v) in self.scratch.iter().enumerate() {
                let q = (v / total * ONE as f64).round() as i64;
                sum += q;
                self.w.push(q as u16);
                if q > self.w[off + big] as i64 {
                    big = t;
                }
            }
            self.w[off + big] = (self.w[off + big] as i64 + ONE as i64 - sum) as u16;
            // Drop zero-weight taps at either end (e.g. bilinear exactly on a pixel).
            let lead = self.w[off..].iter().take_while(|&&w| w == 0).count();
            self.w.drain(off..off + lead);
            while self.w.last() == Some(&0) {
                self.w.pop();
            }
            let n = (self.w.len() - off) as u32;
            let first = (first + lead as i64) as u32;
            self.min = self.min.min(first);
            self.max = self.max.max(first + n);
            self.idx.push((first, off as u32, n));
        }
    }

    /// Builds the fixed-width form of the table (see `fixed`).
    pub(crate) fn pad(&mut self, src_len: u32) {
        let fixed = self.idx.iter().map(|t| t.2).max().unwrap_or(1);
        self.fixed = fixed as usize;
        self.pfirst.clear();
        self.pw.clear();
        self.min = u32::MAX;
        self.max = 0;
        for &(first, off, n) in &self.idx {
            // Taps lie within the source, so `fixed ≤ src_len` and the window fits.
            let start = first.min(src_len - fixed);
            let lead = (first - start) as usize;
            let base = self.pw.len();
            self.pw.resize(base + fixed as usize, 0);
            self.pw[base + lead..base + lead + n as usize].copy_from_slice(&self.w[off as usize..(off + n) as usize]);
            self.pfirst.push(start);
            self.min = self.min.min(start);
            self.max = self.max.max(start + fixed);
        }
    }
}

/// Reusable two-pass resampler state.
#[derive(Default)]
pub(crate) struct Resample {
    pub(crate) x: Taps,
    pub(crate) y: Taps,
    /// One vertically-filtered row: per source pixel, B G R A × weight.
    acc: Vec<[u32; 4]>,
}

/// One vertically-filtered source row, ready for horizontal sampling.
pub(crate) struct RowAcc<'a> {
    acc: &'a [[u32; 4]],
    x: &'a Taps,
}

/// Horizontal pass over a row for a fixed tap count `$n`, every lane and tap written out:
/// loops and array `map`s are not reliably unrolled or inlined at the workspace's
/// `opt-level = "s"`, which made this loop several times slower.
macro_rules! write_taps {
    ($row:expr, $out:expr, $n:literal, $($t:literal),+) => {{
        const SH: u32 = 2 * WEIGHT_BITS;
        const HALF: u32 = 1 << (SH - 1);
        let (acc, min) = ($row.acc, $row.x.min as usize);
        for ((&first, w), o) in $row.x.pfirst.iter().zip($row.x.pw.chunks_exact($n)).zip($out.as_chunks_mut::<4>().0.iter_mut()) {
            let a = &acc[first as usize - min..][..$n];
            o[0] = ((HALF $(+ a[$t][0] * w[$t] as u32)+) >> SH) as u8;
            o[1] = ((HALF $(+ a[$t][1] * w[$t] as u32)+) >> SH) as u8;
            o[2] = ((HALF $(+ a[$t][2] * w[$t] as u32)+) >> SH) as u8;
            o[3] = ((HALF $(+ a[$t][3] * w[$t] as u32)+) >> SH) as u8;
        }
    }};
}

impl RowAcc<'_> {
    /// Filters the whole row horizontally into `out` (BGRA, one pixel per output column).
    /// The `x` table must be padded.
    pub(crate) fn write(&self, out: &mut [u8]) {
        match self.x.fixed {
            1 => write_taps!(self, out, 1, 0),
            2 => write_taps!(self, out, 2, 0, 1),
            3 => write_taps!(self, out, 3, 0, 1, 2),
            4 => write_taps!(self, out, 4, 0, 1, 2, 3),
            _ => self.write_any(out),
        }
    }

    fn write_any(&self, out: &mut [u8]) {
        const SH: u32 = 2 * WEIGHT_BITS;
        let (min, n) = (self.x.min as usize, self.x.fixed);
        for ((&first, w), o) in self.x.pfirst.iter().zip(self.x.pw.chunks_exact(n)).zip(out.as_chunks_mut::<4>().0.iter_mut()) {
            let mut s = [1u32 << (SH - 1); 4];
            for (a, &w) in self.acc[first as usize - min..][..n].iter().zip(w) {
                mac(&mut s, a, w as u32);
            }
            o[0] = (s[0] >> SH) as u8;
            o[1] = (s[1] >> SH) as u8;
            o[2] = (s[2] >> SH) as u8;
            o[3] = (s[3] >> SH) as u8;
        }
    }
}

#[inline(always)]
fn mac(s: &mut [u32; 4], a: &[u32; 4], w: u32) {
    s[0] += a[0] * w;
    s[1] += a[1] * w;
    s[2] += a[2] * w;
    s[3] += a[3] * w;
}

impl Resample {
    /// For each output row `r` with `need(r)`, filters the source vertically and hands the row
    /// to `f`. `x` and `y` must have been built for `src`'s size.
    pub(crate) fn rows(&mut self, src: FrameRef, need: impl Fn(usize) -> bool, mut f: impl FnMut(usize, &RowAcc)) {
        if self.x.idx.is_empty() || self.y.idx.is_empty() {
            return;
        }
        let (x0, span) = (self.x.min as usize, (self.x.max - self.x.min) as usize);
        self.acc.resize(span, [0; 4]);
        for r in 0..self.y.idx.len() {
            if !need(r) {
                continue;
            }
            let (first, off, n) = self.y.idx[r];
            let acc = &mut self.acc[..span];
            let row = |t: usize| &src.data[(first as usize + t) * src.stride + x0 * 4..][..span * 4];
            let wt = |t: usize| self.y.w[off as usize + t] as u32;
            // The common tap counts are fused into one pass over the accumulator.
            match n {
                1 => {
                    let (r0, w0) = (row(0), wt(0));
                    for (a, p) in acc.iter_mut().zip(r0.as_chunks::<4>().0.iter()) {
                        a[0] = p[0] as u32 * w0;
                        a[1] = p[1] as u32 * w0;
                        a[2] = p[2] as u32 * w0;
                        a[3] = p[3] as u32 * w0;
                    }
                }
                2 => {
                    let (r0, r1, w0, w1) = (row(0), row(1), wt(0), wt(1));
                    for ((a, p), q) in acc.iter_mut().zip(r0.as_chunks::<4>().0.iter()).zip(r1.as_chunks::<4>().0.iter()) {
                        a[0] = p[0] as u32 * w0 + q[0] as u32 * w1;
                        a[1] = p[1] as u32 * w0 + q[1] as u32 * w1;
                        a[2] = p[2] as u32 * w0 + q[2] as u32 * w1;
                        a[3] = p[3] as u32 * w0 + q[3] as u32 * w1;
                    }
                }
                _ => {
                    let (r0, r1, r2, w0, w1, w2) = (row(0), row(1), row(2), wt(0), wt(1), wt(2));
                    for (((a, p), q), u) in acc.iter_mut().zip(r0.as_chunks::<4>().0.iter()).zip(r1.as_chunks::<4>().0.iter()).zip(r2.as_chunks::<4>().0.iter()) {
                        a[0] = p[0] as u32 * w0 + q[0] as u32 * w1 + u[0] as u32 * w2;
                        a[1] = p[1] as u32 * w0 + q[1] as u32 * w1 + u[1] as u32 * w2;
                        a[2] = p[2] as u32 * w0 + q[2] as u32 * w1 + u[2] as u32 * w2;
                        a[3] = p[3] as u32 * w0 + q[3] as u32 * w1 + u[3] as u32 * w2;
                    }
                    for t in 3..n as usize {
                        let (rt, w) = (row(t), wt(t));
                        for (a, p) in acc.iter_mut().zip(rt.as_chunks::<4>().0.iter()) {
                            a[0] += p[0] as u32 * w;
                            a[1] += p[1] as u32 * w;
                            a[2] += p[2] as u32 * w;
                            a[3] += p[3] as u32 * w;
                        }
                    }
                }
            }
            f(r, &RowAcc { acc: &self.acc[..span], x: &self.x });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn solid(w: u32, h: u32, px: [u8; 4]) -> Frame {
        Frame { data: px.repeat((w * h) as usize), width: w, height: h }
    }

    #[test]
    fn fit_even_matches_swift() {
        // 3456·1080/2234 = 1670.76 → 835.38 pairs → 1670.
        assert_eq!(fit_even(3456, 2234, 1920, 1080), (1670, 1080));
        assert_eq!(fit_even(3456, 2234, 1080, 1920), (1670, 1080));
        assert_eq!(fit_even(2560, 1600, 1920, 1080), (1728, 1080));
        // Portrait: the larger bound goes to the height.
        assert_eq!(fit_even(1080, 1920, 1920, 1080), (1080, 1920));
        assert_eq!(fit_even(1440, 2560, 1920, 1080), (1080, 1920));
        assert_eq!(fit_even(1170, 2532, 1280, 720), (592, 1280)); // 591.47 → 592
        // Never upscales; odd sizes round to even.
        assert_eq!(fit_even(640, 480, 1920, 1080), (640, 480));
        assert_eq!(fit_even(641, 481, 1920, 1080), (642, 482));
        assert_eq!(fit_even(1, 1, 1920, 1080), (2, 2));
        assert_eq!(fit_even(4000, 2, 100, 100), (100, 2));
    }

    #[test]
    fn scale_solid_and_identity() {
        let f = solid(7, 5, [10, 20, 30, 255]);
        for (w, h) in [(3, 2), (14, 11), (7, 5), (1, 1)] {
            let s = scale(f.as_ref(), w, h);
            assert_eq!((s.width, s.height), (w, h));
            assert!(s.data.as_chunks::<4>().0.iter().all(|p| *p == [10, 20, 30, 255]), "{w}x{h}");
        }
        let g = Frame { data: (0..4 * 6 * 4).map(|i| (i * 7 % 256) as u8).collect(), width: 6, height: 4 };
        assert_eq!(scale(g.as_ref(), 6, 4).data, g.data);
    }

    #[test]
    fn scale_area_average_and_bilinear() {
        // 4×1 → 2×1 averages pairs.
        let f = Frame { data: vec![0, 0, 0, 255, 100, 100, 100, 255, 200, 0, 0, 255, 0, 0, 0, 255], width: 4, height: 1 };
        let s = scale(f.as_ref(), 2, 1);
        assert_eq!(&s.data, &[50, 50, 50, 255, 100, 0, 0, 255]);
        // 2×1 → 4×1 interpolates between the two pixels, clamped at the edges.
        let f = Frame { data: vec![0, 0, 0, 255, 200, 200, 200, 255], width: 2, height: 1 };
        let s = scale(f.as_ref(), 4, 1);
        let b: Vec<u8> = s.data.as_chunks::<4>().0.iter().map(|p| p[0]).collect();
        assert_eq!(b, vec![0, 50, 150, 200]);
    }

    #[test]
    fn scale_honours_stride() {
        let mut data = vec![0u8; 2 * 12];
        data[..8].copy_from_slice(&[1, 2, 3, 255, 1, 2, 3, 255]);
        data[12..20].copy_from_slice(&[1, 2, 3, 255, 1, 2, 3, 255]);
        let f = FrameRef { data: &data, width: 2, height: 2, stride: 12 };
        let s = scale(f, 1, 1);
        assert_eq!(s.data, vec![1, 2, 3, 255]);
    }

    #[test]
    fn mirror_flips_rows() {
        let mut f = Frame { data: vec![1, 1, 1, 1, 2, 2, 2, 2, 3, 3, 3, 3, 4, 4, 4, 4, 5, 5, 5, 5, 6, 6, 6, 6], width: 3, height: 2 };
        mirror(&mut f);
        let firsts: Vec<u8> = f.data.as_chunks::<4>().0.iter().map(|p| p[0]).collect();
        assert_eq!(firsts, vec![3, 2, 1, 6, 5, 4]);
    }

    fn gradient(w: u32, h: u32) -> Frame {
        let mut data = Vec::new();
        for y in 0..h {
            for x in 0..w {
                data.extend_from_slice(&[(x * 255 / w) as u8, (y * 255 / h) as u8, 200, 0]);
            }
        }
        Frame { data, width: w, height: h }
    }

    #[test]
    fn png_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("still.png");
        let f = gradient(33, 17);
        write_png(&path, f.as_ref()).unwrap();
        // Overwrite works too.
        write_png(&path, f.as_ref()).unwrap();
        let dec = png::Decoder::new(fs::File::open(&path).unwrap());
        let mut reader = dec.read_info().unwrap();
        let mut buf = vec![0; reader.output_buffer_size()];
        let info = reader.next_frame(&mut buf).unwrap();
        assert_eq!((info.width, info.height, info.color_type), (33, 17, png::ColorType::Rgb));
        for (rgb, bgra) in buf.as_chunks::<3>().0.iter().zip(f.data.as_chunks::<4>().0.iter()) {
            assert_eq!(rgb, &[bgra[2], bgra[1], bgra[0]]);
        }
        let names: Vec<_> = fs::read_dir(dir.path()).unwrap().map(|e| e.unwrap().file_name()).collect();
        assert_eq!(names, vec![std::ffi::OsString::from("still.png")], "no temp files left");
    }

    #[test]
    fn jpeg_written() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("thumb.jpg");
        let f = gradient(64, 48);
        write_jpeg(&path, f.as_ref(), 80).unwrap();
        let bytes = fs::read(&path).unwrap();
        assert_eq!(&bytes[..3], &[0xFF, 0xD8, 0xFF]);
        assert_eq!(&bytes[bytes.len() - 2..], &[0xFF, 0xD9]);
        // SOF0 carries the dimensions.
        let sof = bytes.windows(2).position(|w| w == [0xFF, 0xC0]).expect("baseline SOF");
        let h = u16::from_be_bytes([bytes[sof + 5], bytes[sof + 6]]);
        let w = u16::from_be_bytes([bytes[sof + 7], bytes[sof + 8]]);
        assert_eq!((w, h), (64, 48));
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
    }

    #[test]
    fn write_fails_cleanly() {
        let dir = tempfile::tempdir().unwrap();
        let f = gradient(4, 4);
        assert!(write_png(&dir.path().join("missing/x.png"), f.as_ref()).is_err());
        let empty = Frame::default();
        assert!(write_jpeg(&dir.path().join("x.jpg"), empty.as_ref(), 90).is_err());
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 0);
    }
}
