//! ISO BMFF box serialisation (ISO/IEC 14496-12). Every box is built in memory: `moov` and one
//! fragment are small, and media data of a progressive file is copied in after its header.

use super::codec::Format;

/// Big-endian writers for `Vec<u8>`.
pub(super) trait Put {
    fn u8(&mut self, v: u8);
    fn u16(&mut self, v: u16);
    fn u32(&mut self, v: u32);
    fn u64(&mut self, v: u64);
    fn bytes(&mut self, v: &[u8]);
}

impl Put for Vec<u8> {
    fn u8(&mut self, v: u8) {
        self.push(v);
    }
    fn u16(&mut self, v: u16) {
        self.extend_from_slice(&v.to_be_bytes());
    }
    fn u32(&mut self, v: u32) {
        self.extend_from_slice(&v.to_be_bytes());
    }
    fn u64(&mut self, v: u64) {
        self.extend_from_slice(&v.to_be_bytes());
    }
    fn bytes(&mut self, v: &[u8]) {
        self.extend_from_slice(v);
    }
}

/// Append a box: 32-bit size (patched once `body` has written), type, body.
pub(super) fn boxed(out: &mut Vec<u8>, kind: &[u8; 4], body: impl FnOnce(&mut Vec<u8>)) {
    let start = out.len();
    out.u32(0);
    out.bytes(kind);
    body(out);
    let size = u32::try_from(out.len() - start).expect("box over 4 GiB");
    out[start..start + 4].copy_from_slice(&size.to_be_bytes());
}

/// Append a full box: a box whose body starts with an 8-bit version and 24-bit flags.
pub(super) fn full(out: &mut Vec<u8>, kind: &[u8; 4], version: u8, flags: u32, body: impl FnOnce(&mut Vec<u8>)) {
    boxed(out, kind, |o| {
        o.u32((version as u32) << 24 | flags);
        body(o);
    })
}

/// `sample_depends_on = 2` (an I-frame or audio frame: depends on no other sample).
pub(super) const SYNC_SAMPLE: u32 = 0x0200_0000;
/// `sample_depends_on = 1` plus `sample_is_non_sync_sample`.
pub(super) const NON_SYNC_SAMPLE: u32 = 0x0101_0000;

/// Unity transform matrix (16.16 except the last column, 2.30).
const MATRIX: [u32; 9] = [0x0001_0000, 0, 0, 0, 0x0001_0000, 0, 0, 0, 0x4000_0000];

/// `mdhd`, `tkhd` and `mvhd` use version 1 (64-bit times) only when a duration needs it.
fn time_version(duration: u64) -> u8 {
    u8::from(duration > u32::MAX as u64)
}

/// Creation and modification time (left 0), then `timescale` / `track_id` and duration as
/// the version requires. `middle` is written between the two times and the duration.
fn times(o: &mut Vec<u8>, version: u8, middle: impl FnOnce(&mut Vec<u8>), duration: u64) {
    if version == 1 {
        o.u64(0);
        o.u64(0);
        middle(o);
        o.u64(duration);
    } else {
        o.u32(0);
        o.u32(0);
        middle(o);
        o.u32(duration as u32);
    }
}

pub(super) fn ftyp(out: &mut Vec<u8>, major: &[u8; 4], minor: u32, compatible: &[&[u8; 4]]) {
    boxed(out, b"ftyp", |o| {
        o.bytes(major);
        o.u32(minor);
        for brand in compatible {
            o.bytes(*brand);
        }
    });
}

pub(super) fn mvhd(out: &mut Vec<u8>, timescale: u32, duration: u64, next_track_id: u32) {
    let v = time_version(duration);
    full(out, b"mvhd", v, 0, |o| {
        times(o, v, |o| o.u32(timescale), duration);
        o.u32(0x0001_0000); // rate 1.0
        o.u16(0x0100); // volume 1.0
        o.bytes(&[0; 10]); // reserved
        MATRIX.iter().for_each(|m| o.u32(*m));
        o.bytes(&[0; 24]); // pre_defined
        o.u32(next_track_id);
    });
}

/// An edit list entry, in movie timescale (`duration`) and media timescale (`media_time`, -1
/// for an empty edit).
pub(super) struct Edit {
    pub duration: u64,
    pub media_time: i64,
}

