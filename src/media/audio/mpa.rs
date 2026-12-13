//! MPEG audio. Containers often do not say which layer a stream uses (transport streams name
//! them all "MPEG audio", MP4 files store MP2 as MP3), so every frame header decides: layers
//! I and II go to `filmcraft-mpa` (Symphonia refuses some of their bit rates), layer III to
//! Symphonia.
use super::framing::mpa_header;
use super::{AudioDecoder, Block, layout};
use crate::media::demux::Track;
use anyhow::{Result, bail};

pub struct Mpa {
    track: Track,
    #[cfg(feature = "sw-mpa")]
    low: Option<filmcraft_mpa::Decoder>,
    #[cfg(feature = "sw-symphonia")]
    symphonia: Option<(u8, super::symphonia::Symphonia)>,
}

pub fn open(track: &Track) -> Result<Box<dyn AudioDecoder>> {
    Ok(Box::new(Mpa {
        track: track.clone(),
        #[cfg(feature = "sw-mpa")]
        low: None,
        #[cfg(feature = "sw-symphonia")]
        symphonia: None,
    }))
}

impl AudioDecoder for Mpa {
    fn name(&self) -> &'static str {
        "MPEG audio"
    }

    fn decode(&mut self, frame: &[u8], out: &mut Vec<Block>) -> Result<()> {
        let Some(header) = mpa_header(frame) else { bail!("Not an MPEG audio frame") };
        #[cfg(feature = "sw-mpa")]
        if header.layer < 3 {
            let decoded = self.low.get_or_insert_with(filmcraft_mpa::Decoder::new).decode(frame)?;
            let planes: Vec<&[f32]> = decoded.channels.iter().map(Vec::as_slice).collect();
            out.push(Block::from_planes(decoded.header.sample_rate, layout::wave(planes.len()), &planes));
            return Ok(());
        }
        #[cfg(feature = "sw-symphonia")]
        {
            use symphonia::core::codecs::audio::well_known::{CODEC_ID_MP1, CODEC_ID_MP2, CODEC_ID_MP3};
            if self.symphonia.as_ref().is_none_or(|(layer, _)| *layer != header.layer) {
                let codec = [CODEC_ID_MP1, CODEC_ID_MP2, CODEC_ID_MP3][usize::from(header.layer - 1)];
                let track = Track { sample_rate: header.rate, channels: header.channels as u16, ..self.track.clone() };
                self.symphonia = Some((header.layer, super::symphonia::Symphonia::new(codec, &track)?));
            }
            if let Some((_, decoder)) = &mut self.symphonia {
                return decoder.decode(frame, out);
            }
        }
        bail!("No decoder for MPEG audio layer {}", header.layer)
    }
}
