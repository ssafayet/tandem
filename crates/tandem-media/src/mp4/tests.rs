//! Writer tests: box structure and segment rules on synthetic samples, then real H.264 / AAC
//! streams made by ffmpeg, checked with ffprobe (skipped when ffmpeg is not on PATH).

use std::fs;
use std::path::Path;
use std::process::Command;

use super::*;

const MS: i64 = 1_000_000;
const SEC: i64 = 1_000_000_000;

const SPS: [u8; 8] = [0x67, 0x64, 0x00, 0x1F, 0xAC, 0xD9, 0x40, 0x50];
const PPS: [u8; 4] = [0x68, 0xEB, 0xE3, 0xCB];

/// Synthetic Annex B access unit: AUD, SPS + PPS + IDR slice for a keyframe, else a P slice.
fn access_unit(key: bool, n: u8) -> Vec<u8> {
    let mut au = vec![0, 0, 0, 1, 0x09, 0xF0];
    if key {
        for ps in [&SPS[..], &PPS] {
            au.extend([0, 0, 0, 1]);
            au.extend(ps);
        }
    }
    au.extend([0, 0, 0, 1, if key { 0x65 } else { 0x41 }, 0x88, n, 0x80]);
    au
}

fn h264(sequence_header: Option<Vec<u8>>) -> Codec {
    Codec::H264 { width: 320, height: 240, sequence_header }
}

/// Top-level boxes: (type, offset, size).
fn top_boxes(data: &[u8]) -> Vec<([u8; 4], usize, usize)> {
    let mut out = Vec::new();
    let mut at = 0;
    while at + 8 <= data.len() {
        let mut size = u32::from_be_bytes(data[at..at + 4].try_into().unwrap()) as usize;
        if size == 1 {
            size = u64::from_be_bytes(data[at + 8..at + 16].try_into().unwrap()) as usize;
        }
        out.push((data[at + 4..at + 8].try_into().unwrap(), at, size));
        at += size.max(8);
    }
    out
}

/// Body (after the 8-byte header) of the first box at `path`, descending through containers.
fn find<'a>(data: &'a [u8], path: &[&[u8; 4]]) -> Option<&'a [u8]> {
    let (_, at, size) = top_boxes(data).into_iter().find(|b| &b.0 == path[0])?;
    let body = &data[at + 8..at + size];
    if path.len() == 1 {
        Some(body)
    } else {
        find(body, &path[1..])
    }
}

fn u32_at(data: &[u8], at: usize) -> u32 {
    u32::from_be_bytes(data[at..at + 4].try_into().unwrap())
}

fn u64_at(data: &[u8], at: usize) -> u64 {
    u64::from_be_bytes(data[at..at + 8].try_into().unwrap())
}

fn file_names(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> =
        fs::read_dir(dir).unwrap().map(|e| e.unwrap().file_name().into_string().unwrap()).collect();
    names.sort();
    names
}

