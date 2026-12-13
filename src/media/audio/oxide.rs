//! Runs the decoders built on `oxideav-core` (AC-3, E-AC-3 and DTS): packets in, frames of
//! any sample format out as interleaved `f32`.
use anyhow::{Result, anyhow, bail};
use oxideav_core::{CodecId, CodecParameters, Decoder, Error, Frame, Packet, SampleFormat, TimeBase};

/// Parameters asking for `f32` output.
pub fn parameters(codec: &str, rate: u32) -> CodecParameters {
    let mut params = CodecParameters::audio(CodecId::new(codec));
    params.sample_format = Some(SampleFormat::F32);
    params.sample_rate = (rate > 0).then_some(rate);
    params
}

/// One frame of decoded audio: its rate, channel count and interleaved samples.
pub struct Decoded {
    pub rate: u32,
    pub channels: usize,
    pub samples: Vec<f32>,
}

/// Sends `data` and collects every frame the decoder gives for it. `format` is the sample
/// format of decoders that do not say.
pub fn decode(decoder: &mut dyn Decoder, data: &[u8], fallback_rate: u32, format: SampleFormat, out: &mut Vec<Decoded>) -> Result<()> {
    decoder.send_packet(&Packet::new(0, TimeBase::new(1, i64::from(fallback_rate.max(1))), data.to_vec())).map_err(|error| anyhow!("{error}"))?;
    loop {
        match decoder.receive_frame() {
            Ok(Frame::Audio(frame)) => {
                let params = decoder.output_params();
                let format = params.as_ref().and_then(|params| params.sample_format).unwrap_or(format);
                let rate = params.as_ref().and_then(|params| params.sample_rate).unwrap_or(fallback_rate);
                let count = frame.samples as usize;
                let channels = if format.is_planar() {
                    frame.data.len()
                } else {
                    let declared = params.as_ref().and_then(|params| params.channels).map_or(0, usize::from);
                    let width = format.bytes_per_sample().max(1);
                    match frame.data.first() {
                        Some(plane) if count > 0 => plane.len() / width / count,
                        _ => declared,
                    }
                };
                if channels == 0 || rate == 0 {
                    bail!("The audio decoder produced no channels");
                }
                out.push(Decoded { rate, channels, samples: interleave(&frame.data, format, channels, count)? });
            }
            Ok(_) => continue,
            Err(Error::NeedMore | Error::Eof) => return Ok(()),
            Err(error) => return Err(anyhow!("{error}")),
        }
    }
}

fn interleave(data: &[Vec<u8>], format: SampleFormat, channels: usize, count: usize) -> Result<Vec<f32>> {
    let width = format.bytes_per_sample();
    let value = |raw: &[u8]| -> f32 {
        match format {
            SampleFormat::F32 | SampleFormat::F32P => f32::from_le_bytes([raw[0], raw[1], raw[2], raw[3]]),
            SampleFormat::F64 | SampleFormat::F64P => f64::from_le_bytes(raw[..8].try_into().unwrap_or_default()) as f32,
            SampleFormat::S16 | SampleFormat::S16P => f32::from(i16::from_le_bytes([raw[0], raw[1]])) / 32_768.0,
            SampleFormat::S24 => (i32::from_le_bytes([0, raw[0], raw[1], raw[2]]) >> 8) as f32 / 8_388_608.0,
            SampleFormat::S32 | SampleFormat::S32P => i32::from_le_bytes([raw[0], raw[1], raw[2], raw[3]]) as f32 / 2_147_483_648.0,
            SampleFormat::U8 | SampleFormat::U8P => (f32::from(raw[0]) - 128.0) / 128.0,
            SampleFormat::S8 => f32::from(raw[0] as i8) / 128.0,
            _ => 0.0,
        }
    };
    let mut samples = Vec::with_capacity(channels * count);
    if format.is_planar() {
        for plane in data {
            if plane.len() < count * width {
                bail!("A decoded plane is short");
            }
        }
        for frame in 0..count {
            for plane in data {
                samples.push(value(&plane[frame * width..]));
            }
        }
    } else {
        let plane = data.first().map(Vec::as_slice).unwrap_or_default();
        let total = (channels * count).min(plane.len() / width.max(1));
        samples.extend(plane.chunks_exact(width).take(total).map(value));
    }
    Ok(samples)
}
