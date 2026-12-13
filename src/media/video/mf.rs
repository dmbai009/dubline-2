//! The video decoders of Windows (and of its Store extensions) as two backends: synchronous
//! Media Foundation transforms fed with packets, NV12 or P010 out.
//!
//! - [`open`]: decoding on the processor. It takes over the codecs a build leaves out of its
//!   software decoders, and streams a software decoder gives up on.
//! - [`open_gpu`]: decoding on the graphics card (DXVA) of any vendor, through a Direct3D 11
//!   device ([`super::d3d`]) handed to the transform with `MFT_MESSAGE_SET_D3D_MANAGER` before
//!   its media types are set. The track is taken only when the card's decoder has a profile
//!   for its codec, depth and size; a transform that is not Direct3D 11 aware, refuses the
//!   device, or turns out to decode in memory after all is given up, so that the next
//!   backend (the software decoders, then this one on the processor) takes over.
//!
//! The transform is made on the decoder's own thread (the [`super::guard`] thread) at the
//! first packet, so COM objects never cross threads; opening only checks that Windows has a
//! decoder for the codec (and the graphics card one for the stream).
use super::d3d::Device;
use super::{ColorInfo, PixelFormat, Plane, Samples, VideoDecoder, VideoFrame, nal};
use crate::media::demux::{CodecId, Packet, Track};
use crate::media::native::{Mf, media_type, pair, split};
use anyhow::{Context, Result, anyhow, bail, ensure};
use std::collections::{BTreeMap, VecDeque};
use std::ptr;
use std::sync::Arc;
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::CoTaskMemFree;
use windows::core::{GUID, Interface};

const TICKS: f64 = 10_000_000.0;

/// Opens the Media Foundation decoder for a track when Windows has one for its codec.
pub fn open(track: &Track) -> Result<Box<dyn VideoDecoder>> {
    let subtype = subtype(track)?;
    let _mf = Mf::new()?;
    ensure!(!activations(subtype)?.is_empty(), "Windows has no {} decoder", track.codec.tag());
    Ok(Box::new(MfDecoder::new(track, subtype, None)))
}

/// Opens the Media Foundation decoder for a track that Windows has a decoder for and the
/// graphics card decodes, to decode on the card.
pub fn open_gpu(track: &Track) -> Result<Box<dyn VideoDecoder>> {
    let subtype = subtype(track)?;
    let _mf = Mf::new()?;
    ensure!(!activations(subtype)?.is_empty(), "Windows has no {} decoder", track.codec.tag());
    let device = Device::new()?;
    device.check(track)?;
    Ok(Box::new(MfDecoder::new(track, subtype, Some(device))))
}

/// The Media Foundation subtype of a track's codec.
fn subtype(track: &Track) -> Result<GUID> {
    let subtype = match track.codec {
        CodecId::H264 => MFVideoFormat_H264,
        CodecId::Hevc => MFVideoFormat_HEVC,
        CodecId::Av1 => MFVideoFormat_AV1,
        CodecId::Vp9 => MFVideoFormat_VP90,
        CodecId::Vp8 => MFVideoFormat_VP80,
        CodecId::Mpeg2 => MFVideoFormat_MPEG2,
        CodecId::Mpeg4 => MFVideoFormat_MP4V,
        CodecId::Mjpeg => MFVideoFormat_MJPG,
        _ => bail!("Windows has no decoder for {}", track.codec.tag()),
    };
    // Windows' H.264 decoder reads 8-bit 4:2:0 only, and stalls on the rest.
    if track.codec == CodecId::H264
        && let Some(sps) = nal::avcc(&track.private).and_then(|config| config.parameter_sets.iter().find_map(|unit| nal::h264_sps(unit)))
    {
        ensure!(sps.bit_depth == 8 && sps.chroma_format <= 1, "Windows decodes 8-bit 4:2:0 H.264 only");
    }
    Ok(subtype)
}