#[test]
fn video_segments_cut_at_keyframes_and_are_durable() {
    let dir = tempfile::tempdir().unwrap();
    let mut w = SegmentWriter::new(dir.path(), h264(None), 5 * SEC).unwrap();
    let pts = |k: i64| 50 * MS + k * SEC / 30;
    // A P-frame before the first keyframe is dropped and nothing is written.
    assert!(w.push(Sample { data: &access_unit(false, 0), pts: 0, duration: 0, keyframe: false }).unwrap().is_empty());
    assert!(file_names(dir.path()).is_empty());
    let mut committed = Vec::new();
    for k in 0..300 {
        let key = k % 60 == 0; // every 2 s
        let au = access_unit(key, k as u8);
        committed.extend(w.push(Sample { data: &au, pts: pts(k), duration: SEC / 30, keyframe: key }).unwrap());
        if k == 0 {
            assert_eq!(committed.len(), 1, "init is written with the first keyframe");
        }
        if k == 10 {
            // Same pts again: dropped.
            assert!(w.push(Sample { data: &au, pts: pts(k), duration: 0, keyframe: false }).unwrap().is_empty());
        }
    }
    assert_eq!(w.segments(), 1);
    committed.extend(w.finish().unwrap());
    assert!(w.finish().unwrap().is_empty());

    // Keyframes at 0, 2, 4, 6, 8 s: the first one ≥ 5 s after 0 starts segment 1.
    let end = pts(299) + SEC / 30;
    let summary: Vec<_> =
        committed.iter().map(|c| (c.index, c.name.as_str(), c.start_nanos, c.duration_nanos)).collect();
    assert_eq!(
        summary,
        [
            (None, "init.mp4", 0, 0),
            (Some(0), "seg-00000.m4s", pts(0), pts(180) - pts(0)),
            (Some(1), "seg-00001.m4s", pts(180), end - pts(180)),
        ]
    );
    assert_eq!(file_names(dir.path()), ["init.mp4", "seg-00000.m4s", "seg-00001.m4s"]);
    for c in &committed {
        assert_eq!(c.bytes, fs::metadata(dir.path().join(&c.name)).unwrap().len());
    }
    assert_eq!((w.first_pts(), w.end_nanos(), w.segments(), w.dropped()), (Some(pts(0)), end, 2, 2));

    let init = fs::read(dir.path().join("init.mp4")).unwrap();
    assert_eq!(top_boxes(&init).iter().map(|b| b.0).collect::<Vec<_>>(), [*b"ftyp", *b"moov"]);
    let stsd = find(&init, &[b"moov", b"trak", b"mdia", b"minf", b"stbl", b"stsd"]).unwrap();
    assert_eq!(&stsd[12..16], b"avc1");
    assert!(find(&init, &[b"moov", b"mvex", b"trex"]).is_some());
    let avcc_at = stsd.windows(4).position(|w| w == b"avcC").unwrap() + 4;
    assert_eq!(&stsd[avcc_at..avcc_at + 5], &[1, 0x64, 0x00, 0x1F, 0xFF]);

    for (i, c) in committed[1..].iter().enumerate() {
        let seg = fs::read(dir.path().join(&c.name)).unwrap();
        assert_eq!(top_boxes(&seg).iter().map(|b| b.0).collect::<Vec<_>>(), [*b"moof", *b"mdat"]);
        let mfhd = find(&seg, &[b"moof", b"mfhd"]).unwrap();
        assert_eq!(u32_at(mfhd, 4), i as u32 + 1);
        let tfdt = find(&seg, &[b"moof", b"traf", b"tfdt"]).unwrap();
        assert_eq!(tfdt[0], 1);
        assert_eq!(u64_at(tfdt, 4) as i64, ticks(c.start_nanos, 90_000));
        let trun = find(&seg, &[b"moof", b"traf", b"trun"]).unwrap();
        let count = u32_at(trun, 4) as usize;
        let durations: i64 = (0..count).map(|s| u32_at(trun, 12 + s * 12) as i64).sum();
        assert_eq!(durations, ticks(c.start_nanos + c.duration_nanos, 90_000) - ticks(c.start_nanos, 90_000));
        assert_eq!(u32_at(trun, 12 + 8), boxes::SYNC_SAMPLE);
        assert_eq!(u32_at(trun, 12 + 12 + 8), boxes::NON_SYNC_SAMPLE);
        // The data offset points at the first sample: an IDR slice as AVCC.
        let first = &seg[u32_at(trun, 8) as usize..];
        assert_eq!(&first[..5], &[0, 0, 0, 4, 0x65]);
    }
}

