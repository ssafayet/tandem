//! Audio helpers. Samples are interleaved `f32` in −1..1 unless stated.

const NANOS: i128 = 1_000_000_000;
const FLOOR_DB: f32 = -160.0;
/// Largest gap the framer bridges with silence; beyond it a new run starts.
const MAX_GAP_NANOS: i64 = 10 * 1_000_000_000;

fn db(v: f64) -> f32 {
    if v > 0.0 {
        ((20.0 * v.log10()) as f32).max(FLOOR_DB)
    } else {
        FLOOR_DB
    }
}

/// Peak and RMS level in dBFS over blocks of `sample_rate / rate_hz` frames.
pub struct LevelMeter {
    /// Samples (not frames) per block.
    block: usize,
    count: usize,
    peak: f32,
    sum_sq: f64,
}

impl LevelMeter {
    pub fn new(sample_rate: u32, channels: u16, rate_hz: u32) -> Self {
        let frames = (sample_rate / rate_hz.max(1)).max(1) as usize;
        Self { block: frames * channels.max(1) as usize, count: 0, peak: 0.0, sum_sq: 0.0 }
    }
    /// Feed samples; returns `(peak_db, rms_db)` for each block completed (floored at −160 dB).
    pub fn push(&mut self, samples: &[f32]) -> Vec<(f32, f32)> {
        let mut out = Vec::new();
        let mut rest = samples;
        while !rest.is_empty() {
            let take = (self.block - self.count).min(rest.len());
            for &s in &rest[..take] {
                let a = s.abs();
                if a > self.peak {
                    self.peak = a;
                }
                self.sum_sq += (s as f64) * (s as f64);
            }
            self.count += take;
            rest = &rest[take..];
            if self.count == self.block {
                let rms = (self.sum_sq / self.block as f64).sqrt();
                out.push((db(self.peak as f64), db(rms)));
                self.count = 0;
                self.peak = 0.0;
                self.sum_sq = 0.0;
            }
        }
        out
    }
}

/// Cuts a live PCM stream into fixed frames (1024 for AAC) on the session clock.
///
/// Within a continuous run, frame times follow the sample count, so a device clock that drifts
/// slightly from the host clock does not jitter. When an incoming chunk's time is more than
/// `tolerance` away from where the count says it should be, the framer re-anchors: a gap ahead
/// is filled with silence (up to 10 s, beyond that it starts a new run), an overlap behind is
/// dropped.
pub struct AudioFramer {
    rate: i128,
    channels: usize,
    frame_len: usize,
    tolerance: i64,
    /// Current run: its start time and the frames placed since.
    run: Option<(i64, u64)>,
    /// The partial frame (fewer than `frame_len * channels` samples) and its first frame index.
    pending: Vec<f32>,
    pending_start: u64,
}

/// One fixed-size frame: `frame_len * channels` samples starting at `pts` (ns).
#[derive(Clone, Debug, PartialEq)]
pub struct AudioFrame {
    pub pts: i64,
    pub samples: Vec<f32>,
}

impl AudioFramer {
    pub fn new(sample_rate: u32, channels: u16, frame_len: usize, tolerance_nanos: i64) -> Self {
        let channels = channels.max(1) as usize;
        let frame_len = frame_len.max(1);
        Self {
            rate: sample_rate.max(1) as i128,
            channels,
            frame_len,
            tolerance: tolerance_nanos.max(0),
            run: None,
            pending: Vec::with_capacity(frame_len * channels),
            pending_start: 0,
        }
    }

    fn time_of(&self, anchor: i64, frames: u64) -> i64 {
        anchor + (frames as i128 * NANOS / self.rate) as i64
    }

    fn frames_in(&self, nanos: i64) -> u64 {
        ((nanos as i128 * self.rate + NANOS / 2) / NANOS) as u64
    }

