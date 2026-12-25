//! Cuts the audio of AVI and MPEG streams into whole frames. Those containers carry bytes:
//! a transport stream packet holds several frames, an AVI chunk may end inside one. Matroska
//! and MP4 store one frame per packet already.
use crate::media::demux::{CodecId, Container, Track};
use std::collections::VecDeque;
use std::ops::Range;

/// How the frames of a stream are found.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    /// Every packet is one frame.
    Whole,
    /// AAC with ADTS headers, handed on without them.
    Adts,
    /// MPEG audio layers I, II and III.
    Mpa,
    /// AC-3 and E-AC-3: an independent frame with the dependent frames after it.
    Ac3,
    /// DTS: a core frame with the extension substreams after it.
    Dts,
}

/// One frame and the presentation time of the packet it starts in, when it is the first
/// frame starting there.
pub struct Frame {
    pub data: Vec<u8>,
    pub pts: Option<f64>,
    /// Which bytes of the track it is, headers included.
    pub bytes: Range<u64>,
}

/// Gives up looking for frames in this many bytes that never sync.
const LIMIT: usize = 1 << 20;

pub struct Framer {
    kind: Kind,
    pending: Vec<u8>,
    /// Stream offset of `pending[0]`.
    offset: u64,
    /// Where each packet started in the stream, and its time.
    marks: VecDeque<(u64, f64)>,
    /// The AudioSpecificConfig of the first ADTS header.
    config: Option<Vec<u8>>,
}

impl Framer {
    pub fn new(track: &Track, container: Container) -> Self {
        let bytes = matches!(container, Container::Avi | Container::MpegTs | Container::MpegPs);
        let kind = match &track.codec {
            _ if !bytes => Kind::Whole,
            // AVI stores raw AAC frames when its extradata has the configuration.
            CodecId::Aac if container == Container::Avi && !track.private.is_empty() => Kind::Whole,
            CodecId::Aac => Kind::Adts,
            CodecId::Mp2 | CodecId::Mp3 => Kind::Mpa,
            CodecId::Ac3 | CodecId::Eac3 => Kind::Ac3,
            CodecId::Dts => Kind::Dts,
            _ => Kind::Whole,
        };
        Self { kind, pending: Vec::new(), offset: 0, marks: VecDeque::new(), config: None }
    }

    /// The decoder configuration the stream carries in band (AAC in ADTS), once seen.
    pub fn config(&self) -> Option<&[u8]> {
        self.config.as_deref()
    }

    /// Adds a packet; appends the frames complete so far to `out`.
    pub fn push(&mut self, data: &[u8], pts: f64, out: &mut Vec<Frame>) {
        if self.kind == Kind::Whole {
            let from = self.offset;
            self.offset += data.len() as u64;
            out.push(Frame { data: data.to_vec(), pts: Some(pts), bytes: from..self.offset });
            return;
        }
        self.marks.push_back((self.offset + self.pending.len() as u64, pts));
        self.pending.extend_from_slice(data);
        self.cut(false, out);
    }

    /// Appends the frames left at the end of the stream to `out`.
    pub fn finish(&mut self, out: &mut Vec<Frame>) {
        if self.kind != Kind::Whole {
            self.cut(true, out);
        }
    }