#[test]
fn keyframe_without_parameter_sets_needs_a_sequence_header() {
    let dir = tempfile::tempdir().unwrap();
    let idr = [0, 0, 0, 1, 0x65, 0x88, 0x01];
    let mut w = SegmentWriter::new(dir.path(), h264(None), 5 * SEC).unwrap();
    assert_eq!(
        w.push(Sample { data: &idr, pts: 0, duration: 0, keyframe: true }).unwrap_err().kind(),
        io::ErrorKind::InvalidData
    );
    assert!(!dir.path().join("init.mp4").exists());

    let header = [&[0, 0, 0, 1][..], &SPS, &[0, 0, 0, 1], &PPS].concat();
    let mut w = SegmentWriter::new(dir.path(), h264(Some(header)), 5 * SEC).unwrap();
    let c = w.push(Sample { data: &idr, pts: 0, duration: 0, keyframe: true }).unwrap();
    assert_eq!(c[0].name, "init.mp4");
    let c = w.finish().unwrap();
    // No duration and no predecessor: one 30 fps frame.
    assert_eq!((c[0].duration_nanos, w.end_nanos()), (SEC / 30, SEC / 30));
}

#[test]
fn audio_segments_cut_at_any_sample() {
    let dir = tempfile::tempdir().unwrap();
    let mut w = SegmentWriter::new(dir.path(), Codec::Aac { sample_rate: 48_000, channels: 2 }, SEC).unwrap();
    let frame = 1024 * SEC / 48_000;
    let mut committed = Vec::new();
    for k in 0..200 {
        committed.extend(
            w.push(Sample { data: &[0x21, 0x10, k as u8], pts: k * frame, duration: frame, keyframe: false }).unwrap(),
        );
    }
    committed.extend(w.finish().unwrap());
    let segs = &committed[1..];
    assert_eq!(segs.len(), 5); // 200 frames = 4.27 s
    for s in &segs[..4] {
        assert!(s.duration_nanos >= SEC && s.duration_nanos < SEC + frame, "{s:?}");
    }
    assert_eq!(segs.iter().map(|s| s.duration_nanos).sum::<i64>(), 200 * frame);
    let init = fs::read(dir.path().join("init.mp4")).unwrap();
    let stsd = find(&init, &[b"moov", b"trak", b"mdia", b"minf", b"stbl", b"stsd"]).unwrap();
    assert_eq!(&stsd[12..16], b"mp4a");
    let mdhd = find(&init, &[b"moov", b"trak", b"mdia", b"mdhd"]).unwrap();
    assert_eq!(u32_at(mdhd, 12), 48_000);
    // Each AAC frame lasts exactly 1024 ticks; all samples are sync.
    let seg = fs::read(dir.path().join(&segs[1].name)).unwrap();
    let trun = find(&seg, &[b"moof", b"traf", b"trun"]).unwrap();
    assert!((0..u32_at(trun, 4) as usize)
        .all(|s| u32_at(trun, 12 + s * 12) == 1024 && u32_at(trun, 20 + s * 12) == boxes::SYNC_SAMPLE));
}

