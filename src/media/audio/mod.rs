//! The in-app audio engine: the packets of [`crate::media::demux`], decoded by pure-Rust
//! decoders, each behind a Cargo feature (`sw-symphonia`, `sw-aac`, `sw-ac3`, `sw-dts`,
//! `sw-truehd`, `sw-mpa`), and placed on the file's timeline sample for sample.
//!
//! Every decoder runs on a thread of its own (see [`engine`]): a decoder that panics is
//! replaced by the next one that knows the codec, one that hangs is given up.
// A build without some decoders leaves helpers unused.
#![cfg_attr(
    not(all(feature = "sw-symphonia", feature = "sw-aac", feature = "sw-ac3", feature = "sw-dts", feature = "sw-truehd", feature = "sw-mpa")),
    allow(dead_code, unused_imports, unused_variables, unreachable_code)
)]
use crate::media::demux::{CodecId, Track};
use anyhow::Result;

mod engine;
mod framing;
pub mod layout;
mod pcm;

#[cfg(feature = "sw-ac3")]
mod ac3;
#[cfg(feature = "sw-dts")]
mod dts;
mod mpa;
#[cfg(any(feature = "sw-ac3", feature = "sw-dts"))]
mod oxide;
#[cfg(feature = "sw-symphonia")]
mod symphonia;
#[cfg(feature = "sw-aac")]
mod syom;
#[cfg(feature = "sw-truehd")]
mod truehd;

pub use engine::{Engine, decode_native};
pub use layout::{Mix, Speaker};

/// Decoded audio: interleaved samples, one for every channel of `layout` in each frame.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Block {
    pub rate: u32,
    pub layout: Vec<Speaker>,
    pub samples: Vec<f32>,
}

impl Block {
    pub fn frames(&self) -> usize {
        self.samples.len() / self.layout.len().max(1)
    }

    /// A block from planes of equal length.
    pub fn from_planes(rate: u32, layout: Vec<Speaker>, planes: &[&[f32]]) -> Self {
        let frames = planes.iter().map(|plane| plane.len()).min().unwrap_or(0);
        let mut samples = Vec::with_capacity(frames * planes.len());
        for frame in 0..frames {
            samples.extend(planes.iter().map(|plane| plane[frame]));
        }
        Self { rate, layout, samples }
    }
}

/// An audio decoder fed with whole frames.
pub trait AudioDecoder: Send {
    fn name(&self) -> &'static str;
    /// Decodes one frame (or the few a container packet holds), appending what it gives to
    /// `out`.
    fn decode(&mut self, frame: &[u8], out: &mut Vec<Block>) -> Result<()>;
    /// What is left in the decoder at the end of the stream.
    fn flush(&mut self, _out: &mut Vec<Block>) -> Result<()> {
        Ok(())
    }
}

/// A way to open a decoder for a track.
#[derive(Clone, Copy)]
pub struct Factory {
    pub name: &'static str,
    pub open: fn(&Track) -> Result<Box<dyn AudioDecoder>>,
}

impl std::fmt::Debug for Factory {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.name)
    }
}

/// The decoders of this build that know the codec of `track`, the preferred one first.
pub fn factories(track: &Track) -> Vec<Factory> {
    let mut found = Vec::new();
    #[cfg(feature = "sw-symphonia")]
    let symphonia = Factory { name: "Symphonia", open: symphonia::open };
    match &track.codec {
        CodecId::Aac => {
            #[cfg(feature = "sw-aac")]
            let syom = Factory { name: "syom", open: syom::open };
            // Symphonia decodes AAC-LC in mono and stereo; syom also 5.1 and the SBR and
            // parametric stereo layers of HE-AAC, which a low sample rate may carry unsaid.
            let plain = aac_config(&track.private).is_some_and(|config| config.object == 2 && (1..=2).contains(&config.channels) && config.rate > 24_000);
            if plain {
                #[cfg(feature = "sw-symphonia")]
                found.push(symphonia);
                #[cfg(feature = "sw-aac")]
                found.push(syom);
            } else {
                #[cfg(feature = "sw-aac")]
                found.push(syom);
                #[cfg(feature = "sw-symphonia")]
                found.push(symphonia);
            }
        }
        // The layer is in every frame: layers I and II, then III.
        CodecId::Mp2 | CodecId::Mp3 => {
            if cfg!(any(feature = "sw-mpa", feature = "sw-symphonia")) {
                found.push(Factory { name: "MPEG audio", open: mpa::open });
            }
        }
        CodecId::Opus | CodecId::Vorbis | CodecId::Flac | CodecId::Alac => {
            #[cfg(feature = "sw-symphonia")]
            found.push(symphonia);
        }
        CodecId::Ac3 | CodecId::Eac3 => {
            #[cfg(feature = "sw-ac3")]
            found.push(Factory { name: "oxideav-ac3", open: ac3::open });
        }
        CodecId::Dts => {
            #[cfg(feature = "sw-dts")]
            found.push(Factory { name: "oxideav-dts", open: dts::open });
        }
        CodecId::TrueHd => {
            #[cfg(feature = "sw-truehd")]
            found.push(Factory { name: "truehd", open: truehd::open });
        }
        CodecId::Pcm if track.pcm.is_some() => found.push(Factory { name: "PCM", open: pcm::open }),
        _ => {}
    }
    found
}

