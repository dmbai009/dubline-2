//! Symphonia's decoders (AAC-LC, MP3, MP1/MP2, Vorbis, FLAC, ALAC and, through
//! `symphonia-opus`, Opus), fed with the packets of the in-app demuxers.
use super::{AudioDecoder, Block, layout};
use crate::media::demux::{CodecId, Track};
use anyhow::{Context, Result, bail};
use symphonia::core::audio::Channels;
use symphonia::core::codecs::audio::well_known::*;
use symphonia::core::codecs::audio::{AudioCodecId, AudioCodecParameters, AudioDecoderOptions};
use symphonia::core::packet::Packet;
use symphonia::core::units::{Duration, Timestamp};

pub struct Symphonia {
    decoder: Box<dyn symphonia::core::codecs::audio::AudioDecoder>,
    samples: Vec<f32>,
    /// Opus and Vorbis order unplaced channels as Vorbis does (L C R…).
    vorbis_order: bool,
    /// Vorbis: the samples FFmpeg's decoder gives for the first packet (half a short block)
    /// and Symphonia's does not, with the channel count and rate. Encoders count them in
    /// their codec delay.
    vorbis_start: Option<(usize, usize, u32)>,
}

pub fn open(track: &Track) -> Result<Box<dyn AudioDecoder>> {
    let codec = match track.codec {
        CodecId::Aac => CODEC_ID_AAC,
        CodecId::Mp3 => CODEC_ID_MP3,
        CodecId::Mp2 => CODEC_ID_MP2,
        CodecId::Opus => CODEC_ID_OPUS,
        CodecId::Vorbis => CODEC_ID_VORBIS,
        CodecId::Flac => CODEC_ID_FLAC,
        CodecId::Alac => CODEC_ID_ALAC,
        _ => bail!("Symphonia has no decoder for {}", track.codec.tag()),
    };
    Ok(Box::new(Symphonia::new(codec, track)?))
}

impl Symphonia {
    pub fn new(codec: AudioCodecId, track: &Track) -> Result<Self> {
        let mut params = AudioCodecParameters::new();
        params.for_codec(codec);
        if track.sample_rate > 0 {
            params.with_sample_rate(track.sample_rate);
        }
        if track.channels > 0 {
            params.with_channels(Channels::Discrete(track.channels));
        }
        let extra = match track.codec {
            CodecId::Flac => Some(stream_info(&track.private).context("The FLAC track has no stream information")?.to_vec()),
            CodecId::Alac => Some(cookie(&track.private).to_vec()),
            CodecId::Aac | CodecId::Opus | CodecId::Vorbis => Some(track.private.clone()).filter(|private| !private.is_empty()),
            _ => None,
        };
        if let Some(extra) = extra {
            params.with_extra_data(extra.into_boxed_slice());
        }
        let decoder = crate::media::decode::registry().make_audio_decoder(&params, &AudioDecoderOptions::default())?;
        let vorbis_start = if codec == CODEC_ID_VORBIS { vorbis_identification(&track.private) } else { None };
        Ok(Self { decoder, samples: Vec::new(), vorbis_order: codec == CODEC_ID_OPUS || codec == CODEC_ID_VORBIS, vorbis_start })
    }
}

/// The body of the STREAMINFO block in a FLAC header (`fLaC` and metadata blocks, or the
/// blocks alone as MP4 stores them).
fn stream_info(private: &[u8]) -> Option<&[u8]> {
    let mut blocks = private.strip_prefix(b"fLaC").unwrap_or(private);
    while blocks.len() >= 4 {
        let size = usize::from(blocks[1]) << 16 | usize::from(blocks[2]) << 8 | usize::from(blocks[3]);
        let body = blocks.get(4..4 + size)?;
        if blocks[0] & 0x7F == 0 {
            return (size >= 34).then_some(&body[..34]);
        }
        blocks = &blocks[4 + size..];
    }
    None
}

