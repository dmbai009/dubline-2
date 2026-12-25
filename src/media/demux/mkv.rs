//! Matroska and WebM through `filmcraft-matroska`. The file is opened without scanning its
//! clusters; seeking uses the Cues, and a file without Cues or a declared duration is scanned
//! once (block headers only).
use super::{CodecId, Container, Demuxer, Packet, PcmFormat, Source, Track, TrackKind};
use crate::media::video::{ColorInfo, Turn};
use anyhow::{Result, anyhow};
use filmcraft_matroska as mkv;
use std::io::Read;

pub(super) struct Mkv {
    demuxer: mkv::Demuxer<Source>,
    container: Container,
    tracks: Vec<Track>,
    selected: Vec<bool>,
    /// Tracks whose frames are zlib-compressed (`ContentCompAlgo` 0).
    inflate: Vec<bool>,
    duration: Option<f64>,
    /// `DiscardPadding` of the packet read last, in seconds.
    padding: f64,
}

fn error(error: mkv::Error) -> anyhow::Error {
    anyhow!("Matroska: {error}")
}

impl Mkv {
    pub fn open(source: Source, container: Container) -> Result<Self> {
        let options = mkv::OpenOptions { index: false, verify_crc: false };
        let mut demuxer = mkv::Demuxer::with_options(source, options).map_err(error)?;
        if demuxer.duration_ns().is_none() {
            // Live recordings declare no duration: the block headers tell.
            demuxer.build_index().map_err(error)?;
        }
        let duration = demuxer.duration_ns().map(|ns| ns as f64 / 1e9).filter(|seconds| *seconds > 0.0);
        let scale = demuxer.file().info.timestamp_scale.max(1);
        let tracks: Vec<Track> = demuxer.tracks().iter().enumerate().map(|(index, track)| describe(index, track, scale, duration)).collect();
        let inflate = demuxer
            .tracks()
            .iter()
            .map(|track| {
                track.encodings.iter().any(|encoding| matches!(encoding, mkv::ContentEncoding::Compression { algo: 0, scope, .. } if scope & 1 != 0))
            })
            .collect();
        for track in &tracks {
            super::check_size(track)?;
        }
        Ok(Self { selected: vec![true; tracks.len()], demuxer, container, tracks, inflate, duration, padding: 0.0 })
    }
}

fn describe(index: usize, track: &mkv::Track, scale: u64, duration: Option<f64>) -> Track {
    let kind = match track.kind {
        mkv::TrackKind::Video => TrackKind::Video,
        mkv::TrackKind::Audio => TrackKind::Audio,
        mkv::TrackKind::Subtitle => TrackKind::Subtitle,
        _ => TrackKind::Other,
    };
    let mut private = track.codec_private.clone();
    let mut size = track.video.as_ref().map_or((0, 0), |video| (video.pixel_width, video.pixel_height));
    let codec = match &track.codec {
        mkv::Codec::Avc { .. } => CodecId::H264,
        mkv::Codec::Hevc { .. } => CodecId::Hevc,
        mkv::Codec::Vp8 => CodecId::Vp8,
        mkv::Codec::Vp9 { .. } => CodecId::Vp9,
        mkv::Codec::Av1 { .. } => CodecId::Av1,
        mkv::Codec::ProRes { .. } => CodecId::ProRes,
        mkv::Codec::Mjpeg => CodecId::Mjpeg,
        mkv::Codec::VfwFourcc { fourcc, bitmap_info_header } => {
            // BITMAPINFOHEADER: the codec's extradata follows its 40 bytes.
            private = bitmap_info_header.get(40..).unwrap_or_default().to_vec();
            if size == (0, 0) && bitmap_info_header.len() >= 12 {
                let width = i32::from_le_bytes([bitmap_info_header[4], bitmap_info_header[5], bitmap_info_header[6], bitmap_info_header[7]]);
                let height = i32::from_le_bytes([bitmap_info_header[8], bitmap_info_header[9], bitmap_info_header[10], bitmap_info_header[11]]);
                size = (width.unsigned_abs(), height.unsigned_abs());
            }
            CodecId::from_fourcc(*fourcc)
        }
        mkv::Codec::Aac { asc } => {
            private = asc.clone();
            CodecId::Aac
        }
        mkv::Codec::Opus { .. } => CodecId::Opus,
        mkv::Codec::Vorbis { .. } => CodecId::Vorbis,
        mkv::Codec::Flac { .. } => CodecId::Flac,
        mkv::Codec::Pcm { .. } => CodecId::Pcm,
        mkv::Codec::Ac3 => CodecId::Ac3,
        mkv::Codec::Eac3 => CodecId::Eac3,
        mkv::Codec::Mp3 => CodecId::Mp3,
        mkv::Codec::Mp2 | mkv::Codec::Mp1 => CodecId::Mp2,
        mkv::Codec::SubRip | mkv::Codec::WebVtt | mkv::Codec::Ass { .. } => CodecId::Subtitle,
        mkv::Codec::Other(id) => match id.as_str() {
            "V_MPEG2" | "V_MPEG1" => CodecId::Mpeg2,
            "V_MPEG4/ISO/ASP" | "V_MPEG4/ISO/SP" | "V_MPEG4/ISO/AP" => CodecId::Mpeg4,
            "A_DTS" | "A_DTS/EXPRESS" | "A_DTS/LOSSLESS" => CodecId::Dts,
            "A_TRUEHD" | "A_MLP" => CodecId::TrueHd,
            "A_ALAC" => CodecId::Alac,
            id if id.starts_with("S_") => CodecId::Subtitle,
            id => CodecId::Other(id.to_owned()),
        },
        _ => CodecId::Other(track.codec_id.clone()),
    };
    let frame_rate = track.default_duration_ns.filter(|ns| *ns > 0).and_then(|ns| super::snap_rate(1e9 / ns as f64)).filter(|_| kind == TrackKind::Video);
    let color = track.video.as_ref().and_then(|video| video.colour.as_ref()).map(|colour| {
        let code = |value: Option<u64>| value.map_or(2, |value| value.min(255) as u8);
        let range = match colour.range {
            Some(1) => Some(false),
            Some(2) => Some(true),
            _ => None,
        };
        ColorInfo::from_codes(code(colour.primaries), code(colour.transfer_characteristics), code(colour.matrix_coefficients), range)
    });
    let pixel_aspect = match &track.video {
        Some(video) if video.display_width.is_some() => Some(video.pixel_aspect()),
        _ => super::stream_aspect(&codec, &private),
    };
    Track {
        index,
        id: track.number as u32,
        kind,
        codec,
        private,
        codec_name: track.codec_id.clone(),
        width: size.0,
        height: size.1,
        pixel_aspect,
        turn: Turn::clockwise(track.video.as_ref().and_then(|video| video.display_rotation()).unwrap_or(0).into()),
        frame_rate,
        sample_rate: track.audio.as_ref().map_or(0, |audio| audio.output_sampling_frequency.unwrap_or(audio.sampling_frequency) as u32),
        channels: track.audio.as_ref().map_or(0, |audio| audio.channels.min(64) as u16),
        language: track.language_bcp47.clone().unwrap_or_else(|| track.language.clone()),
        name: track.name.clone(),
        time_base: (scale, 1_000_000_000),
        color,
        default: track.default,
        forced: track.forced,
        duration,
        decode_order_times: false,
        end: None,
        pcm: match track.codec {
            // 8-bit integer samples are unsigned in Matroska as in WAVE.
            mkv::Codec::Pcm { float, big_endian, bits } => Some(PcmFormat { bits, float, big_endian, signed: float || bits > 8 }),
            _ => None,
        },
    }
}

