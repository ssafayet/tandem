//! MP4 writers fed with encoded samples.
//!
//! - [`SegmentWriter`]: one track as `init.mp4` + `seg-00000.m4s`, `seg-00001.m4s`, … (CMAF-style
//!   fragmented MP4). Concatenating init + segments in order gives a playable MP4; the core does
//!   that at finalize. Each file is written to `<name>.part`, fsynced, then renamed.
//! - [`Mp4Writer`]: a regular MP4 with `moov` before `mdat` (fast start), for exports.
//!
//! Times are nanoseconds on the session timeline (or the output timeline for exports).
//!
//! Each sample's duration is the distance to the next sample's pts, so the latest sample is held
//! back until the next one arrives (or `finish`). Timestamps are rounded to the track timescale
//! (90 kHz for video, the sample rate for audio) one by one and durations are their differences,
//! so rounding never accumulates. Decode time equals presentation time (no B-frames).

mod boxes;
mod codec;
#[cfg(test)]
mod tests;

use std::fs::{self, File};
use std::io::{self, BufWriter, Write};
use std::path::{Path, PathBuf};

use boxes::{Edit, FragSample};
use codec::{ticks, Format};

/// Codec of one track.
#[derive(Clone, Debug, PartialEq)]
pub enum Codec {
    /// H.264. Samples are Annex B access units (start codes). SPS/PPS are taken from the first
    /// keyframe, or from `sequence_header` (Annex B SPS + PPS) when the encoder reports them
    /// out of band.
    H264 { width: u32, height: u32, sequence_header: Option<Vec<u8>> },
    /// AAC-LC. Samples are raw AAC frames of 1024 samples; an ADTS header, if present, is stripped.
    Aac { sample_rate: u32, channels: u16 },
}

/// One encoded sample.
#[derive(Clone, Copy, Debug)]
pub struct Sample<'a> {
    pub data: &'a [u8],
    /// Presentation time, ns. Must increase strictly within a track (later duplicates are dropped).
    pub pts: i64,
    /// Duration, ns. Only used for a track's last sample: other durations come from the next pts.
    pub duration: i64,
    /// Sync sample. Always true for audio.
    pub keyframe: bool,
}

/// A file the [`SegmentWriter`] made durable.
#[derive(Clone, Debug, PartialEq)]
pub struct Committed {
    /// `None` for `init.mp4`, else the segment number.
    pub index: Option<u32>,
    /// File name inside the track directory, e.g. `seg-00003.m4s`.
    pub name: String,
    pub start_nanos: i64,
    pub duration_nanos: i64,
    pub bytes: u64,
}

/// Id of a [`SegmentWriter`]'s single track.
const TRACK_ID: u32 = 1;

/// Pts bookkeeping of one track.
struct Timing {
    timescale: u32,
    nominal: i64,
    first: Option<i64>,
    last: Option<i64>,
    /// Distance between the last two samples, the fallback for a last sample without duration.
    gap: Option<i64>,
    end: i64,
}

impl Timing {
    fn new(format: &Format) -> Self {
        Self {
            timescale: format.timescale(),
            nominal: format.nominal_duration(),
            first: None,
            last: None,
            gap: None,
            end: 0,
        }
    }

    /// Whether `pts` is non-negative and lands on a later tick than the last sample.
    fn accepts(&self, pts: i64) -> bool {
        match self.last {
            Some(last) => self.ticks(pts) > self.ticks(last),
            None => pts >= 0,
        }
    }

    /// Record an accepted sample; returns the duration (ns) it gets if it stays the last one.
    fn accept(&mut self, pts: i64, duration: i64) -> i64 {
        if let Some(last) = self.last {
            self.gap = Some(pts - last);
        }
        self.first.get_or_insert(pts);
        self.last = Some(pts);
        let duration = if duration > 0 { duration } else { self.gap.unwrap_or(self.nominal) };
        self.end = pts + duration;
        duration
    }

    fn ticks(&self, ns: i64) -> i64 {
        ticks(ns, self.timescale)
    }