/// From a Vorbis identification header: half the short block, the channels and the rate.
fn vorbis_identification(private: &[u8]) -> Option<(usize, usize, u32)> {
    let at = private.windows(7).position(|window| window == b"\x01vorbis")?;
    let header = private.get(at..at + 30)?;
    let channels = usize::from(header[11]);
    let rate = u32::from_le_bytes(header[12..16].try_into().ok()?);
    let short = 1usize << (header[28] & 0x0F);
    (channels > 0 && rate > 0 && short <= 8192).then_some((short / 2, channels, rate))
}

/// The ALAC magic cookie as Symphonia reads it: 24 bytes, or 48 with a channel layout.
fn cookie(private: &[u8]) -> &[u8] {
    match private.len() {
        24 | 48 => private,
        length if length > 24 => &private[..24],
        _ => private,
    }
}

impl AudioDecoder for Symphonia {
    fn name(&self) -> &'static str {
        "Symphonia"
    }

    fn decode(&mut self, frame: &[u8], out: &mut Vec<Block>) -> Result<()> {
        let packet = Packet::new(0, Timestamp::new(0), Duration::new(0), frame.to_vec());
        let decoded = self.decoder.decode(&packet)?;
        let spec = decoded.spec().clone();
        let channels = spec.channels().count();
        if channels == 0 || spec.rate() == 0 {
            bail!("The audio decoder produced no channels");
        }
        decoded.copy_to_vec_interleaved(&mut self.samples);
        if let Some((frames, channels, rate)) = self.vorbis_start.take()
            && self.samples.is_empty()
        {
            out.push(Block { rate, layout: layout::vorbis(channels), samples: vec![0.0; frames * channels] });
        }
        if self.samples.is_empty() {
            return Ok(());
        }
        let layout = match spec.channels() {
            Channels::Positioned(positions) => layout::from_mask(positions.bits(), channels),
            _ if self.vorbis_order => layout::vorbis(channels),
            _ => layout::wave(channels),
        };
        out.push(Block { rate: spec.rate(), layout, samples: std::mem::take(&mut self.samples) });
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_the_flac_stream_info_and_the_alac_cookie() {
        let mut header = b"fLaC".to_vec();
        header.extend_from_slice(&[0x80, 0, 0, 34]);
        header.extend((0..34).map(|byte| byte as u8));
        assert_eq!(stream_info(&header).map(|body| body[33]), Some(33));
        assert_eq!(stream_info(&header[4..]).map(|body| body.len()), Some(34));
        assert_eq!(stream_info(b"fLaC"), None);
        assert_eq!(cookie(&[0; 30]).len(), 24);
        assert_eq!(cookie(&[0; 48]).len(), 48);
    }

    #[test]
    fn reads_the_vorbis_identification_header() {
        // Version 0, no bitrates, both block sizes as powers of two (the short one low), framing bit.
        let header = |channels: u8, rate: u32, blocks: u8| {
            let mut header = b"\x01vorbis\0\0\0\0".to_vec();
            header.push(channels);
            header.extend(rate.to_le_bytes());
            header.extend([0; 12]);
            header.extend([blocks, 1]);
            header
        };
        let plain = header(2, 44_100, 0xB8);
        assert_eq!(vorbis_identification(&plain), Some((128, 2, 44_100)));
        // Behind the lacing of a Matroska CodecPrivate, with the other headers after it.
        let laced = [&[2, 30, 40][..], &plain, b"\x03vorbis comments"].concat();
        assert_eq!(vorbis_identification(&laced), Some((128, 2, 44_100)));
        for length in 0..plain.len() {
            assert_eq!(vorbis_identification(&plain[..length]), None, "{length} bytes");
        }
        for absurd in [header(0, 44_100, 0xB8), header(2, 0, 0xB8), header(2, 44_100, 0xFF)] {
            assert_eq!(vorbis_identification(&absurd), None);
        }
        assert_eq!(vorbis_identification(b"\x05vorbis setup header of some length"), None);
    }
}