    /// `pts` is the session time of the chunk's first sample.
    pub fn push(&mut self, pts: i64, samples: &[f32]) -> Vec<AudioFrame> {
        let mut out = Vec::new();
        let mut samples = &samples[..samples.len() - samples.len() % self.channels];
        match self.run {
            None => self.start_run(pts),
            Some((anchor, count)) => {
                let delta = pts - self.time_of(anchor, count);
                if delta > self.tolerance {
                    if delta <= MAX_GAP_NANOS {
                        let gap = self.frames_in(delta) as usize;
                        self.append(&mut out, None, gap);
                    } else {
                        out.extend(self.flush());
                        self.start_run(pts);
                    }
                } else if delta < -self.tolerance {
                    let drop = (self.frames_in(-delta) as usize).saturating_mul(self.channels);
                    samples = &samples[drop.min(samples.len())..];
                }
            }
        }
        let frames = samples.len() / self.channels;
        self.append(&mut out, Some(samples), frames);
        out
    }

    /// The partial frame, padded with silence, if any.
    ///
    /// The run ends here: the next chunk starts a new run at its own time, so the padding never
    /// pushes later audio off its timestamps.
    pub fn flush(&mut self) -> Option<AudioFrame> {
        let (anchor, _) = self.run.take()?;
        if self.pending.is_empty() {
            return None;
        }
        let mut samples = std::mem::replace(&mut self.pending, Vec::with_capacity(self.frame_len * self.channels));
        samples.resize(self.frame_len * self.channels, 0.0);
        Some(AudioFrame { pts: self.time_of(anchor, self.pending_start), samples })
    }

    fn start_run(&mut self, pts: i64) {
        self.run = Some((pts, 0));
        self.pending.clear();
        self.pending_start = 0;
    }

    /// Appends `frames` frames of `src` (or of silence) to the run, emitting full frames.
    fn append(&mut self, out: &mut Vec<AudioFrame>, src: Option<&[f32]>, frames: usize) {
        let Some((anchor, mut count)) = self.run else { return };
        let full = self.frame_len * self.channels;
        let mut left = frames * self.channels;
        let mut pos = 0;
        while left > 0 {
            let take = (full - self.pending.len()).min(left);
            match src {
                Some(s) => self.pending.extend_from_slice(&s[pos..pos + take]),
                None => self.pending.resize(self.pending.len() + take, 0.0),
            }
            pos += take;
            left -= take;
            if self.pending.len() == full {
                let samples = std::mem::replace(&mut self.pending, Vec::with_capacity(full));
                out.push(AudioFrame { pts: self.time_of(anchor, self.pending_start), samples });
                self.pending_start += self.frame_len as u64;
            }
        }
        count += frames as u64;
        self.run = Some((anchor, count));
    }
}

/// `dst[i] += src[i] * gain` over the shorter length.
pub fn mix_into(dst: &mut [f32], src: &[f32], gain: f32) {
    for (d, s) in dst.iter_mut().zip(src) {
        *d += *s * gain;
    }
}

/// Clamp and convert to 16-bit PCM.
///
/// Replaces `dst`'s contents (its allocation is reused).
pub fn to_i16(src: &[f32], dst: &mut Vec<i16>) {
    dst.clear();
    dst.extend(src.iter().map(|&s| (s.clamp(-1.0, 1.0) * 32767.0).round() as i16));
}

/// Convert between channel counts: mono → n duplicates, n → mono averages, else maps the first
/// `min` channels and silences the rest.
pub fn remix(src: &[f32], from: u16, to: u16) -> Vec<f32> {
    let (from, to) = (from.max(1) as usize, to.max(1) as usize);
    if from == to {
        return src.to_vec();
    }
    let frames = src.len() / from;
    let mut out = Vec::with_capacity(frames * to);
    for f in src.chunks_exact(from) {
        if from == 1 {
            out.resize(out.len() + to, f[0]);
        } else if to == 1 {
            out.push(f.iter().sum::<f32>() / from as f32);
        } else {
            let n = from.min(to);
            out.extend_from_slice(&f[..n]);
            out.resize(out.len() + to - n, 0.0);
        }
    }
    out
}

