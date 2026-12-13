//! AC-3 and E-AC-3 through `oxideav-ac3`. The decoder puts the channels of a stream in WAVE
//! order, and those a dependent substream adds after the others in coded order; the frame
//! headers tell which speaker each one is for.
use super::layout::Speaker::{self, *};
use super::{AudioDecoder, Bits, Block, layout, oxide};
use crate::media::demux::{CodecId, Track};
use anyhow::Result;

pub struct Ac3 {
    decoder: Box<dyn oxideav_core::Decoder>,
    decoded: Vec<oxide::Decoded>,
}

pub fn open(track: &Track) -> Result<Box<dyn AudioDecoder>> {
    let codec = if track.codec == CodecId::Eac3 { "eac3" } else { "ac3" };
    let params = oxide::parameters(codec, track.sample_rate);
    let decoder = if codec == "eac3" { oxideav_ac3::decoder::make_eac3_decoder(&params) } else { oxideav_ac3::decoder::make_decoder(&params) }
        .map_err(|error| anyhow::anyhow!("{error}"))?;
    Ok(Box::new(Ac3 { decoder, decoded: Vec::new() }))
}

impl AudioDecoder for Ac3 {
    fn name(&self) -> &'static str {
        "oxideav-ac3"
    }

    fn decode(&mut self, frame: &[u8], out: &mut Vec<Block>) -> Result<()> {
        oxide::decode(&mut *self.decoder, frame, 48_000, oxideav_core::SampleFormat::F32, &mut self.decoded)?;
        let program = Program::read(frame);
        for decoded in self.decoded.drain(..) {
            let layout = program.as_ref().and_then(|program| program.layout(decoded.channels)).unwrap_or_else(|| layout::wave(decoded.channels));
            out.push(Block { rate: decoded.rate, layout, samples: decoded.samples });
        }
        Ok(())
    }
}

/// The channels of the first program of a packet.
#[derive(Clone, Debug, PartialEq)]
struct Program {
    acmod: u8,
    lfe: bool,
    /// Speakers the dependent substreams add, in coded order.
    extensions: Vec<Speaker>,
}

impl Program {
    fn read(data: &[u8]) -> Option<Self> {
        let first = Header::read(data)?;
        let mut program = Program { acmod: first.acmod, lfe: first.lfe, extensions: Vec::new() };
        let own = program.coded();
        let mut at = first.size;
        while let Some(header) = data.get(at..).and_then(Header::read) {
            if !header.dependent {
                break;
            }
            let speakers = match header.chanmap {
                Some(map) => chanmap(map),
                None => Program { acmod: header.acmod, lfe: header.lfe, extensions: Vec::new() }.coded(),
            };
            program.extensions.extend(speakers.into_iter().filter(|speaker| !own.contains(speaker)));
            at += header.size;
        }
        Some(program)
    }

    /// The speakers in coded order: the full-band channels, then the LFE.
    fn coded(&self) -> Vec<Speaker> {
        let mut speakers = match self.acmod {
            0 | 2 => vec![FrontLeft, FrontRight],
            1 => vec![Center],
            3 => vec![FrontLeft, Center, FrontRight],
            4 => vec![FrontLeft, FrontRight, BackCenter],
            5 => vec![FrontLeft, Center, FrontRight, BackCenter],
            6 => vec![FrontLeft, FrontRight, SideLeft, SideRight],
            _ => vec![FrontLeft, Center, FrontRight, SideLeft, SideRight],
        };
        if self.lfe {
            speakers.push(Lfe);
        }
        speakers
    }

    /// The speakers of a decoded frame of `channels`.
    fn layout(&self, channels: usize) -> Option<Vec<Speaker>> {
        let coded = self.coded();
        if channels == coded.len() {
            // WAVE order: the centre after the front pair, the LFE before the surrounds of 3/2.
            let mut wave: Vec<Speaker> = coded.iter().copied().filter(|speaker| *speaker != Center && *speaker != Lfe).collect();
            let front = wave.iter().take_while(|speaker| matches!(speaker, FrontLeft | FrontRight)).count();
            if coded.contains(&Center) {
                wave.insert(front, Center);
            }
            if self.lfe {
                let at = if self.acmod == 7 { front + 1 } else { wave.len() };
                wave.insert(at, Lfe);
            }
            return Some(wave);
        }
        let mut extended = coded;
        extended.extend(&self.extensions);
        (extended.len() == channels).then_some(extended)
    }
}

