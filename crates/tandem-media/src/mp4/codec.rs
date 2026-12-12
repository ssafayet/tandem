//! Codec specifics: H.264 Annex B → AVCC and the `avc1`/`avcC` sample entry (ISO/IEC 14496-15),
//! AAC ADTS stripping and the `mp4a`/`esds` sample entry with its AudioSpecificConfig
//! (ISO/IEC 14496-3 and -14).

use std::io;

use super::boxes::{boxed, full, Put};
use super::Codec;

/// Video timescale: 90 kHz, the MPEG convention.
const VIDEO_TIMESCALE: u32 = 90_000;

/// `ns` in units of `timescale`, rounded to the nearest unit (halves up). Rounding each
/// timestamp and differencing neighbours keeps durations free of cumulative drift.
pub(super) fn ticks(ns: i64, timescale: u32) -> i64 {
    let n = ns as i128 * timescale as i128;
    (2 * n + 1_000_000_000).div_euclid(2_000_000_000) as i64
}

/// A track's codec with what was learned from its samples (H.264 parameter sets).
pub(super) struct Format {
    codec: Codec,
    sps: Vec<Vec<u8>>,
    pps: Vec<Vec<u8>>,
}

impl Format {
    pub fn new(codec: Codec) -> io::Result<Self> {
        let mut sps = Vec::new();
        let mut pps = Vec::new();
        match &codec {
            Codec::H264 { width, height, sequence_header } => {
                if !(1..=0xFFFF).contains(width) || !(1..=0xFFFF).contains(height) {
                    return Err(invalid_input("H.264 dimensions must be 1…65535"));
                }
                for nal in annex_b_nals(sequence_header.as_deref().unwrap_or_default()) {
                    remember_parameter_set(&mut sps, &mut pps, nal);
                }
            }
            Codec::Aac { sample_rate, channels } => {
                if *sample_rate == 0 || channel_configuration(*channels).is_none() {
                    return Err(invalid_input("AAC needs a sample rate and 1–6 or 8 channels"));
                }
            }
        }
        Ok(Self { codec, sps, pps })
    }

    pub fn is_video(&self) -> bool {
        matches!(self.codec, Codec::H264 { .. })
    }

    pub fn timescale(&self) -> u32 {
        match self.codec {
            Codec::H264 { .. } => VIDEO_TIMESCALE,
            Codec::Aac { sample_rate, .. } => sample_rate,
        }
    }

    /// Display size for `tkhd` (0×0 for audio).
    pub fn dimensions(&self) -> (u32, u32) {
        match self.codec {
            Codec::H264 { width, height, .. } => (width, height),
            Codec::Aac { .. } => (0, 0),
        }
    }

    /// Duration assumed for a last sample that has none and no predecessor: one AAC frame, or
    /// one frame at 30 fps.
    pub fn nominal_duration(&self) -> i64 {
        match self.codec {
            Codec::H264 { .. } => 1_000_000_000 / 30,
            Codec::Aac { sample_rate, .. } => 1024 * 1_000_000_000 / sample_rate as i64,
        }
    }

    /// Whether the sample entry can be written (H.264 needs an SPS and a PPS).
    pub fn ready(&self) -> bool {
        !self.is_video() || (!self.sps.is_empty() && !self.pps.is_empty())
    }

    /// A sample as stored in MP4. H.264: AVCC (4-byte lengths) without SPS, PPS, AUD and filler
    /// NAL units; parameter sets are kept for the sample entry until a complete set is known.
    /// AAC: the raw frame without its ADTS header. Empty when nothing is left.
    pub fn convert(&mut self, data: &[u8]) -> Vec<u8> {
        if !self.is_video() {
            return strip_adts(data).to_vec();
        }
        let ready = self.ready();
        let mut out = Vec::with_capacity(data.len() + 16);
        for nal in annex_b_nals(data) {
            match nal[0] & 0x1F {
                NAL_SPS | NAL_PPS => {
                    if !ready {
                        remember_parameter_set(&mut self.sps, &mut self.pps, nal);
                    }
                }
                NAL_AUD | NAL_FILLER => {}
                _ => {
                    out.u32(nal.len() as u32);
                    out.bytes(nal);
                }
            }
        }
        out
    }