#[test]
fn mp4_writer_puts_moov_first_with_correct_offsets() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("out.mp4");
    let aac = Codec::Aac { sample_rate: 48_000, channels: 1 };
    let mut w = Mp4Writer::create(&path, Some(h264(None)), Some(aac)).unwrap();
    assert!(w.push_video(Sample { data: &access_unit(false, 0), pts: 0, duration: 0, keyframe: false }).is_err());
    let frame = 1024 * SEC / 48_000;
    for k in 0..90i64 {
        w.push_video(Sample {
            data: &access_unit(k % 30 == 0, k as u8),
            pts: 100 * MS + k * SEC / 30,
            duration: SEC / 30,
            keyframe: k % 30 == 0,
        })
        .unwrap();
        w.push_audio(Sample { data: &[0x21, k as u8], pts: k * frame, duration: frame, keyframe: true }).unwrap();
    }
    assert!(w.push_audio(Sample { data: &[0x21], pts: 0, duration: 0, keyframe: true }).is_err());
    w.finish().unwrap();
    assert_eq!(file_names(dir.path()), ["out.mp4"]);

    let file = fs::read(&path).unwrap();
    assert_eq!(top_boxes(&file).iter().map(|b| b.0).collect::<Vec<_>>(), [*b"ftyp", *b"moov", *b"mdat"]);
    let moov = find(&file, &[b"moov"]).unwrap();
    let mvhd = find(moov, &[b"mvhd"]).unwrap();
    // Video ends last: 100 ms + 90 frames.
    assert_eq!(u32_at(mvhd, 16), 3100);
    let traks: Vec<_> =
        top_boxes(moov).into_iter().filter(|b| &b.0 == b"trak").map(|(_, at, size)| &moov[at + 8..at + size]).collect();
    assert_eq!(traks.len(), 2);
    let stbl = |trak: &[u8]| find(trak, &[b"mdia", b"minf", b"stbl"]).unwrap().to_vec();
    let video = stbl(traks[0]);
    let stco = find(&video, &[b"stco"]).unwrap();
    assert_eq!(&file[u32_at(stco, 8) as usize..][..5], &[0, 0, 0, 4, 0x65]);
    let stss = find(&video, &[b"stss"]).unwrap();
    assert_eq!((u32_at(stss, 4), u32_at(stss, 8), u32_at(stss, 12), u32_at(stss, 16)), (3, 1, 31, 61));
    let stts = find(&video, &[b"stts"]).unwrap();
    assert_eq!((u32_at(stts, 4), u32_at(stts, 8), u32_at(stts, 12)), (1, 90, 3000));
    // The video track starts with a 100 ms empty edit.
    let elst = find(traks[0], &[b"edts", b"elst"]).unwrap();
    assert_eq!((u32_at(elst, 4), u32_at(elst, 8), u32_at(elst, 12) as i32, u32_at(elst, 20)), (2, 100, -1, 3000));
    let audio = stbl(traks[1]);
    let stco = find(&audio, &[b"stco"]).unwrap();
    assert_eq!(&file[u32_at(stco, 8) as usize..][..2], &[0x21, 0]);
    let stsz = find(&audio, &[b"stsz"]).unwrap();
    assert_eq!((u32_at(stsz, 4), u32_at(stsz, 8)), (2, 90));
    assert!(find(traks[1], &[b"edts", b"elst"]).is_some());
}

#[test]
fn mp4_writer_abort_and_errors_leave_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("out.mp4");
    let mut w = Mp4Writer::create(&path, Some(h264(None)), None).unwrap();
    w.push_video(Sample { data: &access_unit(true, 0), pts: 0, duration: 0, keyframe: true }).unwrap();
    assert!(w.push_audio(Sample { data: &[1], pts: 0, duration: 0, keyframe: true }).is_err());
    w.abort();
    assert!(file_names(dir.path()).is_empty());
    let w = Mp4Writer::create(&path, None, Some(Codec::Aac { sample_rate: 44_100, channels: 2 })).unwrap();
    assert!(w.finish().is_err()); // no samples
    assert!(file_names(dir.path()).is_empty());
    assert!(Mp4Writer::create(&path, Some(Codec::Aac { sample_rate: 44_100, channels: 2 }), None).is_err());
}

#[test]
fn wide_offsets_and_large_mdat() {
    let mut o = Vec::new();
    boxes::chunk_offsets(&mut o, &[8, 5 << 32], true);
    assert_eq!(&o[4..8], b"co64");
    assert_eq!((u32_at(&o, 12), u64_at(&o, 16), u64_at(&o, 24)), (2, 8, 5 << 32));
    let mut o = Vec::new();
    boxes::mdat_header(&mut o, u32::MAX as u64);
    assert_eq!(o, [&[0, 0, 0, 1][..], b"mdat", &(u32::MAX as u64 + 16).to_be_bytes()].concat());
    let mut o = Vec::new();
    boxes::mdat_header(&mut o, 100);
    assert_eq!(o, [&[0, 0, 0, 108][..], b"mdat"].concat());
}

// ffmpeg / ffprobe checks.

