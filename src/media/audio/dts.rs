//! DTS through `oxideav-dts`: the core of a frame, which every DTS stream (DTS-HD High
//! Resolution and Master Audio too) carries for players without the extensions. The decoder
//! puts the channels in coded order (`AMODE`: C L R Ls Rs for 5.1) with the LFE last.
use super::layout::Speaker::{self, *};
use super::{AudioDecoder, Block, layout, oxide};
use crate::media::demux::Track;
use anyhow::Result;

pub struct Dts {
    decoder: Box<dyn oxideav_core::Decoder>,
    decoded: Vec<oxide::Decoded>,
}

pub fn open(track: &Track) -> Result<Box<dyn AudioDecoder>> {
    let decoder = oxideav_dts::make_decoder(&oxide::parameters("dts", track.sample_rate)).map_err(|error| anyhow::anyhow!("{error}"))?;
    Ok(Box::new(Dts { decoder, decoded: Vec::new() }))
}

impl AudioDecoder for Dts {
    fn name(&self) -> &'static str {
        "oxideav-dts"
    }

    fn decode(&mut self, frame: &[u8], out: &mut Vec<Block>) -> Result<()> {
        // The core alone (of the 16-bit big-endian frames containers carry): the extension
        // substreams after it are not decoded.
        let header = oxideav_dts::parse_frame_header(frame).ok();
        let core = match &header {
            Some(header) if header.sync_word_encoding == oxideav_dts::SyncWordEncoding::RawBigEndian => frame.get(..usize::from(header.frame_size_bytes)).unwrap_or(frame),
            _ => frame,
        };
        oxide::decode(&mut *self.decoder, core, 48_000, oxideav_core::SampleFormat::S32P, &mut self.decoded)?;
        for decoded in self.decoded.drain(..) {
            let layout = header.as_ref().map_or_else(|| layout::wave(decoded.channels), |header| speakers(header.amode, decoded.channels));
            out.push(Block { rate: decoded.rate, layout, samples: decoded.samples });
        }
        Ok(())
    }
}

/// The speakers of a channel arrangement (`AMODE`, ETSI TS 102 114 Table 5-4) and an LFE
/// after them when the frame has one more channel.
fn speakers(amode: u8, channels: usize) -> Vec<Speaker> {
    let mut speakers = match amode {
        0 => vec![Center],
        1..=4 => vec![FrontLeft, FrontRight],
        5 => vec![Center, FrontLeft, FrontRight],
        6 => vec![FrontLeft, FrontRight, BackCenter],
        7 => vec![Center, FrontLeft, FrontRight, BackCenter],
        8 => vec![FrontLeft, FrontRight, SideLeft, SideRight],
        9 => vec![Center, FrontLeft, FrontRight, SideLeft, SideRight],
        _ => return layout::wave(channels),
    };
    if channels == speakers.len() + 1 {
        speakers.push(Lfe);
    }
    if channels == speakers.len() { speakers } else { layout::wave(channels) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn places_the_channels_of_every_arrangement() {
        assert_eq!(speakers(9, 6), vec![Center, FrontLeft, FrontRight, SideLeft, SideRight, Lfe]);
        assert_eq!(speakers(2, 2), vec![FrontLeft, FrontRight]);
        assert_eq!(speakers(0, 1), vec![Center]);
        assert_eq!(speakers(9, 3), layout::wave(3));
        assert_eq!(speakers(13, 8), layout::wave(8));
    }
}