/// Streaming linear-interpolation resampler for interleaved audio.
///
/// Output frame `j` is the input interpolated at position `j · from / to`, computed with exact
/// integer arithmetic, so the output length never drifts: after `n` input frames it has produced
/// every output frame whose position lies before the last input frame (one frame of latency).
pub struct Resampler {
    from: u64,
    to: u64,
    channels: usize,
    /// Input frames received and output frames produced so far.
    inputs: u64,
    outputs: u64,
    /// The last input frame of the previous call (index `inputs − 1`).
    prev: Vec<f32>,
}

impl Resampler {
    pub fn new(from_rate: u32, to_rate: u32, channels: u16) -> Self {
        let channels = channels.max(1) as usize;
        let (from, to) = (from_rate.max(1) as u64, to_rate.max(1) as u64);
        let g = gcd(from, to);
        Self { from: from / g, to: to / g, channels, inputs: 0, outputs: 0, prev: vec![0.0; channels] }
    }

    pub fn process(&mut self, src: &[f32]) -> Vec<f32> {
        let ch = self.channels;
        let n = (src.len() / ch) as u64;
        if self.from == self.to {
            return src[..n as usize * ch].to_vec();
        }
        if n == 0 {
            return Vec::new();
        }
        let total = self.inputs + n;
        let estimate = (n * self.to / self.from + 2) as usize * ch;
        let mut out = Vec::with_capacity(estimate);
        let frame = |i: u64| -> &[f32] {
            if i < self.inputs {
                &self.prev
            } else {
                let k = (i - self.inputs) as usize * ch;
                &src[k..k + ch]
            }
        };
        loop {
            let pos = self.outputs as u128 * self.from as u128;
            let i0 = (pos / self.to as u128) as u64;
            if i0 + 1 >= total {
                break;
            }
            let frac = (pos % self.to as u128) as f32 / self.to as f32;
            let (a, b) = (frame(i0), frame(i0 + 1));
            out.extend(a.iter().zip(b).map(|(a, b)| a + (b - a) * frac));
            self.outputs += 1;
        }
        self.prev.copy_from_slice(&src[(n as usize - 1) * ch..n as usize * ch]);
        self.inputs = total;
        out
    }
}

