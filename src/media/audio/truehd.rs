//! Dolby TrueHD through `truehd`. A stream carries several presentations of the same mix
//! (stereo, 5.1, 7.1 and, with Atmos, 16 channels with objects); the largest one up to 7.1 is
//! decoded. Atmos objects are not rendered: the 7.1 presentation is the mix Dolby made of
//! them for speakers.
use super::layout::Speaker::{self, *};
use super::{AudioDecoder, Block};
use crate::media::demux::Track;
use anyhow::{Result, bail};
use truehd::process::decode::{DecodedAccessUnit, Decoder};
use truehd::process::extract::Extractor;
use truehd::process::parse::Parser;
use truehd::structs::channel::ChannelLabel;

/// The 7.1 presentation, or the largest below it the stream has.
const PRESENTATION: usize = 2;

pub struct TrueHd {
    extractor: Extractor,
    parser: Parser,
    decoder: Decoder,
    decoded: DecodedAccessUnit,
}

pub fn open(_: &Track) -> Result<Box<dyn AudioDecoder>> {
    Ok(Box::new(TrueHd { extractor: Extractor::default(), parser: Parser::default(), decoder: Decoder::default(), decoded: DecodedAccessUnit::default() }))
}

impl AudioDecoder for TrueHd {
    fn name(&self) -> &'static str {
        "truehd"
    }

    fn decode(&mut self, frame: &[u8], out: &mut Vec<Block>) -> Result<()> {
        self.extractor.push_bytes(frame);
        let (mut decoded, mut failed) = (0, None);
        // Every access unit the bytes complete; a bounded loop, whatever the extractor does.
        for _ in 0..4096 {
            let unit = match self.extractor.next() {
                Some(Ok(unit)) => unit,
                Some(Err(truehd::utils::errors::ExtractError::InsufficientData)) | None => break,
                Some(Err(error)) => {
                    failed = Some(error.to_string());
                    continue;
                }
            };
            let result = self.parser.parse(&unit).and_then(|access_unit| self.decoder.decode_presentation_into(&access_unit, PRESENTATION, &mut self.decoded));
            if let Err(error) = result {
                // Decoding starts again at the next major sync.
                self.parser.reset_for_next_major_sync();
                self.decoder.reset_for_next_major_sync();
                failed = Some(error.to_string());
                continue;
            }
            let unit = &self.decoded;
            if unit.is_duplicate || unit.channel_count == 0 || unit.sampling_frequency == 0 {
                continue;
            }
            let channels = unit.channel_count.min(16);
            let layout: Vec<Speaker> = (0..channels).map(|channel| unit.channel_labels.get(channel).map_or(Unknown, speaker)).collect();
            let mut samples = vec![0.0f32; (unit.gap_before + unit.sample_length) * channels];
            for (frame, row) in samples[unit.gap_before * channels..].chunks_exact_mut(channels).zip(&unit.pcm_data[..unit.sample_length.min(unit.pcm_data.len())]) {
                for (value, raw) in frame.iter_mut().zip(row) {
                    *value = *raw as f32 / 8_388_608.0;
                }
            }
            out.push(Block { rate: unit.sampling_frequency, layout, samples });
            decoded += 1;
        }
        match failed {
            Some(error) if decoded == 0 => bail!("{error}"),
            _ => Ok(()),
        }
    }
}

fn speaker(label: &ChannelLabel) -> Speaker {
    match label {
        ChannelLabel::L => FrontLeft,
        ChannelLabel::R => FrontRight,
        ChannelLabel::C => Center,
        ChannelLabel::LFE | ChannelLabel::LFE2 => Lfe,
        ChannelLabel::Ls => SideLeft,
        ChannelLabel::Rs => SideRight,
        ChannelLabel::Lb => BackLeft,
        ChannelLabel::Rb => BackRight,
        ChannelLabel::Cb => BackCenter,
        ChannelLabel::Tfl | ChannelLabel::Tsl | ChannelLabel::Tbl | ChannelLabel::Lsc | ChannelLabel::Lsd | ChannelLabel::Lw => OtherLeft,
        ChannelLabel::Tfr | ChannelLabel::Tsr | ChannelLabel::Tbr | ChannelLabel::Rsc | ChannelLabel::Rsd | ChannelLabel::Rw => OtherRight,
        ChannelLabel::Tc | ChannelLabel::Tfc => OtherCenter,
    }
}