fn have_ffmpeg() -> bool {
    let ok = ["ffmpeg", "ffprobe"]
        .iter()
        .all(|t| Command::new(t).arg("-version").output().is_ok_and(|o| o.status.success()));
    if !ok {
        eprintln!("note: ffmpeg/ffprobe not on PATH; skipping the playback checks");
    }
    ok
}

fn run(cmd: &mut Command) -> String {
    let out = cmd.output().unwrap();
    assert!(out.status.success(), "{cmd:?}: {}", String::from_utf8_lossy(&out.stderr));
    String::from_utf8(out.stdout).unwrap()
}

/// 12 s of 320x240 30 fps H.264 (keyframe every 60 frames, AUDs) split into access units.
fn h264_access_units(dir: &Path) -> Vec<(Vec<u8>, bool)> {
    let path = dir.join("in.h264");
    run(Command::new("ffmpeg")
        .args(["-v", "error", "-y", "-f", "lavfi", "-i", "testsrc=size=320x240:rate=30", "-t", "12"])
        .args([
            "-pix_fmt",
            "yuv420p",
            "-c:v",
            "libx264",
            "-x264-params",
            "aud=1:keyint=60:scenecut=0:bframes=0",
            "-bsf:v",
            "h264_mp4toannexb",
            "-f",
            "h264",
        ])
        .arg(&path));
    let data = fs::read(path).unwrap();
    // Each access unit starts at its AUD (NAL type 9), including a 4-byte start code's zero.
    let starts: Vec<usize> = (0..data.len() - 3)
        .filter(|&i| data[i..i + 3] == [0, 0, 1] && data[i + 3] & 0x1F == 9)
        .map(|i| if i > 0 && data[i - 1] == 0 { i - 1 } else { i })
        .collect();
    let ends = starts.iter().skip(1).copied().chain([data.len()]);
    starts
        .iter()
        .zip(ends)
        .map(|(&a, b)| {
            let au = data[a..b].to_vec();
            let key = codec::annex_b_nals(&au).iter().any(|n| n[0] & 0x1F == 5);
            (au, key)
        })
        .collect()
}

/// 12 s of 48 kHz stereo AAC as ADTS frames.
fn adts_frames(dir: &Path) -> Vec<Vec<u8>> {
    let path = dir.join("in.aac");
    run(Command::new("ffmpeg")
        .args(["-v", "error", "-y", "-f", "lavfi", "-i", "sine=frequency=440:sample_rate=48000", "-t", "12"])
        .args(["-ac", "2", "-c:a", "aac", "-f", "adts"])
        .arg(&path));
    let data = fs::read(path).unwrap();
    let mut frames = Vec::new();
    let mut at = 0;
    while at + 7 <= data.len() {
        let len = (data[at + 3] as usize & 3) << 11 | (data[at + 4] as usize) << 3 | (data[at + 5] as usize) >> 5;
        frames.push(data[at..at + len].to_vec());
        at += len;
    }
    frames
}

/// `key=value` lines of `ffprobe -show_entries stream=…` for one stream.
fn probe_stream(file: &Path, stream: &str, entries: &str) -> Vec<(String, String)> {
    let out = run(Command::new("ffprobe")
        .args(["-v", "error", "-count_frames", "-select_streams", stream, "-show_entries"])
        .arg(format!("stream={entries}"))
        .args(["-of", "default=nw=1"])
        .arg(file));
    out.lines().filter_map(|l| l.split_once('=')).map(|(k, v)| (k.to_string(), v.to_string())).collect()
}

/// (pts seconds, duration seconds, keyframe) of every packet of one stream.
fn probe_packets(file: &Path, stream: &str) -> Vec<(f64, f64, bool)> {
    let out = run(Command::new("ffprobe")
        .args([
            "-v",
            "error",
            "-select_streams",
            stream,
            "-show_entries",
            "packet=pts_time,duration_time,flags",
            "-of",
            "csv=p=0",
        ])
        .arg(file));
    out.lines()
        .map(|l| {
            let f: Vec<&str> = l.split(',').collect();
            (f[0].parse().unwrap(), f[1].parse().unwrap(), f[2].starts_with('K'))
        })
        .collect()
}

