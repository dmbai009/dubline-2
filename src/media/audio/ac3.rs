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

    /// Bits written most significant first; zeros up to `size` bytes after them.
    fn frame(fields: &[(u32, usize)], size: usize) -> Vec<u8> {
        let bits: Vec<u8> = fields.iter().flat_map(|(value, count)| (0..*count).rev().map(move |bit| (value >> bit & 1) as u8)).collect();
        let mut bytes: Vec<u8> = bits.chunks(8).map(|byte| byte.iter().enumerate().fold(0, |sum, (at, bit)| sum | bit << (7 - at))).collect();
        bytes.resize(size, 0);
        bytes
    }

    /// An AC-3 syncframe of 128 bytes (A/52 §5.3): sync, CRC, 48 kHz at 32 kbps, bsid 8.
    fn plain(acmod: u32, lfe: u32) -> Vec<u8> {
        let mut fields = vec![(0x0B77, 16), (0, 16), (0, 2), (0, 6), (8, 5), (0, 3), (acmod, 3)];
        // Mix levels stand before the LFE flag; ones, so that a shifted read shows.
        if acmod & 1 != 0 && acmod != 1 {
            fields.push((3 * (1 - lfe), 2));
        }
        if acmod & 4 != 0 {
            fields.push((3 * (1 - lfe), 2));
        }
        if acmod == 2 {
            fields.push((3 * (1 - lfe), 2));
        }
        fields.extend([(lfe, 1), (31 * (1 - lfe), 5)]);
        frame(&fields, 128)
    }

    /// An E-AC-3 syncframe (A/52 Annex E): stream type, size, layout, optional compression
    /// word and channel map.
    fn enhanced(size: usize, acmod: u32, lfe: u32, compression: bool, map: Option<u32>) -> Vec<u8> {
        let mut fields = vec![(0x0B77, 16), (u32::from(map.is_some()), 2), (0, 3), (size as u32 / 2 - 1, 11), (0, 2), (3, 2), (acmod, 3), (lfe, 1), (16, 5), (27, 5)];
        for _ in 0..if acmod == 0 { 2 } else { 1 } {
            fields.push((u32::from(compression), 1));
            if compression {
                fields.push((0xA5, 8));
            }
            fields.push((27, 5));
        }
        fields.pop();
        if let Some(map) = map {
            fields.extend([(u32::from(map != 0), 1), (map, 16)]);
        }
        frame(&fields, size)
    }

    #[test]
    fn reads_the_channel_mode_and_the_lfe_from_the_headers() {
        for acmod in 0..8 {
            for lfe in 0..2 {
                let expected = Program { acmod: acmod as u8, lfe: lfe == 1, extensions: Vec::new() };
                assert_eq!(Program::read(&plain(acmod, lfe)), Some(expected.clone()), "AC-3 mode {acmod} LFE {lfe}");
                for compression in [false, true] {
                    assert_eq!(Program::read(&enhanced(64, acmod, lfe, compression, None)), Some(expected.clone()), "E-AC-3 mode {acmod} LFE {lfe}");
                }
            }
        }
    }

    #[test]
    fn a_dependent_frame_adds_the_speakers_of_its_channel_map() {
        let seven = vec![FrontLeft, Center, FrontRight, SideLeft, SideRight, Lfe, BackLeft, BackRight];
        for compression in [false, true] {
            // The back pair alone, and with the side pair the first frame already has.
            for (acmod, map) in [(2, 0x0200), (6, 0x1A00)] {
                let packet = [enhanced(64, 7, 1, false, None), enhanced(32, acmod, 0, compression, Some(map))].concat();
                assert_eq!(Program::read(&packet).and_then(|program| program.layout(8)), Some(seven.clone()), "map {map:04x}");
                // An extension cut off with its packet is left out.
                for length in 64..64 + 8 {
                    assert_eq!(Program::read(&packet[..length]).map(|program| program.extensions), Some(Vec::new()), "{length} bytes");
                }
            }
        }
        // The next program of a packet is not an extension.
        let two = [enhanced(64, 2, 0, false, None), enhanced(64, 7, 1, false, None)].concat();
        assert_eq!(Program::read(&two), Some(Program { acmod: 2, lfe: false, extensions: Vec::new() }));
    }

    #[test]
    fn truncated_headers_are_no_program() {
        for whole in [plain(7, 1), enhanced(64, 7, 1, true, None)] {
            assert!((0..8).all(|length| Program::read(&whole[..length]).is_none()));
            // Whatever is cut later, reading does not panic.
            (8..whole.len()).for_each(|length| drop(Program::read(&whole[..length])));
        }
        assert_eq!(Program::read(&[0; 64]), None);
    }

    #[test]
    fn reads_the_headers_of_real_files() -> Result<()> {
        use crate::media::demux::{self, TrackKind};
        for (name, acmod, lfe) in [("ac3_51.mkv", 7, true), ("eac3_51.mp4", 7, true)] {
            let mut demuxer = demux::open(&std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/media").join(name))?;
            let track = demuxer.tracks().iter().position(|track| track.kind == TrackKind::Audio).expect("audio");
            demuxer.select(&[track]);
            let packet = demuxer.read()?.expect("a packet");
            assert_eq!(Program::read(&packet.data), Some(Program { acmod, lfe, extensions: Vec::new() }), "{name}");
        }
        Ok(())
    }
}