/// The synchronous decoder transforms of Windows for a compressed subtype, best first.
fn activations(subtype: GUID) -> Result<Vec<IMFActivate>> {
    let input = MFT_REGISTER_TYPE_INFO { guidMajorType: MFMediaType_Video, guidSubtype: subtype };
    let mut found: *mut Option<IMFActivate> = ptr::null_mut();
    let mut count = 0u32;
    let flags = MFT_ENUM_FLAG_SYNCMFT | MFT_ENUM_FLAG_LOCALMFT | MFT_ENUM_FLAG_SORTANDFILTER;
    let mut list = Vec::new();
    unsafe {
        MFTEnumEx(MFT_CATEGORY_VIDEO_DECODER, flags, Some(&input), None, &mut found, &mut count)?;
        if found.is_null() {
            return Ok(list);
        }
        for index in 0..count as usize {
            if let Some(activate) = ptr::read(found.add(index)) {
                list.push(activate);
            }
        }
        CoTaskMemFree(Some(found as *const _));
    }
    Ok(list)
}

struct Transform {
    transform: IMFTransform,
    output: GUID,
    /// Coded size and row pitch of output frames.
    size: (u32, u32),
    stride: usize,
    provides_samples: bool,
    sample_size: u32,
    _mf: Mf,
}

pub struct MfDecoder {
    subtype: GUID,
    track: Track,
    transform: Option<Transform>,
    /// Parameter sets (Annex B) sent before the first packet after a reset.
    parameter_sets: Vec<u8>,
    configured: bool,
    /// NAL length size of length-prefixed H.264/HEVC packets.
    length_size: usize,
    times: BTreeMap<i64, (f64, f64)>,
    out: VecDeque<VideoFrame>,
    color: ColorInfo,
    nominal: f64,
    /// The graphics device decoding happens on, for the backend on the graphics card.
    device: Option<Device>,
}

// The transform is made, used and dropped on the decoder's own thread (see the module notes);
// the graphics device is free-threaded and protected for use from several threads.
unsafe impl Send for MfDecoder {}

impl MfDecoder {
    fn new(track: &Track, subtype: GUID, device: Option<Device>) -> Self {
        let config = match track.codec {
            CodecId::H264 => nal::avcc(&track.private),
            CodecId::Hevc => nal::hvcc(&track.private),
            _ => None,
        };
        let mut parameter_sets = Vec::new();
        let mut color = track.color.unwrap_or_default();
        if let Some(config) = &config {
            nal::to_annex_b(config.parameter_sets.iter().map(Vec::as_slice), &mut parameter_sets);
            let sps = config.parameter_sets.iter().find_map(|unit| if track.codec == CodecId::H264 { nal::h264_sps(unit) } else { nal::hevc_sps(unit) });
            if let Some(sps) = sps {
                color = sps.color.or(color);
            }
        } else if matches!(track.codec, CodecId::Mpeg2 | CodecId::Mpeg4) {
            parameter_sets = track.private.clone();
        }
        Self {
            subtype,
            track: track.clone(),
            transform: None,
            parameter_sets,
            configured: false,
            length_size: config.map_or(0, |config| config.length_size),
            times: BTreeMap::new(),
            out: VecDeque::new(),
            color,
            nominal: track.frame_rate.map_or(0.04, |fps| 1.0 / fps),
            device,
        }
    }

    /// Makes the transform: the first registered decoder that takes the stream.
    fn start(&mut self) -> Result<&mut Transform> {
        if self.transform.is_none() {
            let mf = Mf::new()?;
            let mut last = anyhow!("Windows has no decoder for this video");
            for activate in activations(self.subtype)? {
                match unsafe { self.configure(&activate) } {
                    Ok((transform, output, size, stride, info)) => {
                        self.transform = Some(Transform {
                            transform,
                            output,
                            size,
                            stride,
                            provides_samples: info.dwFlags & (MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0 as u32) != 0,
                            sample_size: info.cbSize,
                            _mf: mf,
                        });
                        break;
                    }
                    Err(error) => last = error,
                }
            }
            if self.transform.is_none() {
                return Err(last);
            }
        }
        self.transform.as_mut().context("Media Foundation decoder is missing")
    }

