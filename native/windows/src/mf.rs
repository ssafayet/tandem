//! Media Foundation plumbing shared by capture, encoding and export.

use std::sync::Once;

use windows::core::{GUID, PWSTR};
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::CoTaskMemFree;

use crate::util::{Context, Result};

pub fn startup() {
    static START: Once = Once::new();
    START.call_once(|| unsafe {
        if let Err(e) = MFStartup(MF_VERSION, MFSTARTUP_NOSOCKET) {
            crate::output::log(format!("MFStartup failed: {e}"));
        }
    });
}

/// Two u32s packed the Media Foundation way (frame size, frame rate, aspect ratio).
pub fn pack(hi: u32, lo: u32) -> u64 {
    ((hi as u64) << 32) | lo as u64
}

pub fn unpack(v: u64) -> (u32, u32) {
    ((v >> 32) as u32, v as u32)
}

pub fn attributes(n: u32) -> Result<IMFAttributes> {
    let mut a: Option<IMFAttributes> = None;
    unsafe { MFCreateAttributes(&mut a, n) }.ctx("internal", "MFCreateAttributes")?;
    a.ok_or_else(|| crate::util::err("internal", "MFCreateAttributes returned nothing"))
}

pub fn video_type(subtype: &GUID, width: u32, height: u32, fps: u32) -> Result<IMFMediaType> {
    unsafe {
        let t = MFCreateMediaType().ctx("encoderFailed", "MFCreateMediaType")?;
        t.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video).ctx("encoderFailed", "media type")?;
        t.SetGUID(&MF_MT_SUBTYPE, subtype).ctx("encoderFailed", "media type")?;
        t.SetUINT64(&MF_MT_FRAME_SIZE, pack(width, height)).ctx("encoderFailed", "frame size")?;
        t.SetUINT64(&MF_MT_FRAME_RATE, pack(fps.max(1), 1)).ctx("encoderFailed", "frame rate")?;
        t.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, pack(1, 1)).ctx("encoderFailed", "aspect ratio")?;
        t.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32).ctx("encoderFailed", "interlace")?;
        Ok(t)
    }
}

pub fn audio_pcm_type(subtype: &GUID, sample_rate: u32, channels: u32, bits: u32) -> Result<IMFMediaType> {
    unsafe {
        let t = MFCreateMediaType().ctx("encoderFailed", "MFCreateMediaType")?;
        let block = channels * bits / 8;
        t.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Audio).ctx("encoderFailed", "media type")?;
        t.SetGUID(&MF_MT_SUBTYPE, subtype).ctx("encoderFailed", "media type")?;
        t.SetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND, sample_rate).ctx("encoderFailed", "sample rate")?;
        t.SetUINT32(&MF_MT_AUDIO_NUM_CHANNELS, channels).ctx("encoderFailed", "channels")?;
        t.SetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE, bits).ctx("encoderFailed", "bits")?;
        t.SetUINT32(&MF_MT_AUDIO_BLOCK_ALIGNMENT, block).ctx("encoderFailed", "block alignment")?;
        t.SetUINT32(&MF_MT_AUDIO_AVG_BYTES_PER_SECOND, block * sample_rate).ctx("encoderFailed", "byte rate")?;
        t.SetUINT32(&MF_MT_ALL_SAMPLES_INDEPENDENT, 1).ctx("encoderFailed", "independent")?;
        Ok(t)
    }
}

/// A sample holding a copy of `data`, timed in nanoseconds.
pub fn sample_from(data: &[u8], pts: i64, duration: i64) -> Result<IMFSample> {
    unsafe {
        let buffer = MFCreateMemoryBuffer(data.len() as u32).ctx("encoderFailed", "MFCreateMemoryBuffer")?;
        let mut ptr: *mut u8 = std::ptr::null_mut();
        buffer.Lock(&mut ptr, None, None).ctx("encoderFailed", "lock buffer")?;
        std::ptr::copy_nonoverlapping(data.as_ptr(), ptr, data.len());
        let _ = buffer.Unlock();
        buffer.SetCurrentLength(data.len() as u32).ctx("encoderFailed", "buffer length")?;
        let sample = MFCreateSample().ctx("encoderFailed", "MFCreateSample")?;
        sample.AddBuffer(&buffer).ctx("encoderFailed", "add buffer")?;
        sample.SetSampleTime(crate::util::nanos_to_hns(pts)).ctx("encoderFailed", "sample time")?;
        sample.SetSampleDuration(crate::util::nanos_to_hns(duration).max(1)).ctx("encoderFailed", "sample duration")?;
        Ok(sample)
    }
}

/// An empty sample with a `size`-byte buffer, for MFTs that don't allocate their output.
pub fn empty_sample(size: u32) -> Result<IMFSample> {
    unsafe {
        let buffer = MFCreateMemoryBuffer(size.max(1)).ctx("encoderFailed", "MFCreateMemoryBuffer")?;
        let sample = MFCreateSample().ctx("encoderFailed", "MFCreateSample")?;
        sample.AddBuffer(&buffer).ctx("encoderFailed", "add buffer")?;
        Ok(sample)
    }
}

/// The bytes of a sample's buffers.
pub fn sample_bytes(sample: &IMFSample) -> Result<Vec<u8>> {
    unsafe {
        let buffer = sample.ConvertToContiguousBuffer().ctx("encoderFailed", "contiguous buffer")?;
        let mut ptr: *mut u8 = std::ptr::null_mut();
        let mut len = 0u32;
        buffer.Lock(&mut ptr, None, Some(&mut len)).ctx("encoderFailed", "lock buffer")?;
        let out = std::slice::from_raw_parts(ptr, len as usize).to_vec();
        let _ = buffer.Unlock();
        Ok(out)
    }
}

pub fn blob(attrs: &IMFAttributes, key: &GUID) -> Option<Vec<u8>> {
    unsafe {
        let size = attrs.GetBlobSize(key).ok()?;
        let mut buf = vec![0u8; size as usize];
        attrs.GetBlob(key, &mut buf, None).ok()?;
        Some(buf)
    }
}

pub fn string(attrs: &IMFAttributes, key: &GUID) -> Option<String> {
    unsafe {
        let mut p = PWSTR::null();
        let mut len = 0u32;
        attrs.GetAllocatedString(key, &mut p, &mut len).ok()?;
        let s = crate::util::from_pwstr(p);
        CoTaskMemFree(Some(p.0 as *const _));
        Some(s)
    }
}

/// Enumerate MFTs; the activation objects are released when the Vec drops.
pub fn enum_transforms(category: GUID, flags: MFT_ENUM_FLAG, input: Option<MFT_REGISTER_TYPE_INFO>, output: Option<MFT_REGISTER_TYPE_INFO>) -> Vec<IMFActivate> {
    unsafe {
        let mut list: *mut Option<IMFActivate> = std::ptr::null_mut();
        let mut count = 0u32;
        let inp = input.as_ref().map(|i| i as *const _);
        let out = output.as_ref().map(|o| o as *const _);
        if MFTEnumEx(category, flags, inp, out, &mut list, &mut count).is_err() || list.is_null() {
            return Vec::new();
        }
        let items = std::slice::from_raw_parts_mut(list, count as usize);
        let result = items.iter_mut().filter_map(|a| a.take()).collect();
        CoTaskMemFree(Some(list as *const _));
        result
    }
}