impl Demuxer for Mkv {
    fn container(&self) -> Container {
        self.container
    }

    fn tracks(&self) -> &[Track] {
        &self.tracks
    }

    fn select(&mut self, tracks: &[usize]) {
        self.selected = (0..self.tracks.len()).map(|index| tracks.contains(&index)).collect();
    }

    fn read(&mut self) -> Result<Option<Packet>> {
        while let Some(packet) = self.demuxer.next_packet().map_err(error)? {
            if !self.selected.get(packet.track).copied().unwrap_or(false) {
                continue;
            }
            let data = if self.inflate[packet.track] {
                let mut inflated = Vec::with_capacity(packet.data.len() * 2);
                flate2::read::ZlibDecoder::new(&packet.data[..]).take(256 << 20).read_to_end(&mut inflated)?;
                inflated
            } else {
                packet.data
            };
            self.padding = packet.discard_padding_ns.map_or(0.0, |ns| ns.max(0) as f64 / 1e9);
            return Ok(Some(Packet {
                track: packet.track,
                pts: packet.pts_ns as f64 / 1e9,
                dts: None,
                duration: packet.duration_ns as f64 / 1e9,
                keyframe: packet.keyframe,
                data: data.into(),
            }));
        }
        Ok(None)
    }

    fn seek(&mut self, track: usize, time: f64) -> Result<f64> {
        if time <= 0.0 {
            self.demuxer.rewind();
            return Ok(0.0);
        }
        // Rounded, not cut off: a keyframe's own time may come out a hair below its tick.
        let point = self.demuxer.seek(track, (time * 1e9).round() as i64).map_err(error)?;
        Ok(point.pts_ns as f64 / 1e9)
    }

    fn duration(&self) -> Option<f64> {
        self.duration
    }

    fn discard_padding(&self) -> f64 {
        self.padding
    }

    fn keyframes(&self, track: usize) -> Option<Vec<f64>> {
        let file = self.demuxer.file();
        let entry = file.tracks.get(track)?;
        let scale = file.info.timestamp_scale as f64 / 1e9;
        if file.indexed {
            return Some(entry.keyframes().iter().map(|&sample| entry.samples[sample as usize].pts as f64 * scale).collect());
        }
        let cued: Vec<f64> = file
            .cues
            .iter()
            .filter(|cue| cue.positions.iter().any(|position| position.track == entry.number))
            .map(|cue| cue.time as f64 * scale)
            .collect();
        (cued.len() > 1).then_some(cued)
    }
}