    fn cut(&mut self, end: bool, out: &mut Vec<Frame>) {
        let mut at = 0;
        'frames: loop {
            let Some(skip) = self.sync(&self.pending[at..]) else {
                // Keep the bytes that may start a header.
                at = at.max(self.pending.len().saturating_sub(16));
                break;
            };
            at += skip;
            let rest = &self.pending[at..];
            let Some(mut size) = self.size(rest) else { break };
            if size > rest.len() {
                if end {
                    // A truncated last frame is handed on: the decoder may manage.
                    let data = rest.to_vec();
                    let pts = self.mark(at);
                    let from = self.offset + at as u64;
                    out.push(Frame { bytes: from..from + data.len() as u64, data: self.payload(data), pts });
                    at = self.pending.len();
                }
                break;
            }
            match self.kind {
                // Dependent substreams extend the independent frame before them.
                Kind::Ac3 => loop {
                    let next = &rest[size..];
                    if next.len() < 8 && !end {
                        break 'frames;
                    }
                    match ac3(next) {
                        Some(frame) if frame.dependent && size + frame.size <= rest.len() => size += frame.size,
                        Some(frame) if frame.dependent && !end => break 'frames,
                        _ => break,
                    }
                },
                // Extension substreams follow the core frame up to the next core frame.
                Kind::Dts => match find(&rest[size..], |slice| dts(slice).is_some()) {
                    Some(extension) => size += extension,
                    None if end || rest.len() - size > 1 << 16 => size = rest.len(),
                    None => break,
                },
                _ => {}
            }
            let next = &rest[size..];
            if !end && next.len() < 8 {
                break;
            }
            // A header that another one does not follow was a false sync.
            if next.len() >= 4 && self.sync(next) != Some(0) {
                at += 1;
                continue;
            }
            let data = rest[..size].to_vec();
            let pts = self.mark(at);
            if self.kind == Kind::Adts && self.config.is_none() {
                self.config = adts(&data).map(|header| header.config());
            }
            let from = self.offset + at as u64;
            out.push(Frame { data: self.payload(data), pts, bytes: from..from + size as u64 });
            at += size;
        }
        self.pending.drain(..at);
        self.offset += at as u64;
        if self.pending.len() > LIMIT {
            // Nothing in a megabyte makes a frame: start again with what comes next.
            self.offset += self.pending.len() as u64;
            self.pending.clear();
        }
    }

    /// The time of the packet a frame at `at` (in `pending`) starts in, when it is the first
    /// frame starting there.
    fn mark(&mut self, at: usize) -> Option<f64> {
        let position = self.offset + at as u64;
        let mut pts = None;
        while let Some(&(offset, time)) = self.marks.front() {
            if offset > position {
                break;
            }
            pts = Some(time);
            self.marks.pop_front();
        }
        pts
    }

    fn payload(&self, data: Vec<u8>) -> Vec<u8> {
        match (self.kind, adts(&data)) {
            (Kind::Adts, Some(header)) => data[header.header.min(data.len())..].to_vec(),
            _ => data,
        }
    }

    /// Bytes to skip to the next frame header.
    fn sync(&self, data: &[u8]) -> Option<usize> {
        match self.kind {
            Kind::Whole => Some(0),
            Kind::Adts => find(data, |slice| adts(slice).is_some()),
            Kind::Mpa => find(data, |slice| mpa(slice).is_some()),
            Kind::Ac3 => find(data, |slice| ac3(slice).is_some()),
            Kind::Dts => find(data, |slice| dts(slice).is_some()),
        }
    }

    fn size(&self, data: &[u8]) -> Option<usize> {
        match self.kind {
            Kind::Whole => Some(data.len()),
            Kind::Adts => adts(data).map(|header| header.size),
            Kind::Mpa => mpa(data),
            Kind::Ac3 => ac3(data).map(|frame| frame.size),
            Kind::Dts => dts(data),
        }
    }
}

fn find(data: &[u8], header: impl Fn(&[u8]) -> bool) -> Option<usize> {
    (0..data.len().saturating_sub(3)).find(|&at| header(&data[at..]))
}

/// An ADTS header.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Adts {
    pub size: usize,
    pub header: usize,
    /// Audio object type (2 for AAC-LC).
    pub object: u8,
    pub rate_index: u8,
    pub channels: u8,
}

impl Adts {
    /// The AudioSpecificConfig the header stands for.
    pub fn config(&self) -> Vec<u8> {
        let bits = u16::from(self.object) << 11 | u16::from(self.rate_index) << 7 | u16::from(self.channels) << 3;
        bits.to_be_bytes().to_vec()
    }
}

pub fn adts(data: &[u8]) -> Option<Adts> {
    if data.len() < 7 || data[0] != 0xFF || data[1] & 0xF6 != 0xF0 {
        return None;
    }
    let rate_index = (data[2] >> 2) & 0x0F;
    if rate_index > 12 {
        return None;
    }
    let header = if data[1] & 1 == 0 { 9 } else { 7 };
    let size = (usize::from(data[3] & 3) << 11) | (usize::from(data[4]) << 3) | usize::from(data[5] >> 5);
    (size > header).then_some(Adts { size, header, object: (data[2] >> 6) + 1, rate_index, channels: (data[2] & 1) << 2 | data[3] >> 6 })
}