    /// The `stsd` entry: `avc1` (+ `avcC`, `colr`, `pasp`) or `mp4a` (+ `esds`).
    pub fn sample_entry(&self, o: &mut Vec<u8>) {
        match self.codec {
            Codec::H264 { width, height, .. } => boxed(o, b"avc1", |o| {
                o.bytes(&[0; 6]); // reserved
                o.u16(1); // data_reference_index
                o.bytes(&[0; 16]); // pre_defined, reserved
                o.u16(width as u16);
                o.u16(height as u16);
                o.u32(0x0048_0000); // 72 dpi, 16.16
                o.u32(0x0048_0000);
                o.u32(0); // reserved
                o.u16(1); // frame_count
                o.bytes(&[0; 32]); // compressorname (Pascal string)
                o.u16(0x0018); // depth
                o.u16(0xFFFF); // pre_defined = -1
                boxed(o, b"avcC", |o| o.bytes(&avc_decoder_configuration(&self.sps, &self.pps)));
                // BT.709 primaries, transfer and matrix, limited range: what the helpers encode.
                boxed(o, b"colr", |o| {
                    o.bytes(b"nclx");
                    o.u16(1);
                    o.u16(1);
                    o.u16(1);
                    o.u8(0); // full_range_flag = 0
                });
                boxed(o, b"pasp", |o| {
                    o.u32(1);
                    o.u32(1);
                });
            }),
            Codec::Aac { sample_rate, channels } => boxed(o, b"mp4a", |o| {
                o.bytes(&[0; 6]); // reserved
                o.u16(1); // data_reference_index
                o.bytes(&[0; 8]); // reserved
                o.u16(channels);
                o.u16(16); // samplesize
                o.u32(0); // pre_defined, reserved
                          // 16.16; rates above 65535 do not fit and are left to the AudioSpecificConfig.
                o.u32(if sample_rate <= 0xFFFF { sample_rate << 16 } else { 0 });
                esds(o, &audio_specific_config(sample_rate, channels));
            }),
        }
    }
}

const NAL_SPS: u8 = 7;
const NAL_PPS: u8 = 8;
const NAL_AUD: u8 = 9;
const NAL_FILLER: u8 = 12;

fn invalid_input(msg: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, msg)
}

fn remember_parameter_set(sps: &mut Vec<Vec<u8>>, pps: &mut Vec<Vec<u8>>, nal: &[u8]) {
    let list = match nal[0] & 0x1F {
        NAL_SPS if nal.len() >= 4 => sps,
        NAL_PPS => pps,
        _ => return,
    };
    if !list.iter().any(|p| p == nal) {
        list.push(nal.to_vec());
    }
}

/// NAL units of an Annex B stream: split at 3- or 4-byte start codes, trailing zero bytes (the
/// next 4-byte start code's leading zero, `trailing_zero_8bits`) removed, empty units skipped.
/// Bytes before the first start code are ignored.
pub(super) fn annex_b_nals(data: &[u8]) -> Vec<&[u8]> {
    let mut starts = Vec::new(); // first byte after each start code
    let mut i = 2;
    while i < data.len() {
        if data[i] > 1 {
            // No start code can end at i, i + 1 or i + 2.
            i += 3;
        } else if data[i] == 1 && data[i - 1] == 0 && data[i - 2] == 0 {
            starts.push(i + 1);
            i += 3;
        } else {
            i += 1;
        }
    }
    let mut nals = Vec::with_capacity(starts.len());
    for (k, &start) in starts.iter().enumerate() {
        let end = starts.get(k + 1).map_or(data.len(), |next| next - 3);
        let mut nal = &data[start..end];
        while let [rest @ .., 0] = nal {
            nal = rest;
        }
        if !nal.is_empty() {
            nals.push(nal);
        }
    }
    nals
}

/// AVCDecoderConfigurationRecord: version 1, profile / compatibility / level copied from the
/// first SPS, 4-byte NAL lengths, the SPS and PPS lists, and for High profiles the chroma format
/// and bit depths.
pub(super) fn avc_decoder_configuration(sps: &[Vec<u8>], pps: &[Vec<u8>]) -> Vec<u8> {
    let first = &sps[0];
    let profile = first[1];
    let mut o = vec![1, profile, first[2], first[3], 0xFC | 3]; // lengthSizeMinusOne = 3
    o.u8(0xE0 | sps.len() as u8);
    for s in sps {
        o.u16(s.len() as u16);
        o.bytes(s);
    }
    o.u8(pps.len() as u8);
    for p in pps {
        o.u16(p.len() as u16);
        o.bytes(p);
    }
    if matches!(profile, 100 | 110 | 122 | 144) {
        let (chroma, luma_depth, chroma_depth) = sps_chroma_format(first).unwrap_or((1, 0, 0));
        o.u8(0xFC | chroma);
        o.u8(0xF8 | luma_depth);
        o.u8(0xF8 | chroma_depth);
        o.u8(0); // numOfSequenceParameterSetExt
    }
    o
}