/// The fields of a syncframe header that place its channels.
struct Header {
    size: usize,
    acmod: u8,
    lfe: bool,
    dependent: bool,
    chanmap: Option<u16>,
}

impl Header {
    fn read(data: &[u8]) -> Option<Self> {
        let frame = super::framing::ac3(data)?;
        let mut bits = Bits { data, at: 0 };
        let bsid = data[5] >> 3;
        if bsid <= 10 {
            bits.at = 40 + 5 + 3;
            let acmod = bits.read(3)? as u8;
            if acmod & 1 != 0 && acmod != 1 {
                bits.read(2)?;
            }
            if acmod & 4 != 0 {
                bits.read(2)?;
            }
            if acmod == 2 {
                bits.read(2)?;
            }
            let lfe = bits.read(1)? == 1;
            return Some(Header { size: frame.size, acmod, lfe, dependent: false, chanmap: None });
        }
        bits.at = 16;
        let strmtyp = bits.read(2)?;
        // After the frame size: fscod and numblkscod (or fscod2).
        bits.at = 36;
        let acmod = bits.read(3)? as u8;
        let lfe = bits.read(1)? == 1;
        bits.read(5 + 5)?;
        if bits.read(1)? == 1 {
            bits.read(8)?;
        }
        if acmod == 0 {
            bits.read(5)?;
            if bits.read(1)? == 1 {
                bits.read(8)?;
            }
        }
        let chanmap = if strmtyp == 1 && bits.read(1)? == 1 { Some(bits.read(16)? as u16) } else { None };
        Some(Header { size: frame.size, acmod, lfe, dependent: strmtyp == 1, chanmap })
    }
}

/// The speakers of an E-AC-3 channel map (A/52 Table E2.5), most significant bit first.
fn chanmap(map: u16) -> Vec<Speaker> {
    const LOCATIONS: [&[Speaker]; 16] = [
        &[FrontLeft],
        &[Center],
        &[FrontRight],
        &[SideLeft],
        &[SideRight],
        &[OtherLeft, OtherRight],
        &[BackLeft, BackRight],
        &[BackCenter],
        &[OtherCenter],
        &[OtherLeft, OtherRight],
        &[OtherLeft, OtherRight],
        &[OtherLeft, OtherRight],
        &[OtherCenter],
        &[OtherLeft, OtherRight],
        &[Lfe],
        &[Lfe],
    ];
    (0..16).filter(|bit| map & (0x8000 >> bit) != 0).flat_map(|bit| LOCATIONS[bit].iter().copied()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn places_the_channels_of_every_mode() {
        let program = |acmod, lfe| Program { acmod, lfe, extensions: Vec::new() };
        assert_eq!(program(7, true).layout(6), Some(vec![FrontLeft, FrontRight, Center, Lfe, SideLeft, SideRight]));
        assert_eq!(program(7, false).layout(5), Some(vec![FrontLeft, FrontRight, Center, SideLeft, SideRight]));
        assert_eq!(program(2, true).layout(3), Some(vec![FrontLeft, FrontRight, Lfe]));
        assert_eq!(program(5, false).layout(4), Some(vec![FrontLeft, FrontRight, Center, BackCenter]));
        assert_eq!(program(1, false).layout(1), Some(vec![Center]));
        // 7.1 as 5.1 and a dependent substream with the back pair: coded order.
        let seven = Program { acmod: 7, lfe: true, extensions: chanmap(0x0200) };
        assert_eq!(seven.layout(8), Some(vec![FrontLeft, Center, FrontRight, SideLeft, SideRight, Lfe, BackLeft, BackRight]));
        assert_eq!(seven.layout(7), None);
    }
}