/// One `trak`. `movie_duration` is in the movie timescale, `media_duration` in the track's.
/// `tables` writes the `stbl` boxes after `stsd`.
pub(super) fn trak(
    out: &mut Vec<u8>,
    track_id: u32,
    format: &Format,
    movie_duration: u64,
    media_duration: u64,
    edits: &[Edit],
    tables: impl FnOnce(&mut Vec<u8>),
) {
    boxed(out, b"trak", |o| {
        let v = time_version(movie_duration);
        // Flags: enabled | in movie | in preview.
        full(o, b"tkhd", v, 0x7, |o| {
            times(
                o,
                v,
                |o| {
                    o.u32(track_id);
                    o.u32(0); // reserved
                },
                movie_duration,
            );
            o.bytes(&[0; 8]); // reserved
            o.u16(0); // layer
            o.u16(0); // alternate_group
            o.u16(if format.is_video() { 0 } else { 0x0100 }); // volume
            o.u16(0); // reserved
            MATRIX.iter().for_each(|m| o.u32(*m));
            let (w, h) = format.dimensions();
            o.u32(w << 16); // 16.16
            o.u32(h << 16);
        });
        if !edits.is_empty() {
            boxed(o, b"edts", |o| {
                let v = u8::from(edits.iter().any(|e| e.duration > u32::MAX as u64));
                full(o, b"elst", v, 0, |o| {
                    o.u32(edits.len() as u32);
                    for e in edits {
                        if v == 1 {
                            o.u64(e.duration);
                            o.u64(e.media_time as u64);
                        } else {
                            o.u32(e.duration as u32);
                            o.u32(e.media_time as i32 as u32);
                        }
                        o.u32(0x0001_0000); // media_rate 1.0
                    }
                });
            });
        }
        boxed(o, b"mdia", |o| {
            let v = time_version(media_duration);
            full(o, b"mdhd", v, 0, |o| {
                times(o, v, |o| o.u32(format.timescale()), media_duration);
                o.u16(0x55C4); // language "und", packed ISO-639-2/T
                o.u16(0); // pre_defined
            });
            let (handler, name): (&[u8; 4], &[u8]) =
                if format.is_video() { (b"vide", b"VideoHandler\0") } else { (b"soun", b"SoundHandler\0") };
            full(o, b"hdlr", 0, 0, |o| {
                o.u32(0); // pre_defined
                o.bytes(handler);
                o.bytes(&[0; 12]); // reserved
                o.bytes(name);
            });
            boxed(o, b"minf", |o| {
                if format.is_video() {
                    full(o, b"vmhd", 0, 1, |o| o.bytes(&[0; 8])); // graphicsmode + opcolor
                } else {
                    full(o, b"smhd", 0, 0, |o| o.u32(0)); // balance + reserved
                }
                boxed(o, b"dinf", |o| {
                    full(o, b"dref", 0, 0, |o| {
                        o.u32(1);
                        full(o, b"url ", 0, 1, |_| {}); // flag 1: media in this file
                    });
                });
                boxed(o, b"stbl", |o| {
                    full(o, b"stsd", 0, 0, |o| {
                        o.u32(1);
                        format.sample_entry(o);
                    });
                    tables(o);
                });
            });
        });
    });
}

/// The empty sample tables of a fragmented track (samples live in `moof`s).
pub(super) fn empty_tables(o: &mut Vec<u8>) {
    full(o, b"stts", 0, 0, |o| o.u32(0));
    full(o, b"stsc", 0, 0, |o| o.u32(0));
    full(o, b"stsz", 0, 0, |o| {
        o.u32(0); // sample_size
        o.u32(0); // sample_count
    });
    full(o, b"stco", 0, 0, |o| o.u32(0));
}

/// `mvex` with one `trex`: every per-sample value is carried by `trun`, so the defaults are 0.
pub(super) fn mvex(out: &mut Vec<u8>, track_id: u32) {
    boxed(out, b"mvex", |o| {
        full(o, b"trex", 0, 0, |o| {
            o.u32(track_id);
            o.u32(1); // default_sample_description_index
            o.u32(0); // default_sample_duration
            o.u32(0); // default_sample_size
            o.u32(0); // default_sample_flags
        });
    });
}

/// One sample of a fragment, durations in the track timescale.
pub(super) struct FragSample {
    pub duration: u32,
    pub size: u32,
    pub sync: bool,
}