    /// Duration in ticks of a sample at `pts` followed by one at `next` (at least 1).
    fn span(&self, pts: i64, next: i64) -> u32 {
        (self.ticks(next) - self.ticks(pts)).clamp(1, u32::MAX as i64) as u32
    }
}

/// A converted sample waiting for the next pts to fix its duration.
struct Held {
    data: Vec<u8>,
    pts: i64,
    /// Used when this stays the track's last sample.
    end: i64,
    sync: bool,
}

/// The segment being filled.
struct Fragment {
    first_pts: i64,
    nanos: i64,
    samples: Vec<FragSample>,
    data: Vec<u8>,
}

pub struct SegmentWriter {
    dir: PathBuf,
    format: Format,
    timing: Timing,
    segment_nanos: i64,
    init_written: bool,
    held: Option<Held>,
    fragment: Option<Fragment>,
    segments: u32,
    dropped: u32,
}

impl SegmentWriter {
    /// Create `dir` if needed. A new segment starts at the first keyframe at least
    /// `segment_nanos` after the current segment's start.
    pub fn new(dir: &Path, codec: Codec, segment_nanos: i64) -> io::Result<Self> {
        let format = Format::new(codec)?;
        fs::create_dir_all(dir)?;
        Ok(Self {
            dir: dir.to_path_buf(),
            timing: Timing::new(&format),
            format,
            segment_nanos,
            init_written: false,
            held: None,
            fragment: None,
            segments: 0,
            dropped: 0,
        })
    }

    /// Add a sample. Returns the files this call made durable (init and/or a segment).
    /// Video samples before the first keyframe, and samples whose pts does not increase, are
    /// dropped and counted.
    ///
    /// Also dropped and counted: negative pts, a pts that rounds onto the previous sample's tick,
    /// and samples left empty by conversion (no slice NAL units). `init.mp4` is written with the
    /// first kept sample; for H.264 that is a keyframe and an error is returned when no SPS/PPS
    /// is known by then.
    pub fn push(&mut self, sample: Sample) -> io::Result<Vec<Committed>> {
        let mut committed = Vec::new();
        let sync = sample.keyframe || !self.format.is_video();
        if !self.timing.accepts(sample.pts) || (!self.init_written && !sync) {
            self.dropped += 1;
            return Ok(committed);
        }
        let data = self.format.convert(sample.data);
        if data.is_empty() {
            self.dropped += 1;
            return Ok(committed);
        }
        if !self.init_written {
            committed.push(self.write_init()?);
        }
        let end = sample.pts + self.timing.accept(sample.pts, sample.duration);
        if let Some(prev) = self.held.take() {
            self.append(prev, sample.pts);
        }
        if let Some(f) = &self.fragment {
            if sync && sample.pts - f.first_pts >= self.segment_nanos {
                committed.push(self.write_segment()?);
            }
        }
        self.held = Some(Held { data, pts: sample.pts, end, sync });
        Ok(committed)
    }

    /// Write the last segment. Returns the files committed by this call.
    pub fn finish(&mut self) -> io::Result<Vec<Committed>> {
        if let Some(last) = self.held.take() {
            let end = last.end;
            self.append(last, end);
        }
        Ok(match self.fragment {
            Some(_) => vec![self.write_segment()?],
            None => Vec::new(),
        })
    }

    /// Pts of the first sample written, if any.
    pub fn first_pts(&self) -> Option<i64> {
        self.timing.first
    }

    /// End of the last sample written (pts + duration), or 0.
    pub fn end_nanos(&self) -> i64 {
        self.timing.end
    }

    /// Segments committed so far (not counting `init.mp4`).
    pub fn segments(&self) -> u32 {
        self.segments
    }

    /// Samples dropped (before the first keyframe, or out of order).
    pub fn dropped(&self) -> u32 {
        self.dropped
    }

