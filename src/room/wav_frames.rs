//! Opt-in lossless transport of recorded WAV files. Each frame expands to
//! min(CHUNK, remaining) bytes. A frame of exactly that size is already raw.
//! A shorter frame is a raw DEFLATE stream of byte-shuffled data. Resuming
//! requires no state from earlier frames, even at a non-aligned byte offset.
use super::CHUNK;
use anyhow::{Result, ensure};
use flate2::{Compress, Compression, Decompress, FlushCompress, FlushDecompress, Status};

pub(super) fn eligible(name: &str) -> bool {
    name.starts_with("recordings/") && name.ends_with(".wav")
}

pub(super) struct Encoder {
    compressor: Compress,
    lanes: Vec<u8>,
    encoded: Vec<u8>,
    skip: usize,
}

impl Encoder {
    pub(super) fn new() -> Self {
        Self {
            compressor: Compress::new(Compression::fast(), false),
            lanes: vec![0; CHUNK],
            encoded: vec![0; CHUNK],
            skip: 0,
        }
    }

    pub(super) fn encode<'a>(&'a mut self, raw: &'a [u8]) -> &'a [u8] {
        if self.skip != 0 {
            self.skip -= 1;
            return raw;
        }
        if raw.len() < 256 { return raw; }
        // Group high bytes of 16/32-bit samples. No audio decode, float
        // conversion or assumptions about headers, channel count or padding.
        let width = raw.len() / 4;
        for (i, frame) in raw.chunks_exact(4).enumerate() {
            for lane in 0..4 {
                self.lanes[lane * width + i] = frame[lane];
            }
        }
        self.lanes[4 * width..raw.len()].copy_from_slice(&raw[4 * width..]);
        self.compressor.reset();
        let result = self.compressor.compress(&self.lanes[..raw.len()], &mut self.encoded, FlushCompress::Finish);
        let bytes = self.compressor.total_out() as usize;
        if matches!(result, Ok(Status::StreamEnd)) && self.compressor.total_in() == raw.len() as u64
            && bytes < raw.len() - raw.len() / 32
        {
            &self.encoded[..bytes]
        } else {
            // Avoid repeatedly spending CPU on incompressible sources.
            self.skip = 15;
            raw
        }
    }
}

pub(super) struct Decoder {
    decompressor: Decompress,
    lanes: Vec<u8>,
    raw: Vec<u8>,
}

impl Decoder {
    pub(super) fn new() -> Self {
        Self { decompressor: Decompress::new(false), lanes: vec![0; CHUNK + 1], raw: vec![0; CHUNK] }
    }

    pub(super) fn decode<'a>(&'a mut self, payload: &'a [u8], expected: usize) -> Result<&'a [u8]> {
        ensure!(!payload.is_empty() && payload.len() <= expected && expected <= CHUNK, "Invalid WAV frame size");
        if payload.len() == expected { return Ok(payload); }
        self.decompressor.reset(false);
        let status = self.decompressor.decompress(payload, &mut self.lanes[..=expected], FlushDecompress::Finish)?;
        ensure!(status == Status::StreamEnd && self.decompressor.total_in() == payload.len() as u64
            && self.decompressor.total_out() == expected as u64, "Invalid compressed WAV frame");
        let width = expected / 4;
        for (i, frame) in self.raw[..expected].chunks_exact_mut(4).enumerate() {
            for lane in 0..4 {
                frame[lane] = self.lanes[lane * width + i];
            }
        }
        self.raw[4 * width..expected].copy_from_slice(&self.lanes[4 * width..expected]);
        Ok(&self.raw[..expected])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_including_padding_and_raw_frames() -> Result<()> {
        let (mut encoder, mut decoder) = (Encoder::new(), Decoder::new());
        let mut raw = Vec::with_capacity(CHUNK);
        for i in 0..CHUNK / 4 {
            raw.extend_from_slice(&((i as f32 * 0.03).sin() * 0.4).to_le_bytes());
        }
        for len in [CHUNK, CHUNK - 1, CHUNK - 2, CHUNK - 3, 101, 1] {
            let bytes = encoder.encode(&raw[..len]);
            if len > 256 { assert!(bytes.len() < len); }
            assert_eq!(decoder.decode(bytes, len)?, &raw[..len]);
        }
        Ok(())
    }

    #[test]
    fn rejects_wrong_expanded_length_and_trailing_data() {
        let mut decoder = Decoder::new();
        let mut encoded = Encoder::new().encode(&vec![0; CHUNK]).to_owned();
        assert!(decoder.decode(&encoded, CHUNK - 1).is_err());
        encoded.push(42);
        assert!(decoder.decode(&encoded, CHUNK).is_err());
        assert!(decoder.decode(&[], 1).is_err());
        assert!(decoder.decode(&[13, 14], 1).is_err());
    }
}