/// `moof` + `mdat` for one fragment of track `track_id`.
///
/// `moof` = `mfhd` (sequence number) + `traf` = `tfhd` (default-base-is-moof, so offsets are
/// relative to this `moof`) + `tfdt` v1 (decode time of the first sample) + `trun` (data offset
/// to the first byte inside `mdat`, then duration, size and flags per sample).
pub(super) fn fragment(sequence: u32, track_id: u32, decode_time: u64, samples: &[FragSample], data: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(data.len() + 128 + samples.len() * 12);
    let mut data_offset_at = 0;
    boxed(&mut out, b"moof", |o| {
        full(o, b"mfhd", 0, 0, |o| o.u32(sequence));
        boxed(o, b"traf", |o| {
            full(o, b"tfhd", 0, 0x02_0000, |o| o.u32(track_id));
            full(o, b"tfdt", 1, 0, |o| o.u64(decode_time));
            // Flags: data-offset | sample-duration | sample-size | sample-flags present.
            full(o, b"trun", 0, 0x0701, |o| {
                o.u32(samples.len() as u32);
                data_offset_at = o.len();
                o.u32(0); // patched below
                for s in samples {
                    o.u32(s.duration);
                    o.u32(s.size);
                    o.u32(if s.sync { SYNC_SAMPLE } else { NON_SYNC_SAMPLE });
                }
            });
        });
    });
    let data_offset = (out.len() + mdat_header_len(data.len() as u64)) as u32;
    out[data_offset_at..data_offset_at + 4].copy_from_slice(&data_offset.to_be_bytes());
    mdat_header(&mut out, data.len() as u64);
    out.extend_from_slice(data);
    out
}

pub(super) fn mdat_header_len(payload: u64) -> usize {
    if payload + 8 > u32::MAX as u64 {
        16
    } else {
        8
    }
}

/// `mdat` header for `payload` bytes, with a 64-bit `largesize` when 32 bits do not suffice.
pub(super) fn mdat_header(out: &mut Vec<u8>, payload: u64) {
    if mdat_header_len(payload) == 16 {
        out.u32(1);
        out.bytes(b"mdat");
        out.u64(payload + 16);
    } else {
        out.u32(payload as u32 + 8);
        out.bytes(b"mdat");
    }
}

/// `stts`: run-length coded sample durations.
pub(super) fn stts(o: &mut Vec<u8>, durations: &[u32]) {
    let runs = runs(durations);
    full(o, b"stts", 0, 0, |o| {
        o.u32(runs.len() as u32);
        for (count, duration) in runs {
            o.u32(count);
            o.u32(duration);
        }
    });
}

/// `stss`: 1-based numbers of the sync samples.
pub(super) fn stss(o: &mut Vec<u8>, sync: &[bool]) {
    let numbers: Vec<u32> = (1..).zip(sync).filter(|(_, s)| **s).map(|(n, _)| n).collect();
    full(o, b"stss", 0, 0, |o| {
        o.u32(numbers.len() as u32);
        numbers.iter().for_each(|n| o.u32(*n));
    });
}

/// `stsz`: one size for all samples when they are equal, else a table.
pub(super) fn stsz(o: &mut Vec<u8>, sizes: &[u32]) {
    full(o, b"stsz", 0, 0, |o| match sizes.first() {
        Some(first) if sizes.iter().all(|s| s == first) => {
            o.u32(*first);
            o.u32(sizes.len() as u32);
        }
        _ => {
            o.u32(0);
            o.u32(sizes.len() as u32);
            sizes.iter().for_each(|s| o.u32(*s));
        }
    });
}

/// `stsc`: an entry (first chunk, samples per chunk, description 1) wherever the count changes.
pub(super) fn stsc(o: &mut Vec<u8>, samples_per_chunk: &[u32]) {
    let mut entries = Vec::new();
    for (chunk, count) in (1u32..).zip(samples_per_chunk) {
        if !matches!(entries.last(), Some((_, c)) if c == count) {
            entries.push((chunk, *count));
        }
    }
    full(o, b"stsc", 0, 0, |o| {
        o.u32(entries.len() as u32);
        for (first, count) in entries {
            o.u32(first);
            o.u32(count);
            o.u32(1);
        }
    });
}

/// `stco`, or `co64` when `wide`: absolute file offsets of the chunks.
pub(super) fn chunk_offsets(o: &mut Vec<u8>, offsets: &[u64], wide: bool) {
    let kind = if wide { b"co64" } else { b"stco" };
    full(o, kind, 0, 0, |o| {
        o.u32(offsets.len() as u32);
        for off in offsets {
            if wide {
                o.u64(*off);
            } else {
                o.u32(*off as u32);
            }
        }
    });
}

/// `(count, value)` runs of equal consecutive values.
fn runs(values: &[u32]) -> Vec<(u32, u32)> {
    let mut out: Vec<(u32, u32)> = Vec::new();
    for v in values {
        match out.last_mut() {
            Some((count, last)) if last == v => *count += 1,
            _ => out.push((1, *v)),
        }
    }
    out
}