/// Whether this build has a decoder for the codec of `track`.
pub fn has_decoder(track: &Track) -> bool {
    !factories(track).is_empty()
}

/// What an AudioSpecificConfig says.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AacConfig {
    /// Audio object type: 2 for AAC-LC, 5 for SBR, 29 for parametric stereo.
    pub object: u8,
    pub rate: u32,
    pub channels: u8,
}

/// Reads the start of an AudioSpecificConfig (ISO/IEC 14496-3 §1.6.2.1).
pub fn aac_config(asc: &[u8]) -> Option<AacConfig> {
    let mut bits = Bits { data: asc, at: 0 };
    let object = |bits: &mut Bits| -> Option<u8> {
        let object = bits.read(5)? as u8;
        Some(if object == 31 { 32 + bits.read(6)? as u8 } else { object })
    };
    let rate = |bits: &mut Bits| -> Option<u32> {
        const RATES: [u32; 13] = [96_000, 88_200, 64_000, 48_000, 44_100, 32_000, 24_000, 22_050, 16_000, 12_000, 11_025, 8_000, 7_350];
        match bits.read(4)? {
            15 => bits.read(24),
            index => RATES.get(index as usize).copied(),
        }
    };
    let first = object(&mut bits)?;
    let core = rate(&mut bits)?;
    let channels = bits.read(4)? as u8;
    Some(AacConfig { object: first, rate: core, channels })
}

struct Bits<'a> {
    data: &'a [u8],
    at: usize,
}

impl Bits<'_> {
    fn read(&mut self, count: usize) -> Option<u32> {
        let mut value = 0u32;
        for _ in 0..count {
            let byte = *self.data.get(self.at / 8)?;
            value = value << 1 | u32::from(byte >> (7 - self.at % 8) & 1);
            self.at += 1;
        }
        Some(value)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_aac_configurations() {
        assert_eq!(aac_config(&[0x11, 0x90]), Some(AacConfig { object: 2, rate: 48_000, channels: 2 }));
        // HE-AAC v2 signalled explicitly: parametric stereo, 24 kHz core, mono.
        assert_eq!(aac_config(&[0xEB, 0x09, 0x88, 0x00]).map(|config| (config.object, config.channels)), Some((29, 1)));
        assert_eq!(aac_config(&[]), None);
    }

    #[test]
    fn knows_which_decoders_a_codec_has() {
        let track = |codec: CodecId, private: &[u8]| Track { codec, private: private.to_vec(), ..Track::default() };
        let names = |track: &Track| factories(track).iter().map(|factory| factory.name).collect::<Vec<_>>();
        if cfg!(all(feature = "sw-symphonia", feature = "sw-aac")) {
            assert_eq!(names(&track(CodecId::Aac, &[0x11, 0x90])), ["Symphonia", "syom"]);
            // 5.1 and a 24 kHz core (maybe HE-AAC) go to syom first.
            assert_eq!(names(&track(CodecId::Aac, &[0x11, 0xB0])), ["syom", "Symphonia"]);
            assert_eq!(names(&track(CodecId::Aac, &[0x13, 0x10])), ["syom", "Symphonia"]);
        }
        assert_eq!(has_decoder(&track(CodecId::Ac3, &[])), cfg!(feature = "sw-ac3"));
        assert_eq!(has_decoder(&track(CodecId::TrueHd, &[])), cfg!(feature = "sw-truehd"));
        assert!(!has_decoder(&track(CodecId::Pcm, &[])));
        assert!(!has_decoder(&track(CodecId::Other("A_REAL/COOK".into()), &[])));
    }
}