/// The size of an MPEG audio frame (layer I, II or III) whose header starts `data`.
pub fn mpa(data: &[u8]) -> Option<usize> {
    let header = mpa_header(data)?;
    Some(header.size)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MpaHeader {
    pub layer: u8,
    pub size: usize,
    pub rate: u32,
    pub channels: usize,
}

pub fn mpa_header(data: &[u8]) -> Option<MpaHeader> {
    const BITRATES: [[[u16; 15]; 3]; 2] = [
        // MPEG-1 layers I, II, III.
        [
            [0, 32, 64, 96, 128, 160, 192, 224, 256, 288, 320, 352, 384, 416, 448],
            [0, 32, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320, 384],
            [0, 32, 40, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320],
        ],
        // MPEG-2 and 2.5 layers I, II and III.
        [
            [0, 32, 48, 56, 64, 80, 96, 112, 128, 144, 160, 176, 192, 224, 256],
            [0, 8, 16, 24, 32, 40, 48, 56, 64, 80, 96, 112, 128, 144, 160],
            [0, 8, 16, 24, 32, 40, 48, 56, 64, 80, 96, 112, 128, 144, 160],
        ],
    ];
    if data.len() < 4 || data[0] != 0xFF || data[1] & 0xE0 != 0xE0 {
        return None;
    }
    let version = (data[1] >> 3) & 3; // 0: 2.5, 2: 2, 3: 1
    let layer = match (data[1] >> 1) & 3 {
        3 => 1,
        2 => 2,
        1 => 3,
        _ => return None,
    };
    let bitrate = usize::from((data[2] >> 4) & 0x0F);
    let rate_index = usize::from((data[2] >> 2) & 3);
    if version == 1 || bitrate == 0 || bitrate == 15 || rate_index == 3 {
        return None;
    }
    let rate = [44_100, 48_000, 32_000][rate_index] >> match version {
        3 => 0,
        2 => 1,
        _ => 2,
    };
    let kbps = u32::from(BITRATES[usize::from(version != 3)][usize::from(layer - 1)][bitrate]);
    let padding = usize::from((data[2] >> 1) & 1);
    let size = match layer {
        1 => (12 * kbps as usize * 1000 / rate as usize + padding) * 4,
        3 if version != 3 => 72 * kbps as usize * 1000 / rate as usize + padding,
        _ => 144 * kbps as usize * 1000 / rate as usize + padding,
    };
    let channels = if data[3] >> 6 == 3 { 1 } else { 2 };
    (size > 4).then_some(MpaHeader { layer, size, rate, channels })
}

/// An AC-3 or E-AC-3 syncframe header.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Ac3Frame {
    pub size: usize,
    /// An E-AC-3 dependent substream, which extends the frame before it.
    pub dependent: bool,
}

pub fn ac3(data: &[u8]) -> Option<Ac3Frame> {
    if data.len() < 8 || data[0] != 0x0B || data[1] != 0x77 {
        return None;
    }
    let bsid = data[5] >> 3;
    if bsid <= 10 {
        const SIZES: [[u16; 3]; 19] = [
            [64, 69, 96], [80, 87, 120], [96, 104, 144], [112, 121, 168], [128, 139, 192], [160, 174, 240], [192, 208, 288], [224, 243, 336], [256, 278, 384],
            [320, 348, 480], [384, 417, 576], [448, 487, 672], [512, 557, 768], [640, 696, 960], [768, 835, 1152], [896, 975, 1344], [1024, 1114, 1536],
            [1152, 1253, 1728], [1280, 1393, 1920],
        ];
        let fscod = usize::from(data[4] >> 6);
        let code = usize::from(data[4] & 0x3F);
        if fscod == 3 || code >= 38 {
            return None;
        }
        // Sizes in 16-bit words at 48, 44.1 and 32 kHz; odd codes add a word at 44.1 kHz.
        let words = usize::from(SIZES[code / 2][fscod]) + if fscod == 1 { code & 1 } else { 0 };
        return Some(Ac3Frame { size: words * 2, dependent: false });
    }
    if bsid > 16 {
        return None;
    }
    let strmtyp = data[2] >> 6;
    let size = ((usize::from(data[2] & 7) << 8 | usize::from(data[3])) + 1) * 2;
    (size >= 8 && strmtyp != 3).then_some(Ac3Frame { size, dependent: strmtyp == 1 })
}

