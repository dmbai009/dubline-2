//! MP4, MOV and fragmented MP4 through `filmcraft-isobmff`: sample tables built from `moov`
//! and every `moof`, edit lists applied to presentation times.
use super::{CodecId, Container, Demuxer, Packet, PcmFormat, Source, Track, TrackKind};
use crate::media::video::ColorInfo;
use anyhow::{Result, anyhow};
use filmcraft_isobmff as iso;

pub(super) struct Mp4 {
    source: Source,
    file: iso::Mp4File,
    container: Container,
    tracks: Vec<Track>,
    selected: Vec<bool>,
    /// The next sample (decode order) of each track.
    cursor: Vec<usize>,
    duration: Option<f64>,
}

fn error(error: iso::Error) -> anyhow::Error {
    anyhow!("MP4: {error}")
}

impl Mp4 {
    pub fn open(source: Source, container: Container) -> Result<Self> {
        let file = iso::open(source.clone()).map_err(error)?;
        let tracks: Vec<Track> = file.tracks.iter().enumerate().map(|(index, track)| describe(index, track, file.timescale)).collect();
        for track in &tracks {
            super::check_size(track)?;
        }
        let declared = (file.timescale > 0 && file.duration > 0).then(|| file.duration as f64 / f64::from(file.timescale));
        // Fragmented files from web services often declare nothing: the samples tell.
        let measured = tracks.iter().filter_map(|track| track.duration).fold(None, |longest: Option<f64>, seconds| Some(longest.map_or(seconds, |longest| longest.max(seconds))));
        let duration = declared.or(measured).filter(|seconds| *seconds > 0.0);
        let container = if file.is_quicktime { Container::QuickTime } else { container };
        Ok(Self { selected: vec![true; tracks.len()], cursor: vec![0; tracks.len()], source, file, container, tracks, duration })
    }

    fn presentation(&self, track: usize, sample: &iso::Sample) -> f64 {
        let entry = &self.file.tracks[track];
        (sample.pts.saturating_add(entry.edit_offset)) as f64 / f64::from(entry.timescale.max(1))
    }
}