/// `chroma_format_idc`, `bit_depth_luma_minus8`, `bit_depth_chroma_minus8` of a High-profile SPS.
fn sps_chroma_format(sps: &[u8]) -> Option<(u8, u8, u8)> {
    // After the NAL header, profile_idc, constraint flags and level_idc. 16 bytes reach far
    // enough; emulation prevention bytes (00 00 03) are removed first.
    let mut rbsp = Vec::with_capacity(16);
    let mut zeros = 0;
    for &b in sps.get(4..)?.iter().take(16) {
        if zeros >= 2 && b == 3 {
            zeros = 0;
            continue;
        }
        zeros = if b == 0 { zeros + 1 } else { 0 };
        rbsp.push(b);
    }
    let mut r = Bits { data: &rbsp, pos: 0 };
    r.ue()?; // seq_parameter_set_id
    let chroma = r.ue()?;
    if chroma == 3 {
        r.bit()?; // separate_colour_plane_flag
    }
    let luma_depth = r.ue()?;
    let chroma_depth = r.ue()?;
    Some((chroma.min(3) as u8, luma_depth.min(7) as u8, chroma_depth.min(7) as u8))
}

/// MSB-first bit reader with Exp-Golomb codes.
struct Bits<'a> {
    data: &'a [u8],
    pos: usize,
}

impl Bits<'_> {
    fn bit(&mut self) -> Option<u32> {
        let byte = *self.data.get(self.pos / 8)?;
        let bit = (byte >> (7 - self.pos % 8)) & 1;
        self.pos += 1;
        Some(bit as u32)
    }

    fn ue(&mut self) -> Option<u32> {
        let mut zeros = 0;
        while self.bit()? == 0 {
            zeros += 1;
            if zeros > 31 {
                return None;
            }
        }
        let mut v = 0u32;
        for _ in 0..zeros {
            v = v << 1 | self.bit()?;
        }
        Some(((1u64 << zeros) - 1 + v as u64) as u32)
    }
}

/// `data` without its ADTS header (12-bit 0xFFF sync, layer 0; 7 bytes, or 9 with a CRC when
/// `protection_absent` is 0), bounded by the header's frame length. Other data is returned as is.
pub(super) fn strip_adts(data: &[u8]) -> &[u8] {
    if data.len() < 7 || data[0] != 0xFF || data[1] & 0xF6 != 0xF0 {
        return data;
    }
    let header = if data[1] & 1 == 1 { 7 } else { 9 };
    let frame_len = (data[3] as usize & 3) << 11 | (data[4] as usize) << 3 | (data[5] as usize) >> 5;
    let end = if (header..=data.len()).contains(&frame_len) { frame_len } else { data.len() };
    data.get(header..end).unwrap_or_default()
}

const AAC_SAMPLE_RATES: [u32; 13] =
    [96000, 88200, 64000, 48000, 44100, 32000, 24000, 22050, 16000, 12000, 11025, 8000, 7350];

/// MPEG-4 channelConfiguration: 1–6 map to themselves, 8 channels are configuration 7 (7.1).
fn channel_configuration(channels: u16) -> Option<u8> {
    match channels {
        1..=6 => Some(channels as u8),
        8 => Some(7),
        _ => None,
    }
}

/// AudioSpecificConfig for AAC-LC: audioObjectType 2 (5 bits), samplingFrequencyIndex (4 bits;
/// 15 followed by the 24-bit rate when it has no index), channelConfiguration (4 bits) and an
/// all-zero GASpecificConfig (frameLengthFlag, dependsOnCoreCoder, extensionFlag).
pub(super) fn audio_specific_config(sample_rate: u32, channels: u16) -> Vec<u8> {
    let mut bits = 0u64;
    let mut len = 0;
    let mut put = |value: u64, n: u32| {
        bits = bits << n | value;
        len += n;
    };
    put(2, 5);
    match AAC_SAMPLE_RATES.iter().position(|r| *r == sample_rate) {
        Some(index) => put(index as u64, 4),
        None => {
            put(15, 4);
            put(sample_rate as u64 & 0xFF_FFFF, 24);
        }
    }
    put(channel_configuration(channels).unwrap_or(0) as u64, 4);
    put(0, 3);
    let bytes = len.div_ceil(8);
    bits <<= bytes * 8 - len;
    (0..bytes).rev().map(|k| (bits >> (k * 8)) as u8).collect()
}