    unsafe fn configure(&self, activate: &IMFActivate) -> Result<(IMFTransform, GUID, (u32, u32), usize, MFT_OUTPUT_STREAM_INFO)> {
        unsafe {
            let transform: IMFTransform = activate.ActivateObject()?;
            if let Some(device) = &self.device {
                // The device goes to the decoder before its media types are set.
                let aware = transform.GetAttributes().and_then(|attributes| attributes.GetUINT32(&MF_SA_D3D11_AWARE)).unwrap_or(0);
                ensure!(aware != 0, "The Windows decoder does not decode on the graphics card");
                transform
                    .ProcessMessage(MFT_MESSAGE_SET_D3D_MANAGER, device.manager().as_raw() as usize)
                    .map_err(|error| anyhow!("The Windows decoder refused the graphics card: {error}"))?;
            }
            let input = media_type(MFMediaType_Video, self.subtype)?;
            if self.track.width > 0 && self.track.height > 0 {
                input.SetUINT64(&MF_MT_FRAME_SIZE, pair(self.track.width, self.track.height))?;
            }
            if let Some(fps) = self.track.frame_rate {
                input.SetUINT64(&MF_MT_FRAME_RATE, pair((fps * 1000.0).round() as u32, 1000))?;
            }
            input.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_MixedInterlaceOrProgressive.0 as u32)?;
            transform.SetInputType(0, &input, 0)?;
            let (output, size, stride) = choose_output(&transform)?;
            let info = transform.GetOutputStreamInfo(0)?;
            transform.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)?;
            transform.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)?;
            Ok((transform, output, size, stride, info))
        }
    }

    fn feed(&mut self, data: &[u8], pts: f64, duration: f64, keyframe: bool) -> Result<()> {
        let ticks = (pts * TICKS).round() as i64;
        self.times.insert(ticks, (pts, duration));
        while self.times.len() > 256 {
            self.times.pop_first();
        }
        let sample = sample(data, ticks, (duration * TICKS).round() as i64, keyframe)?;
        for _ in 0..64 {
            let transform = self.start()?;
            match unsafe { transform.transform.ProcessInput(0, &sample, 0) } {
                Ok(()) => {
                    self.drain()?;
                    return Ok(());
                }
                Err(error) if error.code() == MF_E_NOTACCEPTING => self.drain()?,
                Err(error) => return Err(anyhow!("Media Foundation decoder refused the video: {error}")),
            }
        }
        bail!("Media Foundation decoder accepts no more data")
    }

    /// Takes every frame the transform has ready.
    fn drain(&mut self) -> Result<()> {
        loop {
            let Some(transform) = self.transform.as_mut() else { return Ok(()) };
            let output = if transform.provides_samples {
                None
            } else {
                let buffer = unsafe { MFCreateMemoryBuffer(transform.sample_size.max(1))? };
                let sample = unsafe { MFCreateSample()? };
                unsafe { sample.AddBuffer(&buffer)? };
                Some(sample)
            };
            let mut buffers = [MFT_OUTPUT_DATA_BUFFER { dwStreamID: 0, pSample: std::mem::ManuallyDrop::new(output), dwStatus: 0, pEvents: std::mem::ManuallyDrop::new(None) }];
            let mut status = 0;
            let result = unsafe { transform.transform.ProcessOutput(0, &mut buffers, &mut status) };
            let [buffer] = buffers;
            let sample = std::mem::ManuallyDrop::into_inner(buffer.pSample);
            drop(std::mem::ManuallyDrop::into_inner(buffer.pEvents));
            match result {
                Ok(()) => {
                    if let Some(sample) = sample {
                        let frame = self.picture(&sample)?;
                        self.out.push_back(frame);
                    }
                }
                Err(error) if error.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => return Ok(()),
                Err(error) if error.code() == MF_E_TRANSFORM_STREAM_CHANGE => {
                    let (output, size, stride) = choose_output(&transform.transform)?;
                    let info = unsafe { transform.transform.GetOutputStreamInfo(0)? };
                    transform.output = output;
                    transform.size = size;
                    transform.stride = stride;
                    transform.provides_samples = info.dwFlags & (MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0 as u32) != 0;
                    transform.sample_size = info.cbSize;
                }
                Err(error) => return Err(anyhow!("Media Foundation decoder failed: {error}")),
            }
        }
    }

    /// Copies a decoded NV12 or P010 sample into a frame.
    fn picture(&mut self, sample: &IMFSample) -> Result<VideoFrame> {
        let transform = self.transform.as_ref().context("Media Foundation decoder is missing")?;
        let ticks = unsafe { sample.GetSampleTime() }.unwrap_or(0);
        let (pts, duration) = self.times.range(ticks - 5..=ticks + 5).next().map(|(_, times)| *times).unwrap_or((ticks as f64 / TICKS, self.nominal));
        let (coded_width, coded_height) = (transform.size.0 as usize, transform.size.1 as usize);
        let width = if self.track.width > 0 { (self.track.width as usize).min(coded_width) } else { coded_width };
        let height = if self.track.height > 0 { (self.track.height as usize).min(coded_height) } else { coded_height };
        let wide = transform.output == MFVideoFormat_P010;
        if let Some(device) = &mut self.device {
            let surface = unsafe { sample.GetBufferByIndex(0) }.ok().and_then(|buffer| buffer.cast::<IMFDXGIBuffer>().ok());
            let Some(surface) = surface else { bail!("The Windows decoder decoded on the processor instead of the graphics card") };
            let (surface, width, height) = device.read(&surface, width, height)?;
            let (format, planes) = surface.planes(width, height);
            let frame = VideoFrame {
                width,
                height,
                format,
                planes,
                pts,
                duration,
                color: self.color,
            };
            ensure!(frame.is_valid(), "Media Foundation decoder produced a damaged frame");
            return Ok(frame);
        }
        let unit = if wide { 2 } else { 1 };
        let buffer = unsafe { sample.ConvertToContiguousBuffer()? };
        let mut address = ptr::null_mut();
        let mut length = 0u32;
        unsafe { buffer.Lock(&mut address, None, Some(&mut length))? };
        let bytes = if address.is_null() { &[][..] } else { unsafe { std::slice::from_raw_parts(address, length as usize) } };
        let pitch = transform.stride.max(coded_width * unit);
        let rows = crate::media::native::nv12_rows(bytes.len(), pitch, coded_height);
        let copied = (|| -> Result<(Samples, Samples, usize)> {
            let chroma_start = rows * pitch;
            ensure!(chroma_start + (height / 2).saturating_sub(1) * pitch + width * unit <= bytes.len() && height * pitch <= bytes.len(), "Truncated video frame");
            let take = |start: usize, rows: usize| -> Vec<u8> {
                let mut plane = Vec::with_capacity(rows * width * unit);
                for row in 0..rows {
                    plane.extend_from_slice(&bytes[start + row * pitch..start + row * pitch + width * unit]);
                }
                plane
            };
            let luma = take(0, height);
            let chroma = take(chroma_start, height.div_ceil(2));
            Ok(if wide {
                let words = |data: Vec<u8>| Samples::U16(Arc::new(data.chunks_exact(2).map(|pair| u16::from_le_bytes([pair[0], pair[1]])).collect()));
                (words(luma), words(chroma), width)
            } else {
                (Samples::U8(Arc::new(luma)), Samples::U8(Arc::new(chroma)), width)
            })
        })();
        unsafe { buffer.Unlock()? };
        let (luma, chroma, stride) = copied?;
        let frame = VideoFrame {
            width,
            height,
            format: if wide { PixelFormat::P010 } else { PixelFormat::Nv12 },
            planes: vec![Plane::packed(luma, stride, height), Plane::packed(chroma, stride, height.div_ceil(2))],
            pts,
            duration,
            color: self.color,
        };
        ensure!(frame.is_valid(), "Media Foundation decoder produced a damaged frame");
        Ok(frame)
    }
}