    /// Add `sample`, which lasts until `next` (ns), to the current fragment.
    fn append(&mut self, sample: Held, next: i64) {
        let duration = self.timing.span(sample.pts, next);
        let f = self.fragment.get_or_insert_with(|| Fragment {
            first_pts: sample.pts,
            nanos: 0,
            samples: Vec::new(),
            data: Vec::new(),
        });
        f.nanos += next - sample.pts;
        f.samples.push(FragSample { duration, size: sample.data.len() as u32, sync: sample.sync });
        f.data.extend_from_slice(&sample.data);
    }

    /// `init.mp4`: `ftyp` + `moov` with an empty sample table and `mvex`.
    fn write_init(&mut self) -> io::Result<Committed> {
        if !self.format.ready() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "H.264 keyframe without SPS/PPS: pass them as Codec::H264::sequence_header",
            ));
        }
        let mut out = Vec::new();
        // The brands ffmpeg uses for HLS/DASH fMP4 (iso5: default-base-is-moof, iso6: tfdt v1).
        boxes::ftyp(&mut out, b"iso5", 512, &[b"iso5", b"iso6", b"mp41"]);
        boxes::boxed(&mut out, b"moov", |o| {
            boxes::mvhd(o, 1000, 0, TRACK_ID + 1);
            boxes::trak(o, TRACK_ID, &self.format, 0, 0, &[], boxes::empty_tables);
            boxes::mvex(o, TRACK_ID);
        });
        let bytes = write_durably(&self.dir, "init.mp4", &out)?;
        self.init_written = true;
        Ok(Committed { index: None, name: "init.mp4".into(), start_nanos: 0, duration_nanos: 0, bytes })
    }

    fn write_segment(&mut self) -> io::Result<Committed> {
        let f = self.fragment.take().expect("a fragment to write");
        let index = self.segments;
        let decode_time = self.timing.ticks(f.first_pts) as u64;
        let bytes = boxes::fragment(index + 1, TRACK_ID, decode_time, &f.samples, &f.data);
        let name = format!("seg-{index:05}.m4s");
        let bytes = write_durably(&self.dir, &name, &bytes)?;
        self.segments += 1;
        Ok(Committed { index: Some(index), name, start_nanos: f.first_pts, duration_nanos: f.nanos, bytes })
    }
}

/// Write `dir/<name>.part`, fsync it, rename it to `dir/<name>` and sync the directory where
/// the OS allows. Returns the file size.
fn write_durably(dir: &Path, name: &str, data: &[u8]) -> io::Result<u64> {
    let path = dir.join(name);
    let part = dir.join(format!("{name}.part"));
    let written = File::create(&part).and_then(|mut f| {
        f.write_all(data)?;
        f.sync_all()
    });
    if let Err(e) = written.and_then(|_| fs::rename(&part, &path)) {
        let _ = fs::remove_file(&part);
        return Err(e);
    }
    // Makes the rename itself durable on Unix; directories cannot be opened this way on Windows.
    if let Ok(d) = File::open(dir) {
        let _ = d.sync_all();
    }
    Ok(data.len() as u64)
}

/// Media of one interleaved chunk in [`Mp4Writer`].
const CHUNK_NANOS: i64 = 500_000_000;

/// The media temp file of an [`Mp4Writer`].
struct Media {
    file: BufWriter<File>,
    len: u64,
}

/// One track of an [`Mp4Writer`]: sample tables plus the chunk being gathered.
struct MuxTrack {
    format: Format,
    timing: Timing,
    /// Rounded pts of every sample, in the track timescale.
    pts: Vec<i64>,
    sizes: Vec<u32>,
    sync: Vec<bool>,
    /// (offset in the media file, sample count) per written chunk.
    chunks: Vec<(u64, u32)>,
    chunk: Vec<u8>,
    chunk_start: i64,
    chunk_samples: u32,
}

impl MuxTrack {
    fn new(codec: Codec, video: bool) -> io::Result<Self> {
        let format = Format::new(codec)?;
        if format.is_video() != video {
            let which = if video { "the video track needs H.264" } else { "the audio track needs AAC" };
            return Err(io::Error::new(io::ErrorKind::InvalidInput, which));
        }
        Ok(Self {
            timing: Timing::new(&format),
            format,
            pts: Vec::new(),
            sizes: Vec::new(),
            sync: Vec::new(),
            chunks: Vec::new(),
            chunk: Vec::new(),
            chunk_start: 0,
            chunk_samples: 0,
        })
    }

