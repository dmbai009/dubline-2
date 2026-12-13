//! AAC through `syom`: every channel configuration (5.1 and 7.1 too) and HE-AAC v1 and v2,
//! whose SBR layer doubles the sample rate and whose parametric stereo makes stereo of a
//! mono core.
use super::layout::Speaker::{self, *};
use super::{AudioDecoder, Block, layout};
use crate::media::demux::Track;
use anyhow::{Result, anyhow, ensure};
use syom::{Channel, DecodeOptions, Decoder};

pub struct Syom {
    decoder: Decoder,
    config: Vec<u8>,
}

pub fn open(track: &Track) -> Result<Box<dyn AudioDecoder>> {
    ensure!(!track.private.is_empty(), "The AAC track has no configuration");
    let decoder = Decoder::from_asc(&track.private, DecodeOptions::unbounded()).map_err(|error| anyhow!("{error}"))?;
    Ok(Box::new(Syom { decoder, config: track.private.clone() }))
}

impl AudioDecoder for Syom {
    fn name(&self) -> &'static str {
        "syom"
    }

    fn decode(&mut self, frame: &[u8], out: &mut Vec<Block>) -> Result<()> {
        if self.decoder.is_failed() {
            // A damaged frame stops the decoder until it starts over.
            self.decoder.reset();
            self.decoder.set_asc(&self.config).map_err(|error| anyhow!("{error}"))?;
        }
        self.decoder
            .decode_au(frame, |decoded| {
                let labels: Vec<Speaker> = decoded.meta.labels().map(speaker).collect();
                // Two planes are left and right, also when parametric stereo made them of a
                // mono core (which the labels still call centre and other).
                let layout = if labels.len() == decoded.planar.len() && decoded.planar.len() != 2 { labels } else { layout::wave(decoded.planar.len()) };
                out.push(Block::from_planes(decoded.sample_rate, layout, decoded.planar));
                Ok(())
            })
            .map_err(|error| anyhow!("{error}"))
    }
}

fn speaker(channel: Channel) -> Speaker {
    match channel {
        Channel::FrontLeft => FrontLeft,
        Channel::FrontRight => FrontRight,
        Channel::FrontCenter => Center,
        Channel::Lfe => Lfe,
        Channel::BackLeft => BackLeft,
        Channel::BackRight => BackRight,
        Channel::BackCenter => BackCenter,
        Channel::SideLeft => SideLeft,
        Channel::SideRight => SideRight,
        _ => Unknown,
    }
}