/// Picks NV12 (8-bit) or P010 (deeper) output and returns it with the coded size and pitch.
fn choose_output(transform: &IMFTransform) -> Result<(GUID, (u32, u32), usize)> {
    unsafe {
        let mut chosen = None;
        for index in 0..64 {
            let Ok(candidate) = transform.GetOutputAvailableType(0, index) else { break };
            let subtype = candidate.GetGUID(&MF_MT_SUBTYPE)?;
            if subtype == MFVideoFormat_NV12 || subtype == MFVideoFormat_P010 {
                chosen = Some(candidate);
                break;
            }
        }
        let chosen = chosen.context("The Media Foundation decoder has no NV12 or P010 output")?;
        transform.SetOutputType(0, &chosen, 0)?;
        let current = transform.GetOutputCurrentType(0)?;
        let subtype = current.GetGUID(&MF_MT_SUBTYPE)?;
        let (width, height) = split(current.GetUINT64(&MF_MT_FRAME_SIZE)?);
        let unit = if subtype == MFVideoFormat_P010 { 2 } else { 1 };
        let stride = current.GetUINT32(&MF_MT_DEFAULT_STRIDE).map_or(width as usize * unit, |stride| (stride as i32).unsigned_abs() as usize);
        Ok((subtype, (width, height), stride))
    }
}