    fn push(&mut self, sample: Sample, media: &mut Media) -> io::Result<()> {
        let sync = sample.keyframe || !self.format.is_video();
        if !self.timing.accepts(sample.pts) {
            return Err(invalid_input("sample pts must be non-negative and increase"));
        }
        if self.sizes.is_empty() && !sync {
            return Err(invalid_input("the first video sample must be a keyframe"));
        }
        let data = self.format.convert(sample.data);
        if data.is_empty() {
            return Ok(());
        }
        self.timing.accept(sample.pts, sample.duration);
        if self.chunk_samples > 0 && sample.pts - self.chunk_start >= CHUNK_NANOS {
            self.flush(media)?;
        }
        if self.chunk_samples == 0 {
            self.chunk_start = sample.pts;
        }
        self.chunk.extend_from_slice(&data);
        self.chunk_samples += 1;
        self.pts.push(self.timing.ticks(sample.pts));
        self.sizes.push(data.len() as u32);
        self.sync.push(sync);
        Ok(())
    }

    /// Append the gathered chunk to the media file.
    fn flush(&mut self, media: &mut Media) -> io::Result<()> {
        if self.chunk_samples == 0 {
            return Ok(());
        }
        media.file.write_all(&self.chunk)?;
        self.chunks.push((media.len, self.chunk_samples));
        media.len += self.chunk.len() as u64;
        self.chunk.clear();
        self.chunk_samples = 0;
        Ok(())
    }

    /// Sample durations in ticks; the last one from the end of the last sample.
    fn durations(&self) -> Vec<u32> {
        let end = self.timing.ticks(self.timing.end);
        let next = self.pts.iter().skip(1).copied().chain([end]);
        self.pts.iter().zip(next).map(|(a, b)| (b - a).clamp(1, u32::MAX as i64) as u32).collect()
    }
}

/// A fast-start MP4 with at most one video and one audio track.
pub struct Mp4Writer {
    path: PathBuf,
    media_path: PathBuf,
    /// Final file being assembled, renamed onto `path` when complete.
    temp_path: PathBuf,
    /// `None` once closed.
    media: Option<Media>,
    video: Option<MuxTrack>,
    audio: Option<MuxTrack>,
}

impl Mp4Writer {
    /// Create `path` (replacing it). Media data goes to a temporary file next to it until
    /// [`Mp4Writer::finish`].
    pub fn create(path: &Path, video: Option<Codec>, audio: Option<Codec>) -> io::Result<Self> {
        let video = video.map(|c| MuxTrack::new(c, true)).transpose()?;
        let audio = audio.map(|c| MuxTrack::new(c, false)).transpose()?;
        let name = path.file_name().ok_or_else(|| invalid_input("output path has no file name"))?.to_string_lossy();
        let media_path = path.with_file_name(format!("{name}.mdat.tmp"));
        let temp_path = path.with_file_name(format!("{name}.tmp"));
        let file = BufWriter::with_capacity(1 << 20, File::create(&media_path)?);
        Ok(Self { path: path.to_path_buf(), media_path, temp_path, media: Some(Media { file, len: 0 }), video, audio })
    }

    /// Add an H.264 access unit. The first must be a keyframe; pts must be ≥ 0 and increase
    /// (`InvalidInput` otherwise, with nothing written).
    pub fn push_video(&mut self, sample: Sample) -> io::Result<()> {
        let (Some(track), Some(media)) = (self.video.as_mut(), self.media.as_mut()) else {
            return Err(invalid_input("no video track"));
        };
        track.push(sample, media)
    }

    /// Add an AAC frame; pts must be ≥ 0 and increase (`InvalidInput` otherwise).
    pub fn push_audio(&mut self, sample: Sample) -> io::Result<()> {
        let (Some(track), Some(media)) = (self.audio.as_mut(), self.media.as_mut()) else {
            return Err(invalid_input("no audio track"));
        };
        track.push(sample, media)
    }