fn assert_decodes_cleanly(file: &Path) {
    let out = Command::new("ffmpeg").args(["-v", "error", "-i"]).arg(file).args(["-f", "null", "-"]).output().unwrap();
    assert!(
        out.status.success() && out.stderr.is_empty(),
        "{}: {}",
        file.display(),
        String::from_utf8_lossy(&out.stderr)
    );
}

/// Join init + segments in index order, as the core's `finalize_track` does.
fn concat(dir: &Path, committed: &[Committed], out: &Path) {
    let mut segs: Vec<&Committed> = committed.iter().filter(|c| c.index.is_some()).collect();
    segs.sort_by_key(|c| c.index);
    let mut data = fs::read(dir.join("init.mp4")).unwrap();
    for s in segs {
        data.extend(fs::read(dir.join(&s.name)).unwrap());
    }
    fs::write(out, data).unwrap();
}

fn close(a: f64, b: f64, tolerance: f64) -> bool {
    (a - b).abs() <= tolerance
}

/// Session timestamps with a 50 ms start and a 700 ms pause-like jump at 5 s.
fn session_pts(media_ns: i64) -> i64 {
    50 * MS + media_ns + if media_ns >= 5 * SEC { 700 * MS } else { 0 }
}

#[test]
fn segment_writer_output_plays_in_ffmpeg() {
    if !have_ffmpeg() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let segment = 4 * SEC;

    // Video.
    let aus = h264_access_units(tmp.path());
    assert_eq!(aus.len(), 360);
    let video_dir = tmp.path().join("tracks/screen");
    let mut w = SegmentWriter::new(&video_dir, h264(None), segment).unwrap();
    let mut committed = w.push(Sample { data: &aus[1].0, pts: 0, duration: 0, keyframe: false }).unwrap();
    let pts: Vec<i64> = (0..aus.len() as i64).map(|k| session_pts(k * SEC / 30)).collect();
    for (k, (au, key)) in aus.iter().enumerate() {
        committed.extend(w.push(Sample { data: au, pts: pts[k], duration: SEC / 30, keyframe: *key }).unwrap());
        if k == 100 {
            committed.extend(w.push(Sample { data: au, pts: pts[k] - MS, duration: 0, keyframe: false }).unwrap());
        }
    }
    committed.extend(w.finish().unwrap());
    assert_eq!(w.dropped(), 2);
    let end = pts[359] + SEC / 30;
    assert_eq!((w.first_pts(), w.end_nanos()), (Some(50 * MS), end));

    let file = tmp.path().join("screen.mp4");
    concat(&video_dir, &committed, &file);
    let stream = probe_stream(&file, "v:0", "codec_name,width,height,nb_read_frames");
    let get = |k: &str| stream.iter().find(|e| e.0 == k).map(|e| e.1.as_str());
    assert_eq!(
        (get("codec_name"), get("width"), get("height"), get("nb_read_frames")),
        (Some("h264"), Some("320"), Some("240"), Some("360"))
    );
    let packets = probe_packets(&file, "v:0");
    assert_eq!(packets.len(), 360);
    assert!(close(packets[0].0, 0.05, 1e-6));
    let last = packets[359];
    assert!(close(last.0, pts[359] as f64 / 1e9, 1e-4) && close(last.0 + last.1, end as f64 / 1e9, 1e-4), "{last:?}");
    assert!(packets.iter().enumerate().all(|(k, p)| p.2 == (k % 60 == 0)));
    assert_decodes_cleanly(&file);

    let segs: Vec<&Committed> = committed.iter().filter(|c| c.index.is_some()).collect();
    let starts: Vec<i64> = segs.iter().map(|c| c.start_nanos).collect();
    eprintln!(
        "video segments (start ms, duration ms, bytes): {:?}",
        segs.iter().map(|c| (c.start_nanos / MS, c.duration_nanos / MS, c.bytes)).collect::<Vec<_>>()
    );
    // Keyframes every 2 s of media; the 700 ms jump falls inside the second segment.
    assert_eq!(starts, [pts[0], pts[120], pts[240]]);
    check_segments_alone(&video_dir, &segs, segment, 2 * SEC + 700 * MS, "v:0");

    // Audio.
    let frames = adts_frames(tmp.path());
    let audio_dir = tmp.path().join("tracks/microphone");
    let mut w = SegmentWriter::new(&audio_dir, Codec::Aac { sample_rate: 48_000, channels: 2 }, segment).unwrap();
    let frame = 1024 * SEC / 48_000;
    let pts: Vec<i64> = (0..frames.len() as i64).map(|k| session_pts(k * 1024 * SEC / 48_000)).collect();
    let mut committed = Vec::new();
    for (k, f) in frames.iter().enumerate() {
        committed.extend(w.push(Sample { data: f, pts: pts[k], duration: frame, keyframe: true }).unwrap());
    }
    committed.extend(w.finish().unwrap());
    assert_eq!(w.dropped(), 0);
    let file = tmp.path().join("microphone.mp4");
    concat(&audio_dir, &committed, &file);
    let stream = probe_stream(&file, "a:0", "codec_name,sample_rate,channels,nb_read_frames");
    let get = |k: &str| stream.iter().find(|e| e.0 == k).map(|e| e.1.clone());
    let n = frames.len().to_string();
    assert_eq!(
        (get("codec_name"), get("sample_rate"), get("channels"), get("nb_read_frames")),
        (Some("aac".into()), Some("48000".into()), Some("2".into()), Some(n))
    );
    let packets = probe_packets(&file, "a:0");
    assert_eq!(packets.len(), frames.len());
    assert!(close(packets[0].0, 0.05, 1e-6));
    let last = *packets.last().unwrap();
    let end = pts[frames.len() - 1] + frame;
    assert!(
        close(last.0, pts[frames.len() - 1] as f64 / 1e9, 1e-4) && close(last.0 + last.1, end as f64 / 1e9, 1e-4),
        "{last:?}"
    );
    assert_decodes_cleanly(&file);
    let segs: Vec<&Committed> = committed.iter().filter(|c| c.index.is_some()).collect();
    eprintln!(
        "audio segments (start ms, duration ms, bytes): {:?}",
        segs.iter().map(|c| (c.start_nanos / MS, c.duration_nanos / MS, c.bytes)).collect::<Vec<_>>()
    );
    check_segments_alone(&audio_dir, &segs, segment, frame + 700 * MS, "a:0");
}