/// The size of a DTS core frame (16-bit big-endian, the form containers carry).
pub fn dts(data: &[u8]) -> Option<usize> {
    if data.len() < 10 || data[..4] != [0x7F, 0xFE, 0x80, 0x01] {
        return None;
    }
    // FSIZE: 14 bits from bit 46.
    let bits = u64::from_be_bytes(data[..8].try_into().ok()?);
    let size = ((bits >> 4) & 0x3FFF) as usize + 1;
    (size >= 95).then_some(size)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn track(codec: CodecId) -> Track {
        Track { codec, ..Track::default() }
    }

    /// A 192 kbps 48 kHz AC-3 frame header (768 bytes).
    fn ac3_frame() -> Vec<u8> {
        let mut frame = vec![0u8; 768];
        frame[..6].copy_from_slice(&[0x0B, 0x77, 0, 0, 0x14, 0x40]);
        frame
    }

    #[test]
    fn cuts_frames_across_packets_and_keeps_their_times() {
        assert_eq!(ac3(&ac3_frame()).map(|frame| frame.size), Some(768));
        let mut framer = Framer::new(&track(CodecId::Ac3), Container::MpegTs);
        let stream: Vec<u8> = (0..3).flat_map(|_| ac3_frame()).collect();
        let mut out = Vec::new();
        framer.push(&stream[..1000], 1.0, &mut out);
        assert_eq!(out.len(), 1);
        framer.push(&stream[1000..], 2.0, &mut out);
        framer.finish(&mut out);
        assert_eq!(out.len(), 3);
        // The second frame starts in the first packet, the third is the first in the second.
        assert_eq!(out.iter().map(|frame| frame.pts).collect::<Vec<_>>(), [Some(1.0), None, Some(2.0)]);
        assert!(out.iter().all(|frame| frame.data.len() == 768));
    }

    #[test]
    fn reads_mpeg_audio_and_adts_headers() {
        // MPEG-1 layer III, 128 kbps, 44.1 kHz: 417 bytes.
        assert_eq!(mpa_header(&[0xFF, 0xFB, 0x90, 0x00]).map(|header| (header.layer, header.size)), Some((3, 417)));
        // MPEG-1 layer II, 192 kbps, 48 kHz, mono.
        assert_eq!(mpa_header(&[0xFF, 0xFD, 0xA4, 0xC0]).map(|header| (header.layer, header.size, header.channels)), Some((2, 576, 1)));
        assert!(mpa_header(&[0xFF, 0xFB, 0xF0, 0x00]).is_none());
        // AAC-LC, 48 kHz, stereo, 20 bytes.
        let header = adts(&[0xFF, 0xF1, 0x4C, 0x80, 0x02, 0x9F, 0xFC]).unwrap();
        assert_eq!((header.size, header.header, header.object, header.channels), (20, 7, 2, 2));
        assert_eq!(header.config(), [0x11, 0x90]);
    }

    /// An ADTS frame (AAC-LC, 48 kHz, stereo) of `payload`, with a checksum or without.
    fn adts_frame(payload: &[u8], checksum: bool) -> Vec<u8> {
        let size = payload.len() + if checksum { 9 } else { 7 };
        let mut frame = vec![0xFF, 0xF1 - u8::from(checksum), 0x4C, 0x80 | (size >> 11) as u8, (size >> 3) as u8, (size as u8 & 7) << 5 | 0x1F, 0xFC];
        if checksum {
            frame.extend([0xAB, 0xCD]);
        }
        frame.extend(payload);
        frame
    }

    /// Cuts `stream` in packets of `size` bytes, packet n at n seconds.
    fn cut(codec: CodecId, stream: &[u8], size: usize) -> (Vec<Frame>, Framer) {
        let mut framer = Framer::new(&track(codec), Container::MpegTs);
        let mut out = Vec::new();
        for (index, packet) in stream.chunks(size).enumerate() {
            framer.push(packet, index as f64, &mut out);
        }
        framer.finish(&mut out);
        (out, framer)
    }

    fn data(frames: &[Frame]) -> Vec<&[u8]> {
        frames.iter().map(|frame| frame.data.as_slice()).collect()
    }

    #[test]
    fn adts_frames_lose_their_headers_and_leave_the_decoder_configuration() {
        let payloads: Vec<Vec<u8>> = (1..=5u8).map(|value| vec![value; 100 + usize::from(value) * 13]).collect();
        let stream: Vec<u8> = payloads.iter().enumerate().flat_map(|(index, payload)| adts_frame(payload, index % 2 == 1)).collect();
        for size in [1, 7, 50, 188, stream.len()] {
            let (out, framer) = cut(CodecId::Aac, &stream, size);
            assert_eq!(data(&out), payloads.iter().map(Vec::as_slice).collect::<Vec<_>>(), "packets of {size} bytes");
            assert_eq!(framer.config(), Some(&[0x11, 0x90][..]));
            assert_eq!(out[0].pts, Some(0.0));
        }
        // Raw frames with their configuration in an AVI header stay as they are.
        let raw = Track { private: vec![0x11, 0x90], ..track(CodecId::Aac) };
        let mut out = Vec::new();
        Framer::new(&raw, Container::Avi).push(&payloads[0], 3.0, &mut out);
        assert_eq!((data(&out), out[0].pts), (vec![payloads[0].as_slice()], Some(3.0)));
    }

    #[test]
    fn frames_are_found_again_after_garbage_and_damage() {
        let payload = |value: u8| vec![value; 200];
        let good = |value: u8| adts_frame(&payload(value), false);
        // Garbage that holds a whole header with no other header after its frame.
        let mut garbage = vec![0x55; 300];
        garbage[40..47].copy_from_slice(&[0xFF, 0xF1, 0x4C, 0x80, 0x02, 0x9F, 0xFC]);
        let stream = [garbage, good(1), good(2)].concat();
        for size in [64, stream.len()] {
            assert_eq!(data(&cut(CodecId::Aac, &stream, size).0), [payload(1), payload(2)], "packets of {size} bytes");
        }
        // A frame whose header is destroyed costs itself and at most the one before it.
        let mut packets: Vec<Vec<u8>> = (1..=6).map(good).collect();
        packets[2][..7].fill(0);
        let mut framer = Framer::new(&track(CodecId::Aac), Container::MpegTs);
        let mut out = Vec::new();
        for (index, packet) in packets.iter().enumerate() {
            framer.push(packet, index as f64, &mut out);
        }
        framer.finish(&mut out);
        let found: Vec<(u8, Option<f64>)> = out.iter().map(|frame| (frame.data[0], frame.pts)).collect();
        assert!(found.contains(&(1, Some(0.0))) && !found.iter().any(|(value, _)| *value == 3), "{found:?}");
        assert_eq!(&found[found.len() - 3..], [(4, Some(3.0)), (5, Some(4.0)), (6, Some(5.0))]);
        assert!(out.iter().all(|frame| frame.data.len() == 200));
    }

    #[test]
    fn the_last_frame_is_handed_on_even_when_it_is_cut_off() {
        let stream = [adts_frame(&[1; 200], false), adts_frame(&[2; 200], false)].concat();
        let (out, _) = cut(CodecId::Aac, &stream[..stream.len() - 150], 188);
        assert_eq!(data(&out), [&[1; 200][..], &[2; 50][..]]);
        // The first bytes of a header are no frame.
        let (out, _) = cut(CodecId::Aac, &stream[..207 + 3], 188);
        assert_eq!(data(&out), [&[1; 200][..]]);
        assert!(cut(CodecId::Aac, &[], 188).0.is_empty());
    }

    #[test]
    fn megabytes_without_a_frame_are_not_kept() {
        for (codec, frame) in [(CodecId::Aac, adts_frame(&[7; 200], false)), (CodecId::Ac3, ac3_frame()), (CodecId::Mp3, [&[0xFF, 0xFB, 0x90, 0x00][..], &[0; 413]].concat())] {
            let mut framer = Framer::new(&track(codec.clone()), Container::MpegTs);
            let mut out = Vec::new();
            let mut most = 0;
            for _ in 0..48 {
                framer.push(&[0x55; 1 << 16], 1.0, &mut out);
                most = most.max(framer.pending.len());
            }
            assert!(out.is_empty() && most <= LIMIT, "{codec:?}: {most} bytes kept");
            framer.push(&frame, 2.0, &mut out);
            framer.push(&frame, 3.0, &mut out);
            framer.finish(&mut out);
            assert_eq!(out.iter().map(|frame| frame.pts).collect::<Vec<_>>(), [Some(2.0), Some(3.0)], "{codec:?}");
        }
    }

    /// An E-AC-3 frame of `size` bytes: independent, or a dependent one that extends it.
    fn eac3_frame(size: usize, dependent: bool, fill: u8) -> Vec<u8> {
        let words = size / 2 - 1;
        let mut frame = vec![fill; size];
        // Stream type, substream 0 and the size; 48 kHz, 6 blocks, 3/2 with LFE; bsid 16.
        frame[..6].copy_from_slice(&[0x0B, 0x77, u8::from(dependent) << 6 | (words >> 8) as u8, words as u8, 0x3F, 0x80]);
        frame
    }

    #[test]
    fn dependent_frames_travel_with_the_frame_they_extend() {
        let program = |fill: u8| [eac3_frame(64, false, fill), eac3_frame(32, true, fill), eac3_frame(48, true, fill)].concat();
        let programs: Vec<Vec<u8>> = (1..=3).map(program).collect();
        let stream = programs.concat();
        for size in [10, 64, 100, stream.len()] {
            assert_eq!(data(&cut(CodecId::Eac3, &stream, size).0), programs.iter().map(Vec::as_slice).collect::<Vec<_>>(), "packets of {size} bytes");
        }
        // Without extensions every frame stands alone.
        let plain = [eac3_frame(64, false, 1), eac3_frame(80, false, 2)].concat();
        assert_eq!(cut(CodecId::Eac3, &plain, 50).0.iter().map(|frame| frame.data.len()).collect::<Vec<_>>(), [64, 80]);
    }

    #[test]
    fn ac3_frames_at_44_1_khz_alternate_their_sizes() {
        // 192 kbps at 44.1 kHz: 417 words, 418 with the odd code (A/52 Table 5.18).
        let frame = |code: u8| {
            let mut frame = vec![code; if code & 1 == 0 { 834 } else { 836 }];
            frame[..6].copy_from_slice(&[0x0B, 0x77, 0, 0, 0x40 | code, 0x40]);
            frame
        };
        let frames = [frame(20), frame(21), frame(21), frame(20)];
        for size in [188, 835, 4_000] {
            assert_eq!(data(&cut(CodecId::Ac3, &frames.concat(), size).0), frames.iter().map(Vec::as_slice).collect::<Vec<_>>());
        }
        assert_eq!(ac3(&[0x0B, 0x77, 0, 0, 0xC0, 0x40, 0, 0]), None, "A reserved sample rate");
        assert_eq!(ac3(&[0x0B, 0x77, 0, 0, 38, 0x40, 0, 0]), None, "A reserved size");
    }

    #[test]
    fn dts_extensions_travel_with_their_core_frame() {
        let core = |size: usize, fill: u8| {
            let mut frame = vec![fill; size];
            frame[..8].copy_from_slice(&(0x7FFE_8001u64 << 32 | (size as u64 - 1) << 4).to_be_bytes());
            frame
        };
        let extension = [&[0x64, 0x58, 0x20, 0x25][..], &[9; 60]].concat();
        let frames = [[core(200, 1), extension.clone()].concat(), [core(300, 2), extension].concat(), core(200, 3)];
        for size in [50, 230, 2_000] {
            assert_eq!(data(&cut(CodecId::Dts, &frames.concat(), size).0), frames.iter().map(Vec::as_slice).collect::<Vec<_>>(), "packets of {size} bytes");
        }
        assert_eq!(dts(&core(100, 0)), Some(100));
    }
}