    /// Write `ftyp`, `moov` and `mdat` to the final path and remove the temporary file.
    ///
    /// Every track given to [`Mp4Writer::create`] needs at least one sample. A track starting
    /// after 0 gets an empty edit, so its first sample plays at its pts.
    pub fn finish(mut self) -> io::Result<()> {
        // Whatever the outcome, dropping `self` then removes the temporary files.
        self.assemble()
    }

    /// Remove everything written so far.
    pub fn abort(self) {
        drop(self);
    }

    fn assemble(&mut self) -> io::Result<()> {
        let mut media = self.media.take().expect("media file open until finish");
        let tracks: Vec<&mut MuxTrack> = self.video.iter_mut().chain(self.audio.iter_mut()).collect();
        if tracks.is_empty() {
            return Err(invalid_input("no tracks"));
        }
        for t in tracks {
            if t.sizes.is_empty() {
                return Err(invalid_input("a track has no samples"));
            }
            t.flush(&mut media)?;
        }
        drop(media.file.into_inner().map_err(|e| e.into_error())?); // flushed and closed
        let payload = media.len;

        let mut head = Vec::new();
        boxes::ftyp(&mut head, b"isom", 512, &[b"isom", b"iso2", b"avc1", b"mp41"]);
        // Offsets depend on the size of `moov`, which depends on stco vs co64 but not on the
        // offset values: size it first, then build it for real.
        let max_chunk = self.tracks().flat_map(|t| t.chunks.last()).map(|c| c.0).max().unwrap_or(0);
        let header = head.len() as u64 + boxes::mdat_header_len(payload) as u64;
        let wide = header + self.moov(0, false).len() as u64 + max_chunk > u32::MAX as u64;
        let base = header + self.moov(0, wide).len() as u64;
        head.extend(self.moov(base, wide));
        boxes::mdat_header(&mut head, payload);

        let written = File::create(&self.temp_path).and_then(|out| {
            let mut out = BufWriter::with_capacity(1 << 20, out);
            out.write_all(&head)?;
            io::copy(&mut File::open(&self.media_path)?, &mut out)?;
            out.into_inner().map_err(|e| e.into_error())?.sync_all()
        });
        written.and_then(|_| fs::rename(&self.temp_path, &self.path))
    }

    fn tracks(&self) -> impl Iterator<Item = &MuxTrack> {
        self.video.iter().chain(self.audio.iter())
    }

    /// `moov` for media data starting at file offset `base`. Movie timescale: ms.
    fn moov(&self, base: u64, wide: bool) -> Vec<u8> {
        const MOVIE_TIMESCALE: u32 = 1000;
        let mut out = Vec::new();
        let tracks: Vec<&MuxTrack> = self.tracks().collect();
        boxes::boxed(&mut out, b"moov", |o| {
            let mut traks = Vec::new();
            let mut movie_duration = 0;
            for (id, t) in (1u32..).zip(&tracks) {
                let durations = t.durations();
                let media_duration: u64 = durations.iter().map(|d| *d as u64).sum();
                // Media ticks → ms, rounded to nearest.
                let ts = t.format.timescale() as u64;
                let media_ms = (media_duration * 2 * MOVIE_TIMESCALE as u64 + ts) / (2 * ts);
                let start = ticks(t.timing.first.unwrap_or(0), MOVIE_TIMESCALE) as u64;
                let mut edits = Vec::new();
                if start > 0 {
                    edits.push(Edit { duration: start, media_time: -1 });
                }
                edits.push(Edit { duration: media_ms, media_time: 0 });
                let track_duration = start + media_ms;
                movie_duration = movie_duration.max(track_duration);
                boxes::trak(&mut traks, id, &t.format, track_duration, media_duration, &edits, |o| {
                    boxes::stts(o, &durations);
                    if t.format.is_video() {
                        boxes::stss(o, &t.sync);
                    }
                    boxes::stsz(o, &t.sizes);
                    let counts: Vec<u32> = t.chunks.iter().map(|c| c.1).collect();
                    boxes::stsc(o, &counts);
                    let offsets: Vec<u64> = t.chunks.iter().map(|c| base + c.0).collect();
                    boxes::chunk_offsets(o, &offsets, wide);
                });
            }
            boxes::mvhd(o, MOVIE_TIMESCALE, movie_duration, tracks.len() as u32 + 1);
            o.extend(traks);
        });
        out
    }
}