fn describe(index: usize, track: &iso::Track, movie_timescale: u32) -> Track {
    let kind = match track.kind {
        iso::TrackKind::Video => TrackKind::Video,
        iso::TrackKind::Audio => TrackKind::Audio,
        iso::TrackKind::Subtitle => TrackKind::Subtitle,
        _ => TrackKind::Other,
    };
    let entry = track.entries.first();
    let format = entry.map(|entry| entry.format.0).unwrap_or_default();
    let mut private = Vec::new();
    let mut pcm = None;
    let codec = match track.codec() {
        Some(iso::CodecConfig::Avc(config)) => {
            private = config.to_bytes();
            CodecId::H264
        }
        Some(iso::CodecConfig::Hevc(config)) => {
            private = config.to_bytes();
            CodecId::Hevc
        }
        Some(iso::CodecConfig::Av1(config)) => {
            private = config.to_bytes();
            CodecId::Av1
        }
        Some(iso::CodecConfig::Vp9(_)) => CodecId::Vp9,
        Some(iso::CodecConfig::ProRes { .. }) => CodecId::ProRes,
        Some(iso::CodecConfig::Jpeg { .. }) => CodecId::Mjpeg,
        Some(iso::CodecConfig::Aac(config)) => {
            private = config.asc.clone();
            CodecId::Aac
        }
        Some(iso::CodecConfig::Mp3) => CodecId::Mp3,
        Some(iso::CodecConfig::Pcm(config)) => {
            pcm = Some(PcmFormat { bits: config.bits, float: config.float, big_endian: config.big_endian, signed: config.signed });
            CodecId::Pcm
        }
        Some(iso::CodecConfig::Alac { cookie }) => {
            private = cookie.clone();
            CodecId::Alac
        }
        Some(iso::CodecConfig::Opus(config)) => {
            private = opus_head(config);
            CodecId::Opus
        }
        Some(iso::CodecConfig::Flac(config)) => {
            private = config.metadata_blocks.clone();
            CodecId::Flac
        }
        Some(iso::CodecConfig::Ac3 { .. }) => CodecId::Ac3,
        Some(iso::CodecConfig::Eac3 { .. }) => CodecId::Eac3,
        Some(iso::CodecConfig::Unknown { fourcc, raw }) => match &fourcc.0 {
            b"mp4v" => match visual_esds(raw) {
                Some((object, info)) => {
                    private = info;
                    match object {
                        0x20 => CodecId::Mpeg4,
                        0x60..=0x65 | 0x6A => CodecId::Mpeg2,
                        0x6C => CodecId::Mjpeg,
                        other => CodecId::Other(format!("mp4v/0x{other:02x}")),
                    }
                }
                None => CodecId::Mpeg4,
            },
            b"vp08" => CodecId::Vp8,
            b"xvid" | b"XVID" | b"DIVX" | b"divx" | b"DX50" | b"3IV2" => CodecId::Mpeg4,
            b"m2v1" | b"mp2v" | b"xd5b" | b"xd5c" | b"xd5d" | b"xd5e" | b"xdvc" | b"xd54" | b"xd55" | b"xd59" | b"xd5a" | b"hdv1" | b"hdv2" | b"hdv3" | b"hdv5" | b"hdv6" | b"mx5p" | b"mx5n" | b"mx4p" | b"mx4n" | b"mx3p" | b"mx3n" => CodecId::Mpeg2,
            b"dvh1" | b"dvhe" => CodecId::Hevc,
            b"dvav" | b"dva1" => CodecId::H264,
            b"twos" | b"sowt" | b"lpcm" | b"in24" | b"in32" | b"fl32" | b"fl64" | b"raw " => CodecId::Pcm,
            b".mp3" => CodecId::Mp3,
            b"dtsc" | b"dtsh" | b"dtsl" | b"dtse" => CodecId::Dts,
            b"tx3g" | b"wvtt" | b"stpp" | b"c608" => CodecId::Subtitle,
            other => CodecId::Other(String::from_utf8_lossy(other).trim_matches(['\0', ' ']).to_owned()),
        },
        _ if kind == TrackKind::Subtitle => CodecId::Subtitle,
        _ => CodecId::Other(String::from_utf8_lossy(&format).trim_matches(['\0', ' ']).to_owned()),
    };
    let video = track.video();
    let color = video.and_then(|video| video.color.as_ref()).and_then(|color| match color {
        iso::ColorInfo::Nclx { primaries, transfer, matrix, full_range } => {
            Some(ColorInfo::from_codes(code(*primaries), code(*transfer), code(*matrix), Some(*full_range)))
        }
        iso::ColorInfo::Nclc { primaries, transfer, matrix } => Some(ColorInfo::from_codes(code(*primaries), code(*transfer), code(*matrix), None)),
        iso::ColorInfo::Icc { .. } => None,
    });
    let timescale = f64::from(track.timescale.max(1));
    let presented = |sample: &iso::Sample| sample.pts.saturating_add(track.edit_offset) as f64 / timescale;
    let end = track.samples.iter().map(|sample| presented(sample) + f64::from(sample.duration) / timescale).fold(f64::NEG_INFINITY, f64::max);
    let duration = (track.duration > 0)
        .then(|| track.duration as f64 / timescale)
        .or((end.is_finite() && end > 0.0).then_some(end))
        .filter(|seconds| *seconds > 0.0);
    let frame_rate = if kind == TrackKind::Video {
        let times: Vec<f64> = track.samples.iter().take(120).map(presented).collect();
        super::rate_from_times(&times)
    } else {
        None
    };
    let audio = track.audio();
    Track {
        index,
        id: track.id,
        kind,
        codec,
        private,
        codec_name: String::from_utf8_lossy(&format).trim_matches(['\0', ' ']).to_owned(),
        width: video.map_or(track.width, |video| u32::from(video.width)),
        height: video.map_or(track.height, |video| u32::from(video.height)),
        frame_rate,
        sample_rate: audio.map_or(0, |audio| audio.sample_rate as u32),
        channels: audio.map_or(0, |audio| audio.channels.min(64) as u16),
        language: if track.language == "und" { String::new() } else { track.language.clone() },
        name: track.handler_name.clone(),
        time_base: (1, u64::from(track.timescale.max(1))),
        color,
        default: track.enabled,
        forced: false,
        duration,
        decode_order_times: false,
        end: presentation_end(track, movie_timescale),
        pcm,
    }
}

/// Where the first edit that shows media ends, on the file's timeline.
fn presentation_end(track: &iso::Track, movie_timescale: u32) -> Option<f64> {
    let scale = f64::from(movie_timescale.max(1));
    let mut start = 0u64;
    for edit in &track.edits {
        if edit.media_time == -1 {
            start = start.saturating_add(edit.segment_duration);
            continue;
        }
        // A zero duration (fragmented files) means the whole media.
        return (edit.segment_duration > 0 && edit.media_rate == 0x0001_0000).then(|| start.saturating_add(edit.segment_duration) as f64 / scale);
    }
    None
}

/// The `OpusHead` packet (RFC 7845) an `Opus` sample entry's `dOps` box stands for.
fn opus_head(config: &iso::OpusConfig) -> Vec<u8> {
    let mut head = b"OpusHead".to_vec();
    head.push(1);
    head.push(config.output_channels);
    head.extend_from_slice(&config.pre_skip.to_le_bytes());
    head.extend_from_slice(&config.input_sample_rate.to_le_bytes());
    head.extend_from_slice(&config.output_gain.to_le_bytes());
    head.push(config.channel_mapping_family);
    if config.channel_mapping_family != 0 {
        head.extend_from_slice(&config.channel_mapping);
    }
    head
}

fn code(value: u16) -> u8 {
    value.min(255) as u8
}

