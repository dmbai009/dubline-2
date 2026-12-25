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

#[cfg(test)]
mod tests {
    use super::*;
    use oxideav_core::AudioFrame;

    #[test]
    fn reads_every_sample_format() -> Result<()> {
        use SampleFormat::*;
        let floats = |values: [f32; 4]| values.iter().flat_map(|value| value.to_le_bytes()).collect::<Vec<u8>>();
        let doubles = |values: [f64; 4]| values.iter().flat_map(|value| value.to_le_bytes()).collect::<Vec<u8>>();
        let whole = |values: [i32; 4], width: usize| values.iter().flat_map(|value| value.to_le_bytes()[..width].to_vec()).collect::<Vec<u8>>();
        // Two stereo frames: 0.5 and -0.5, then 0.25 and -1.
        let expected = [0.5, -0.5, 0.25, -1.0];
        for (format, bytes) in [
            (F32, floats([0.5, -0.5, 0.25, -1.0])),
            (F64, doubles([0.5, -0.5, 0.25, -1.0])),
            (S32, whole([1 << 30, -(1 << 30), 1 << 29, i32::MIN], 4)),
            (S24, whole([1 << 22, -(1 << 22), 1 << 21, -(1 << 23)], 3)),
            (S16, whole([1 << 14, -(1 << 14), 1 << 13, -(1 << 15)], 2)),
            (S8, whole([64, -64, 32, -128], 1)),
            (U8, vec![192, 64, 160, 0]),
        ] {
            assert_eq!(interleave(&[bytes], format, 2, 2)?, expected, "{format:?}");
        }
        for (format, left, right) in [
            (F32P, floats([0.5, 0.25, 9.0, 9.0]), floats([-0.5, -1.0, 9.0, 9.0])),
            (F64P, doubles([0.5, 0.25, 9.0, 9.0]), doubles([-0.5, -1.0, 9.0, 9.0])),
            (S32P, whole([1 << 30, 1 << 29, 9, 9], 4), whole([-(1 << 30), i32::MIN, 9, 9], 4)),
            (S16P, whole([1 << 14, 1 << 13, 9, 9], 2), whole([-(1 << 14), -(1 << 15), 9, 9], 2)),
            (U8P, vec![192, 160, 9, 9], vec![64, 0, 9, 9]),
        ] {
            // Bytes past the frames are not sound.
            assert_eq!(interleave(&[left.clone(), right.clone()], format, 2, 2)?, expected, "{format:?}");
            let short = right[..2 * format.bytes_per_sample() - 1].to_vec();
            assert!(interleave(&[left, short], format, 2, 2).is_err(), "{format:?} with a short plane");
        }
        Ok(())
    }

    /// Gives these frames for its first packet.
    struct Scripted {
        id: CodecId,
        params: Option<CodecParameters>,
        frames: Vec<AudioFrame>,
    }

    impl Decoder for Scripted {
        fn codec_id(&self) -> &CodecId {
            &self.id
        }
        fn send_packet(&mut self, _: &Packet) -> oxideav_core::Result<()> {
            Ok(())
        }
        fn receive_frame(&mut self) -> oxideav_core::Result<Frame> {
            if self.frames.is_empty() { Err(Error::NeedMore) } else { Ok(Frame::Audio(self.frames.remove(0))) }
        }
        fn flush(&mut self) -> oxideav_core::Result<()> {
            Ok(())
        }
        fn output_params(&self) -> Option<CodecParameters> {
            self.params.clone()
        }
    }

    #[test]
    fn collects_every_frame_of_a_packet_in_the_format_the_decoder_names() -> Result<()> {
        let frame = |samples: u32, data: Vec<Vec<u8>>| AudioFrame { samples, pts: None, data };
        let run = |params: Option<CodecParameters>, frames: Vec<AudioFrame>| -> Result<Vec<Decoded>> {
            let mut out = Vec::new();
            decode(&mut Scripted { id: CodecId::new("test"), params, frames }, b"packet", 48_000, SampleFormat::S16, &mut out)?;
            Ok(out)
        };
        // Said by the decoder: planar 8-bit at 32 kHz, two frames in one packet.
        let mut params = CodecParameters::audio(CodecId::new("test"));
        params.sample_format = Some(SampleFormat::U8P);
        params.sample_rate = Some(32_000);
        let out = run(Some(params), vec![frame(1, vec![vec![192], vec![64], vec![128]]), frame(2, vec![vec![0, 128], vec![128, 0], vec![128, 128]])])?;
        assert_eq!(out.iter().map(|decoded| (decoded.rate, decoded.channels)).collect::<Vec<_>>(), [(32_000, 3); 2]);
        assert_eq!((out[0].samples.as_slice(), out[1].samples.as_slice()), (&[0.5, -0.5, 0.0][..], &[-1.0, 0.0, 0.0, 0.0, -1.0, 0.0][..]));
        // Not said: the given format and rate, the channels from the size of the frame.
        let out = run(None, vec![frame(1, vec![vec![0, 64, 0, 192]])])?;
        assert_eq!((out[0].rate, out[0].channels, out[0].samples.as_slice()), (48_000, 2, &[0.5, -0.5][..]));
        assert!(run(None, vec![frame(4, vec![Vec::new()])]).is_err(), "A frame without channels");
        Ok(())
    }
}