impl Drop for Mp4Writer {
    fn drop(&mut self) {
        self.media = None; // close before removing (required on Windows)
        let _ = fs::remove_file(&self.media_path);
        let _ = fs::remove_file(&self.temp_path);
    }
}

fn invalid_input(msg: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, msg)
}

/// Session time (ns) of the first sample of a single-track fragmented MP4, as written by
/// [`SegmentWriter`] (init segment followed by its media segments): the first fragment's
/// `tfdt` over the track's timescale. `None` when the file is not fragmented.
///
/// Some players and decoders ignore `tfdt` and start the track at zero; comparing against
/// this tells a reader how far to shift.
pub fn first_decode_time(path: &Path) -> io::Result<Option<i64>> {
    use std::io::{Read, Seek, SeekFrom};
    let mut f = File::open(path)?;
    let len = f.metadata()?.len();
    let mut timescale: Option<u32> = None;
    let mut pos = 0u64;
    while pos + 8 <= len {
        f.seek(SeekFrom::Start(pos))?;
        let mut head = [0u8; 16];
        f.read_exact(&mut head[..8])?;
        let mut size = u32::from_be_bytes(head[..4].try_into().unwrap()) as u64;
        let kind: [u8; 4] = head[4..8].try_into().unwrap();
        let mut header = 8;
        if size == 1 {
            f.read_exact(&mut head[8..16])?;
            size = u64::from_be_bytes(head[8..16].try_into().unwrap());
            header = 16;
        } else if size == 0 {
            size = len - pos;
        }
        if size < header || pos + size > len {
            return Ok(None);
        }
        if &kind == b"moov" || &kind == b"moof" {
            let mut body = vec![0u8; (size - header) as usize];
            f.read_exact(&mut body)?;
            if &kind == b"moov" {
                // mdhd: version(1) flags(3), then times; timescale after them.
                timescale = child(&body, &[b"trak", b"mdia", b"mdhd"]).and_then(|m| {
                    let at = if *m.first()? == 1 { 20 } else { 12 };
                    Some(u32::from_be_bytes(m.get(at..at + 4)?.try_into().ok()?))
                });
            } else {
                let Some(ts) = timescale.filter(|t| *t > 0) else { return Ok(None) };
                let Some(tfdt) = child(&body, &[b"traf", b"tfdt"]) else { return Ok(None) };
                let time = match tfdt.first() {
                    Some(1) => tfdt.get(4..12).map(|b| u64::from_be_bytes(b.try_into().unwrap())),
                    Some(_) => tfdt.get(4..8).map(|b| u32::from_be_bytes(b.try_into().unwrap()) as u64),
                    None => None,
                };
                return Ok(time.map(|t| (t as i128 * 1_000_000_000 / ts as i128) as i64));
            }
        }
        pos += size;
    }
    Ok(None)
}

/// The body of the box at `path` inside `data` (a sequence of boxes).
fn child<'a>(mut data: &'a [u8], path: &[&[u8; 4]]) -> Option<&'a [u8]> {
    let (first, rest) = path.split_first()?;
    while data.len() >= 8 {
        let size = u32::from_be_bytes(data[..4].try_into().ok()?) as usize;
        let (header, size) = match size {
            1 => (16, u64::from_be_bytes(data.get(8..16)?.try_into().ok()?) as usize),
            0 => (8, data.len()),
            s => (8, s),
        };
        if size < header || size > data.len() {
            return None;
        }
        if &data[4..8] == *first {
            let body = &data[header..size];
            return if rest.is_empty() { Some(body) } else { child(body, rest) };
        }
        data = &data[size..];
    }
    None
}