/// `esds`: ES_Descriptor ⊃ DecoderConfigDescriptor (MPEG-4 audio, audio stream) ⊃
/// DecoderSpecificInfo (the AudioSpecificConfig), plus an SLConfigDescriptor (predefined 2).
fn esds(o: &mut Vec<u8>, asc: &[u8]) {
    let mut config = vec![0x40, 0x15]; // objectTypeIndication: MPEG-4 audio; streamType 5 << 2 | 1
    config.bytes(&[0; 3]); // bufferSizeDB
    config.u32(0); // maxBitrate
    config.u32(0); // avgBitrate
    descriptor(&mut config, 0x05, asc);
    let mut es = vec![0, 0, 0]; // ES_ID (0 in files), flags
    descriptor(&mut es, 0x04, &config);
    descriptor(&mut es, 0x06, &[0x02]);
    full(o, b"esds", 0, 0, |o| descriptor(o, 0x03, &es));
}

/// An MPEG-4 descriptor: tag, size in 7-bit groups (high bit = more follow), body.
fn descriptor(o: &mut Vec<u8>, tag: u8, body: &[u8]) {
    o.u8(tag);
    let len = body.len();
    let groups = (1..4).take_while(|k| len >> (7 * k) > 0).count() + 1;
    for k in (0..groups).rev() {
        let more = if k > 0 { 0x80 } else { 0 };
        o.u8(more | (len >> (7 * k)) as u8 & 0x7F);
    }
    o.bytes(body);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn annex_b_to_avcc_drops_parameter_sets_aud_and_filler() {
        let sps = [0x67, 0x64, 0x00, 0x1F, 0xAC, 0xD9, 0x40, 0x50];
        let pps = [0x68, 0xEB, 0xE3, 0xCB];
        let mut au = vec![0, 0, 0, 1, 0x09, 0xF0]; // AUD, 4-byte start code
        au.extend([0, 0, 1]);
        au.extend(sps);
        au.extend([0, 0, 0, 1]);
        au.extend(pps);
        au.extend([0, 0, 1, 0x06, 0x05, 0x01, 0x80]); // SEI, kept
        au.extend([0, 0, 1, 0x0C, 0xFF, 0xFF, 0x80]); // filler
        au.extend([0, 0, 0, 1, 0x65, 0x88, 0x00, 0x03, 0x01, 0x00, 0x00]); // IDR + trailing zeros
        let mut f = Format::new(Codec::H264 { width: 640, height: 480, sequence_header: None }).unwrap();
        assert!(!f.ready());
        let out = f.convert(&au);
        assert_eq!(
            out,
            [&[0, 0, 0, 4, 0x06, 0x05, 0x01, 0x80][..], &[0, 0, 0, 5, 0x65, 0x88, 0x00, 0x03, 0x01]].concat()
        );
        assert!(f.ready());
        assert_eq!(f.sps, vec![sps.to_vec()]);
        assert_eq!(f.pps, vec![pps.to_vec()]);
        // Later parameter sets are dropped without replacing the first ones.
        f.convert(&[0, 0, 1, 0x67, 0x42, 0x00, 0x1E, 0x01, 0, 0, 1, 0x41, 0x9A]);
        assert_eq!(f.sps, vec![sps.to_vec()]);
    }

    #[test]
    fn annex_b_without_start_code_is_empty() {
        assert!(annex_b_nals(&[0x65, 0x88, 0x84]).is_empty());
        assert!(annex_b_nals(&[]).is_empty());
        assert_eq!(annex_b_nals(&[0, 0, 1, 0x41, 0, 0, 0, 1, 0x41, 2]), vec![&[0x41][..], &[0x41, 2]]);
    }

    #[test]
    fn sequence_header_supplies_parameter_sets() {
        let header = vec![0, 0, 0, 1, 0x67, 0x42, 0xC0, 0x1E, 0xDA, 0, 0, 0, 1, 0x68, 0xCE, 0x3C, 0x80];
        let f = Format::new(Codec::H264 { width: 2, height: 2, sequence_header: Some(header) }).unwrap();
        assert!(f.ready());
        // Baseline profile: no High-profile extension.
        assert_eq!(
            avc_decoder_configuration(&f.sps, &f.pps),
            [1, 0x42, 0xC0, 0x1E, 0xFF, 0xE1, 0, 5, 0x67, 0x42, 0xC0, 0x1E, 0xDA, 1, 0, 4, 0x68, 0xCE, 0x3C, 0x80]
        );
    }

    #[test]
    fn avcc_high_profile_carries_chroma_format() {
        // profile 100, sps_id ue(0) = 1, chroma_format_idc ue(1) = 010, depths ue(0) = 1, 1.
        let sps = vec![0x67, 100, 0x00, 0x28, 0b1010_1100];
        let record = avc_decoder_configuration(std::slice::from_ref(&sps), &[vec![0x68, 0xEE]]);
        assert_eq!(&record[..5], &[1, 100, 0x00, 0x28, 0xFF]);
        assert_eq!(&record[record.len() - 4..], &[0xFD, 0xF8, 0xF8, 0]);
        // 4:4:4 with 10-bit depths: ue(3) = 00100, separate_colour_plane 0, ue(2) = 011 twice.
        let sps444 = vec![0x67, 244, 0, 0x28, 0b1001_0000, 0b1101_1000];
        assert_eq!(sps_chroma_format(&sps444), Some((3, 2, 2)));
        assert_eq!(sps_chroma_format(&sps), Some((1, 0, 0)));
    }

    #[test]
    fn adts_header_is_stripped() {
        let payload = [0x21, 0x10, 0x05];
        let adts = |protection_absent: bool| {
            let header = if protection_absent { 7 } else { 9 };
            let len = header + payload.len();
            let mut h = vec![0xFF, 0xF0 | protection_absent as u8, 0x4C, 0x80 | (len >> 11) as u8];
            h.push((len >> 3) as u8);
            h.push(((len & 7) << 5) as u8 | 0x1F);
            h.push(0xFC);
            if !protection_absent {
                h.extend([0xAB, 0xCD]); // CRC
            }
            h.extend(payload);
            h
        };
        assert_eq!(strip_adts(&adts(true)), payload);
        assert_eq!(strip_adts(&adts(false)), payload);
        assert_eq!(strip_adts(&payload), payload);
        let mut f = Format::new(Codec::Aac { sample_rate: 48000, channels: 2 }).unwrap();
        assert_eq!(f.convert(&adts(true)), payload);
    }

    #[test]
    fn audio_specific_config_bits() {
        assert_eq!(audio_specific_config(48000, 2), [0x11, 0x90]);
        assert_eq!(audio_specific_config(44100, 1), [0x12, 0x08]);
        assert_eq!(audio_specific_config(48000, 8), [0x11, 0xB8]);
        // 32001 Hz has no index: 00010 1111 + 24-bit rate + 0010 000 → 40 bits.
        let rate = 32001u64;
        let expect = ((2u64 << 4 | 15) << 24 | rate) << 7 | 2 << 3;
        let expect: Vec<u8> = (0..5).rev().map(|k| (expect >> (k * 8)) as u8).collect();
        assert_eq!(audio_specific_config(32001, 2), expect);
    }

    #[test]
    fn descriptor_sizes() {
        let mut o = Vec::new();
        descriptor(&mut o, 5, &[1, 2]);
        assert_eq!(o, [5, 2, 1, 2]);
        let mut o = Vec::new();
        descriptor(&mut o, 4, &[0; 200]);
        assert_eq!(&o[..3], &[4, 0x81, 0x48]);
        assert_eq!(o.len(), 203);
    }

    #[test]
    fn ticks_round_to_nearest() {
        assert_eq!(ticks(0, 90_000), 0);
        assert_eq!(ticks(33_333_333, 90_000), 3000); // 2999.99997
        assert_eq!(ticks(16_666_667, 90_000), 1500); // 1500.00003
        assert_eq!(ticks(5_555, 90_000), 0); // 0.49995
        assert_eq!(ticks(5_556, 90_000), 1); // 0.50004
        assert_eq!(ticks(-16_666_667, 90_000), -1500);
        assert_eq!(ticks(21_333_333, 48_000), 1024);
        // Frame times truncated to whole ns still give exact 3000-tick durations: no drift.
        let at = |k: i64| ticks(k * 1_000_000_000 / 30, 90_000);
        assert!((1..100_000).all(|k| at(k) - at(k - 1) == 3000));
        // A day of 90 kHz time does not overflow.
        assert_eq!(ticks(86_400 * 1_000_000_000, 90_000), 86_400 * 90_000);
    }
}