/// Every segment, joined to `init.mp4` on its own, starts with a keyframe at its start time;
/// all but the last last at least `segment` and less than `segment + slack`.
fn check_segments_alone(dir: &Path, segs: &[&Committed], segment: i64, slack: i64, stream: &str) {
    for (i, s) in segs.iter().enumerate() {
        let file = dir.join("alone.mp4");
        concat(dir, &[(*s).clone()], &file);
        let packets = probe_packets(&file, stream);
        assert!(packets[0].2, "segment {i} starts with a keyframe");
        assert!(close(packets[0].0, s.start_nanos as f64 / 1e9, 1e-4));
        if i + 1 < segs.len() {
            assert!(s.duration_nanos >= segment && s.duration_nanos < segment + slack, "{s:?}");
            assert_eq!(s.start_nanos + s.duration_nanos, segs[i + 1].start_nanos);
        }
        fs::remove_file(file).unwrap();
    }
}

#[test]
fn mp4_writer_output_plays_in_ffmpeg() {
    if !have_ffmpeg() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let aus = h264_access_units(tmp.path());
    let frames = adts_frames(tmp.path());
    let path = tmp.path().join("export.mp4");
    let aac = Codec::Aac { sample_rate: 48_000, channels: 2 };
    let mut w = Mp4Writer::create(&path, Some(h264(None)), Some(aac)).unwrap();
    // Interleave by pts, as an exporter would; video starts 100 ms after audio.
    let video_pts = |k: usize| 100 * MS + k as i64 * SEC / 30;
    let audio_pts = |k: usize| k as i64 * 1024 * SEC / 48_000;
    let (mut v, mut a) = (0, 0);
    while v < aus.len() || a < frames.len() {
        if a == frames.len() || (v < aus.len() && video_pts(v) <= audio_pts(a)) {
            w.push_video(Sample { data: &aus[v].0, pts: video_pts(v), duration: SEC / 30, keyframe: aus[v].1 })
                .unwrap();
            v += 1;
        } else {
            w.push_audio(Sample { data: &frames[a], pts: audio_pts(a), duration: 1024 * SEC / 48_000, keyframe: true })
                .unwrap();
            a += 1;
        }
    }
    w.finish().unwrap();
    assert_eq!(file_names(tmp.path()), ["export.mp4", "in.aac", "in.h264"]);

    let data = fs::read(&path).unwrap();
    assert_eq!(top_boxes(&data).iter().map(|b| b.0).collect::<Vec<_>>(), [*b"ftyp", *b"moov", *b"mdat"]);
    let video = probe_stream(&path, "v:0", "codec_name,width,height,nb_read_frames,start_time,duration");
    let audio = probe_stream(&path, "a:0", "codec_name,sample_rate,channels,nb_read_frames,start_time,duration");
    eprintln!("export video: {video:?}\nexport audio: {audio:?}");
    let get = |s: &[(String, String)], k: &str| s.iter().find(|e| e.0 == k).map(|e| e.1.clone()).unwrap();
    assert_eq!(
        (get(&video, "codec_name"), get(&video, "width"), get(&video, "height")),
        ("h264".into(), "320".into(), "240".into())
    );
    assert_eq!(get(&video, "nb_read_frames"), "360");
    assert!(close(get(&video, "start_time").parse().unwrap(), 0.1, 1e-3));
    assert!(close(get(&video, "duration").parse().unwrap(), 12.0, 1e-3));
    assert_eq!((get(&audio, "codec_name"), get(&audio, "channels")), ("aac".into(), "2".into()));
    assert_eq!(get(&audio, "nb_read_frames"), frames.len().to_string());
    assert!(close(get(&audio, "start_time").parse().unwrap(), 0.0, 1e-3));
    assert!(close(get(&audio, "duration").parse().unwrap(), frames.len() as f64 * 1024.0 / 48_000.0, 1e-3));
    let streams = run(Command::new("ffprobe")
        .args(["-v", "error", "-show_entries", "stream=index", "-of", "csv=p=0"])
        .arg(&path));
    assert_eq!(streams.lines().count(), 2);
    assert_decodes_cleanly(&path);
}

#[test]
fn first_decode_time_reads_the_first_fragment() {
    let dir = tempfile::tempdir().unwrap();
    let mut w = SegmentWriter::new(dir.path(), Codec::Aac { sample_rate: 48_000, channels: 2 }, SEC).unwrap();
    let frame = 1024 * SEC / 48_000;
    let start = 37 * MS;
    let mut committed = Vec::new();
    for k in 0..100 {
        committed.extend(w.push(Sample { data: &[0x21, 0x10, k as u8], pts: start + k * frame, duration: frame, keyframe: false }).unwrap());
    }
    committed.extend(w.finish().unwrap());
    let file = dir.path().join("track.mp4");
    concat(dir.path(), &committed, &file);
    let t = first_decode_time(&file).unwrap().unwrap();
    assert!((t - start).abs() < 21 * MS / 1000 + 1, "{t}");
    // The init segment alone has no fragment.
    assert_eq!(first_decode_time(&dir.path().join("init.mp4")).unwrap(), None);
}