fn gcd(mut a: u64, mut b: u64) -> u64 {
    while b != 0 {
        (a, b) = (b, a % b);
    }
    a
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sine(rate: u32, channels: usize, freq: f32, frames: usize) -> Vec<f32> {
        (0..frames)
            .flat_map(|i| {
                let v = (2.0 * std::f32::consts::PI * freq * i as f32 / rate as f32).sin();
                vec![v; channels]
            })
            .collect()
    }

    #[test]
    fn meter_full_scale_sine() {
        let mut m = LevelMeter::new(48_000, 2, 30);
        // 1 kHz: 1600-frame blocks hold whole periods.
        let s = sine(48_000, 2, 1000.0, 48_000);
        let mut levels = Vec::new();
        for chunk in s.chunks(1234) {
            levels.extend(m.push(chunk));
        }
        assert_eq!(levels.len(), 30);
        for (peak, rms) in levels {
            assert!(peak.abs() < 0.01, "peak {peak}");
            assert!((rms + 3.01).abs() < 0.02, "rms {rms}");
        }
    }

    #[test]
    fn meter_silence_and_partial_blocks() {
        let mut m = LevelMeter::new(48_000, 1, 10);
        assert!(m.push(&[0.0; 4799]).is_empty());
        assert_eq!(m.push(&[0.0; 2]), vec![(-160.0, -160.0)]);
        // The extra sample started the next block.
        let half = vec![0.5; 4799];
        let l = m.push(&half);
        assert_eq!(l.len(), 1);
        assert!((l[0].0 - 20.0 * 0.5f32.log10()).abs() < 1e-3);
        let tiny = m.push(&[1e-12; 4800]);
        assert_eq!(tiny, vec![(-160.0, -160.0)]);
    }

    const RATE: u32 = 48_000;
    const FRAME: usize = 1024;
    fn ns(frames: u64) -> i64 {
        (frames as i128 * 1_000_000_000 / RATE as i128) as i64
    }
    fn ramp(start: usize, frames: usize) -> Vec<f32> {
        (start..start + frames).flat_map(|i| [i as f32, -(i as f32)]).collect()
    }

    #[test]
    fn framer_continuous_run_follows_sample_count() {
        let mut f = AudioFramer::new(RATE, 2, FRAME, 5_000_000);
        let mut frames = Vec::new();
        let mut sent = 0usize;
        // Chunks of 480 frames whose timestamps jitter by up to ±2 ms.
        for k in 0..100 {
            let jitter = [0i64, 2_000_000, -1_500_000, 700_000][k % 4];
            frames.extend(f.push(1_000 + ns(sent as u64) + jitter, &ramp(sent, 480)));
            sent += 480;
        }
        assert_eq!(frames.len(), sent / FRAME);
        for (i, fr) in frames.iter().enumerate() {
            assert_eq!(fr.pts, 1_000 + ns((i * FRAME) as u64));
            assert_eq!(fr.samples.len(), FRAME * 2);
            assert_eq!(fr.samples[0], (i * FRAME) as f32);
            assert_eq!(fr.samples[FRAME * 2 - 1], -(((i + 1) * FRAME - 1) as f32));
        }
        let last = f.flush().expect("partial frame");
        let done = frames.len() * FRAME;
        assert_eq!(last.pts, 1_000 + ns(done as u64));
        assert_eq!(last.samples[0], done as f32);
        assert_eq!(last.samples[(sent - done) * 2], 0.0, "padded with silence");
        assert_eq!(last.samples.len(), FRAME * 2);
        assert_eq!(f.flush(), None);
    }

    #[test]
    fn framer_fills_gaps_with_silence() {
        let mut f = AudioFramer::new(RATE, 2, FRAME, 5_000_000);
        let mut out = f.push(0, &vec![1.0; 1000 * 2]);
        assert!(out.is_empty());
        // 100 ms later than expected (4800 frames of silence).
        out.extend(f.push(ns(1000 + 4800), &vec![1.0; 1000 * 2]));
        out.extend(f.flush());
        let all: Vec<f32> = out.iter().flat_map(|fr| fr.samples.iter().copied()).collect();
        assert!(all[..2000].iter().all(|&s| s == 1.0));
        assert!(all[2000..2000 + 9600].iter().all(|&s| s == 0.0));
        assert!(all[11_600..13_600].iter().all(|&s| s == 1.0));
        for (i, fr) in out.iter().enumerate() {
            assert_eq!(fr.pts, ns((i * FRAME) as u64));
        }
    }

    #[test]
    fn framer_drops_overlap() {
        let mut f = AudioFramer::new(RATE, 2, FRAME, 5_000_000);
        let mut out = f.push(0, &ramp(0, 2048));
        // The next chunk claims to start 480 frames (10 ms) too early: its first 480 are old.
        out.extend(f.push(ns(2048 - 480), &ramp(2048 - 480, 1024)));
        out.extend(f.push(ns(2048 - 480 + 1024), &ramp(2048 - 480 + 1024, 480)));
        assert_eq!(out.len(), 3);
        let all: Vec<f32> = out.iter().flat_map(|fr| fr.samples.iter().copied()).collect();
        assert_eq!(all, ramp(0, 3072));
        // Entirely behind: nothing is kept.
        assert!(f.push(0, &ramp(0, 100)).is_empty());
        assert_eq!(f.flush(), None);
    }

    #[test]
    fn framer_long_gap_starts_new_run() {
        let mut f = AudioFramer::new(RATE, 1, FRAME, 5_000_000);
        let first = f.push(0, &[0.5; 1500]);
        assert_eq!(first.len(), 1);
        assert_eq!(first[0].pts, 0);
        let late = 60_000_000_000;
        let out = f.push(late, &[0.25; 1024]);
        assert_eq!(out.len(), 2);
        assert_eq!(out[0].pts, ns(1024));
        assert!(out[0].samples[..476].iter().all(|&s| s == 0.5));
        assert!(out[0].samples[476..].iter().all(|&s| s == 0.0));
        assert_eq!(out[1].pts, late);
        assert!(out[1].samples.iter().all(|&s| s == 0.25));
    }

    #[test]
    fn framer_restarts_after_flush() {
        let mut f = AudioFramer::new(RATE, 1, 4, 0);
        assert!(f.push(100, &[1.0, 1.0]).is_empty());
        let fl = f.flush().unwrap();
        assert_eq!(fl, AudioFrame { pts: 100, samples: vec![1.0, 1.0, 0.0, 0.0] });
        let out = f.push(5_000, &[2.0; 4]);
        assert_eq!(out, vec![AudioFrame { pts: 5_000, samples: vec![2.0; 4] }]);
    }

    #[test]
    fn mix_convert_remix() {
        let mut d = vec![0.5, 0.5, 0.5];
        mix_into(&mut d, &[1.0, -1.0], 0.5);
        assert_eq!(d, vec![1.0, 0.0, 0.5]);
        let mut pcm = vec![7];
        to_i16(&[0.0, 1.0, -1.0, 2.0, -3.0, 0.5], &mut pcm);
        assert_eq!(pcm, vec![0, 32767, -32767, 32767, -32767, 16384]);
        assert_eq!(remix(&[0.1, 0.2], 1, 2), vec![0.1, 0.1, 0.2, 0.2]);
        assert_eq!(remix(&[0.2, 0.4, 1.0, 0.0], 2, 1), vec![0.3, 0.5]);
        assert_eq!(remix(&[1.0, 2.0, 3.0, 4.0, 5.0, 6.0], 3, 2), vec![1.0, 2.0, 4.0, 5.0]);
        assert_eq!(remix(&[1.0, 2.0], 2, 4), vec![1.0, 2.0, 0.0, 0.0]);
        assert_eq!(remix(&[1.0, 2.0], 2, 2), vec![1.0, 2.0]);
    }

    #[test]
    fn resampler_length_over_long_run() {
        let mut r = Resampler::new(44_100, 48_000, 2);
        let mut out = 0usize;
        let input = sine(44_100, 2, 440.0, 441);
        for _ in 0..1000 {
            // 10 s in odd-sized chunks.
            let produced = r.process(&input);
            assert_eq!(produced.len() % 2, 0);
            out += produced.len() / 2;
        }
        let ideal = 441_000u64 * 48_000 / 44_100;
        assert!(ideal as usize - out <= 2, "{out} vs {ideal}");
    }

    #[test]
    fn resampler_interpolates_across_chunks() {
        // 1 → 2× : every other output is a midpoint, including across the chunk boundary.
        let mut r = Resampler::new(24_000, 48_000, 1);
        let mut out = r.process(&[0.0, 1.0]);
        out.extend(r.process(&[2.0, 3.0]));
        assert_eq!(out, vec![0.0, 0.5, 1.0, 1.5, 2.0, 2.5]);
        // Downsampling keeps every other input.
        let mut d = Resampler::new(48_000, 24_000, 1);
        let mut o = d.process(&[0.0, 1.0, 2.0]);
        o.extend(d.process(&[3.0, 4.0, 5.0]));
        assert_eq!(o, vec![0.0, 2.0, 4.0]);
        // Same rate is a pass-through.
        let mut p = Resampler::new(48_000, 48_000, 2);
        assert_eq!(p.process(&[1.0, 2.0, 3.0, 4.0]), vec![1.0, 2.0, 3.0, 4.0]);
    }

    #[test]
    fn resampler_sine_stays_clean() {
        let mut r = Resampler::new(44_100, 48_000, 1);
        let out: Vec<f32> = sine(44_100, 1, 440.0, 44_100).chunks(512).flat_map(|c| r.process(c)).collect();
        let want = sine(48_000, 1, 440.0, out.len());
        let err = out.iter().zip(&want).map(|(a, b)| (a - b).abs()).fold(0.0, f32::max);
        assert!(err < 0.002, "max error {err}");
    }
}