fn sample(data: &[u8], ticks: i64, duration: i64, keyframe: bool) -> Result<IMFSample> {
    unsafe {
        let buffer = MFCreateMemoryBuffer(u32::try_from(data.len().max(1))?)?;
        let mut address = ptr::null_mut();
        buffer.Lock(&mut address, None, None)?;
        ptr::copy_nonoverlapping(data.as_ptr(), address, data.len());
        buffer.Unlock()?;
        buffer.SetCurrentLength(u32::try_from(data.len())?)?;
        let sample = MFCreateSample()?;
        sample.AddBuffer(&buffer)?;
        sample.SetSampleTime(ticks)?;
        if duration > 0 {
            sample.SetSampleDuration(duration)?;
        }
        if keyframe {
            sample.SetUINT32(&MFSampleExtension_CleanPoint, 1)?;
        }
        Ok(sample)
    }
}

impl VideoDecoder for MfDecoder {
    fn name(&self) -> String {
        match &self.device {
            Some(device) => format!("Media Foundation {} on {}", self.track.codec.tag(), device.adapter),
            None => format!("Media Foundation {}", self.track.codec.tag()),
        }
    }

    fn decode(&mut self, packet: &Packet) -> Result<()> {
        let duration = if packet.duration > 0.0 { packet.duration } else { self.nominal };
        let mut data = Vec::new();
        if !self.configured {
            self.configured = true;
            data.extend_from_slice(&self.parameter_sets);
        }
        // Windows' H.264 and HEVC decoders read Annex B.
        if !nal::looks_annex_b(&packet.data, self.length_size) {
            nal::to_annex_b(nal::units(&packet.data, self.length_size), &mut data);
        } else if data.is_empty() {
            return self.feed(&packet.data, packet.pts, duration, packet.keyframe);
        } else {
            data.extend_from_slice(&packet.data);
        }
        self.feed(&data, packet.pts, duration, packet.keyframe)
    }

    fn flush(&mut self) -> Result<()> {
        if let Some(transform) = &self.transform {
            unsafe {
                transform.transform.ProcessMessage(MFT_MESSAGE_NOTIFY_END_OF_STREAM, 0)?;
                transform.transform.ProcessMessage(MFT_MESSAGE_COMMAND_DRAIN, 0)?;
            }
            self.drain()?;
        }
        Ok(())
    }

    fn receive(&mut self) -> Option<VideoFrame> {
        self.out.pop_front()
    }

    fn reset_for_seek(&mut self) {
        if let Some(transform) = &self.transform {
            unsafe {
                let _ = transform.transform.ProcessMessage(MFT_MESSAGE_COMMAND_FLUSH, 0);
                let _ = transform.transform.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0);
            }
        }
        self.configured = false;
        self.times.clear();
        self.out.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_decodes_h264_packets() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("clip.mp4");
        crate::media::write_test_clip(&path, 320, 180, 24, 24, &[])?;
        let factories = vec![super::super::Factory::media_foundation()];
        let mut player = super::super::Player::with_factories(&path, factories)?;
        assert_eq!(player.backend(), Some(super::super::Backend::MediaFoundation));
        let frame = player.frame_at(0.5)?;
        assert_eq!((frame.width, frame.height, frame.format), (320, 180, PixelFormat::Nv12));
        assert!((frame.pts - 0.5).abs() < 0.03, "{}", frame.pts);
        // The left half of the test clip is grey at 16 + 8 × frame.
        let Samples::U8(luma) = &frame.planes[0].samples else { bail!("8-bit frame expected") };
        let level = f64::from(luma[90 * 320 + 40]);
        assert!(((level - 16.0) / 8.0 - 12.0).abs() < 0.6, "level {level}");
        let mut count = 0;
        let mut player = super::super::Player::with_factories(&path, vec![super::super::Factory::media_foundation()])?;
        while player.next_frame()?.is_some() {
            count += 1;
        }
        assert_eq!(count, 24);
        Ok(())
    }
}