/// The object type and DecoderSpecificInfo of the `esds` box in an `mp4v` sample entry
/// (the 78 bytes of the visual sample entry come first).
fn visual_esds(entry: &[u8]) -> Option<(u8, Vec<u8>)> {
    let mut at = 78;
    while at + 8 <= entry.len() {
        let size = u32::from_be_bytes(entry[at..at + 4].try_into().ok()?) as usize;
        if size < 8 || at + size > entry.len() {
            return None;
        }
        if &entry[at + 4..at + 8] == b"esds" {
            return descriptor_info(entry.get(at + 12..at + size)?);
        }
        at += size;
    }
    None
}

/// Walks ES_Descriptor (3) → DecoderConfigDescriptor (4) → DecoderSpecificInfo (5).
fn descriptor_info(mut data: &[u8]) -> Option<(u8, Vec<u8>)> {
    fn header(data: &[u8]) -> Option<(u8, usize, usize)> {
        let tag = *data.first()?;
        let mut length = 0usize;
        let mut at = 1;
        loop {
            let byte = *data.get(at)?;
            length = length << 7 | usize::from(byte & 0x7F);
            at += 1;
            if byte & 0x80 == 0 || at > 4 {
                break;
            }
        }
        Some((tag, at, length))
    }
    let (tag, at, _) = header(data)?;
    if tag != 3 {
        return None;
    }
    data = data.get(at..)?;
    let flags = *data.get(2)?;
    let mut skip = 3;
    if flags & 0x80 != 0 {
        skip += 2;
    }
    if flags & 0x40 != 0 {
        skip += 1 + usize::from(*data.get(skip)?);
    }
    if flags & 0x20 != 0 {
        skip += 2;
    }
    data = data.get(skip..)?;
    let (tag, at, length) = header(data)?;
    if tag != 4 {
        return None;
    }
    let config = data.get(at..(at + length).min(data.len()))?;
    let object = *config.first()?;
    let rest = config.get(13..).unwrap_or_default();
    let info = match header(rest) {
        Some((5, at, length)) => rest.get(at..(at + length).min(rest.len())).unwrap_or_default().to_vec(),
        _ => Vec::new(),
    };
    Some((object, info))
}

impl Demuxer for Mp4 {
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
        // The selected track whose next sample comes first in the file.
        let next = (0..self.tracks.len())
            .filter(|&track| self.selected[track])
            .filter_map(|track| self.file.tracks[track].samples.get(self.cursor[track]).map(|sample| (track, sample.offset)))
            .min_by_key(|(_, offset)| *offset);
        let Some((track, _)) = next else { return Ok(None) };
        let index = self.cursor[track];
        self.cursor[track] += 1;
        let entry = &self.file.tracks[track];
        let sample = entry.samples[index];
        let data = self.file.read_sample(&self.source, track, index).map_err(error)?;
        let timescale = f64::from(entry.timescale.max(1));
        Ok(Some(Packet {
            track,
            pts: self.presentation(track, &sample),
            dts: Some((sample.dts.saturating_add(entry.edit_offset)) as f64 / timescale),
            duration: f64::from(sample.duration) / timescale,
            keyframe: sample.is_sync,
            data: data.into(),
        }))
    }

    fn seek(&mut self, track: usize, time: f64) -> Result<f64> {
        let entry = self.file.tracks.get(track).ok_or_else(|| anyhow!("No track {track}"))?;
        anyhow::ensure!(!entry.samples.is_empty(), "The track is empty");
        // The sync sample presented last at or before `time`, else the first one.
        let syncs = entry.sync_samples();
        let mut best: Option<(usize, f64)> = None;
        let mut first: Option<(usize, f64)> = None;
        for &sync in syncs {
            let at = self.presentation(track, &entry.samples[sync as usize]);
            if first.is_none_or(|(_, earliest)| at < earliest) {
                first = Some((sync as usize, at));
            }
            if at <= time + 1e-9 && best.is_none_or(|(_, latest)| at > latest) {
                best = Some((sync as usize, at));
            }
        }
        let (sample, at) = best.or(first).unwrap_or((0, self.presentation(track, &entry.samples[0])));
        let dts = entry.samples[sample].dts as f64 / f64::from(entry.timescale.max(1));
        for other in 0..self.tracks.len() {
            if other == track {
                self.cursor[other] = sample;
                continue;
            }
            let samples = &self.file.tracks[other].samples;
            let scale = f64::from(self.file.tracks[other].timescale.max(1));
            self.cursor[other] = samples.partition_point(|candidate| (candidate.dts as f64 / scale) < dts);
        }
        Ok(at)
    }

    fn duration(&self) -> Option<f64> {
        self.duration
    }

    fn keyframes(&self, track: usize) -> Option<Vec<f64>> {
        let entry = self.file.tracks.get(track)?;
        let mut times: Vec<f64> = entry.sync_samples().iter().map(|&sync| self.presentation(track, &entry.samples[sync as usize])).collect();
        times.sort_by(f64::total_cmp);
        Some(times)
    }
}
