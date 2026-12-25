//! Uncompressed audio: integer samples of 8 to 32 bits and floats, either byte order.
use super::{AudioDecoder, Block, layout};
use crate::media::decode::RATES;
use crate::media::demux::{PcmFormat, Track};
use anyhow::{Context, Result, ensure};

pub struct Pcm {
    format: PcmFormat,
    rate: u32,
    layout: Vec<layout::Speaker>,
    /// Bytes of a frame cut by a packet boundary.
    rest: Vec<u8>,
}

pub fn open(track: &Track) -> Result<Box<dyn AudioDecoder>> {
    let format = track.pcm.context("The PCM format is unknown")?;
    ensure!(matches!((format.float, format.bits), (false, 8 | 16 | 24 | 32) | (true, 32 | 64)), "Unsupported PCM sample format");
    ensure!(RATES.contains(&track.sample_rate) && (1..=32).contains(&track.channels), "Unsupported PCM layout");
    Ok(Box::new(Pcm { format, rate: track.sample_rate, layout: layout::wave(usize::from(track.channels)), rest: Vec::new() }))
}

impl Pcm {
    fn sample(&self, raw: &[u8]) -> f32 {
        let mut bytes = [0u8; 8];
        let width = raw.len();
        // Little-endian, whatever the stream stores.
        for (index, byte) in raw.iter().enumerate() {
            bytes[if self.format.big_endian { width - 1 - index } else { index }] = *byte;
        }
        match (self.format.float, width) {
            (true, 4) => f32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]),
            (true, _) => f64::from_le_bytes(bytes) as f32,
            (false, 1) if !self.format.signed => (f32::from(bytes[0]) - 128.0) / 128.0,
            (false, 1) => f32::from(bytes[0] as i8) / 128.0,
            (false, 2) => f32::from(i16::from_le_bytes([bytes[0], bytes[1]])) / 32_768.0,
            (false, 3) => (i32::from_le_bytes([0, bytes[0], bytes[1], bytes[2]]) >> 8) as f32 / 8_388_608.0,
            (false, _) => i32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]) as f32 / 2_147_483_648.0,
        }
    }
}

impl AudioDecoder for Pcm {
    fn name(&self) -> &'static str {
        "PCM"
    }

    fn decode(&mut self, frame: &[u8], out: &mut Vec<Block>) -> Result<()> {
        let width = usize::from(self.format.bits / 8);
        let stride = width * self.layout.len();
        let mut data = std::mem::take(&mut self.rest);
        data.extend_from_slice(frame);
        let whole = data.len() / stride * stride;
        let samples: Vec<f32> = data[..whole].chunks_exact(width).map(|raw| self.sample(raw)).collect();
        self.rest = data[whole..].to_vec();
        if !samples.is_empty() {
            out.push(Block { rate: self.rate, layout: self.layout.clone(), samples });
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn decoder(bits: u16, float: bool, big_endian: bool, signed: bool) -> Box<dyn AudioDecoder> {
        let track = Track { sample_rate: 8_000, channels: 1, pcm: Some(PcmFormat { bits, float, big_endian, signed }), ..Track::default() };
        open(&track).unwrap()
    }

    fn decode(decoder: &mut dyn AudioDecoder, bytes: &[u8]) -> Vec<f32> {
        let mut out = Vec::new();
        decoder.decode(bytes, &mut out).unwrap();
        out.into_iter().flat_map(|block| block.samples).collect()
    }

    #[test]
    fn reads_every_sample_format() {
        assert_eq!(decode(&mut *decoder(16, false, false, true), &[0x00, 0x40, 0x00, 0xC0]), [0.5, -0.5]);
        assert_eq!(decode(&mut *decoder(16, false, true, true), &[0x40, 0x00]), [0.5]);
        assert_eq!(decode(&mut *decoder(24, false, true, true), &[0xC0, 0x00, 0x00]), [-0.5]);
        assert_eq!(decode(&mut *decoder(8, false, false, false), &[192, 64]), [0.5, -0.5]);
        assert_eq!(decode(&mut *decoder(32, true, false, true), &0.25f32.to_le_bytes()), [0.25]);
        assert_eq!(decode(&mut *decoder(64, true, true, true), &0.75f64.to_be_bytes()), [0.75]);
        // A sample cut by a packet boundary is completed by the next packet.
        let mut split = decoder(24, false, false, true);
        assert!(decode(&mut *split, &[0x00, 0x00]).is_empty());
        assert_eq!(decode(&mut *split, &[0x40]), [0.5]);
    }

    #[test]
    fn refuses_layouts_and_sample_formats_it_cannot_read() {
        let track = |bits, float, channels, sample_rate| Track { sample_rate, channels, pcm: Some(PcmFormat { bits, float, big_endian: false, signed: true }), ..Track::default() };
        for (bits, float) in [(0, false), (12, false), (20, false), (64, false), (16, true), (24, true)] {
            assert!(open(&track(bits, float, 2, 48_000)).is_err(), "{bits} bits, float {float}");
        }
        for (channels, rate, accepted) in [(0, 48_000, false), (33, 48_000, false), (2, 0, false), (2, 10, false), (2, u32::MAX, false), (1, 8_000, true), (32, 192_000, true)] {
            assert_eq!(open(&track(16, false, channels, rate)).is_ok(), accepted, "{channels} channels at {rate} Hz");
        }
        assert!(open(&Track { pcm: None, ..track(16, false, 2, 48_000) }).is_err());
    }

    #[test]
    fn a_surround_frame_cut_by_packets_keeps_its_channels() {
        let track = Track { sample_rate: 48_000, channels: 6, pcm: Some(PcmFormat { bits: 16, float: false, big_endian: false, signed: true }), ..Track::default() };
        // Channel c of frame f holds f * 6 + c.
        let bytes: Vec<u8> = (0..5 * 6i16).flat_map(|value| value.to_le_bytes()).collect();
        for size in [1, 5, 7, 13, 59] {
            let mut decoder = open(&track).unwrap();
            let mut out = Vec::new();
            for packet in bytes.chunks(size) {
                decoder.decode(packet, &mut out).unwrap();
            }
            assert!(out.iter().all(|block| block.layout == layout::wave(6) && block.samples.len() % 6 == 0));
            let samples: Vec<f32> = out.into_iter().flat_map(|block| block.samples).collect();
            assert_eq!(samples, (0..30).map(|value| value as f32 / 32_768.0).collect::<Vec<_>>(), "packets of {size} bytes");
        }
    }
}
