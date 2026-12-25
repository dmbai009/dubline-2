//! MP4, MOV and fragmented MP4 through `filmcraft-isobmff`: sample tables built from `moov`
//! and every `moof`, edit lists applied to presentation times.
use super::{CodecId, Container, Demuxer, Packet, PcmFormat, Source, Track, TrackKind};
use crate::media::video::{ColorInfo, Turn};
use anyhow::{Result, anyhow, ensure};
use filmcraft_isobmff as iso;
use std::ops::Range;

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

/// The boxes in a range of a file: the kind and the contents of each.
fn boxes(source: &Source, mut range: Range<u64>) -> impl Iterator<Item = ([u8; 4], Range<u64>)> + '_ {
    std::iter::from_fn(move || {
        let at = range.start;
        if range.end.saturating_sub(at) < 8 {
            return None;
        }
        let mut header = [0u8; 8];
        source.read_exact_at(at, &mut header).ok()?;
        let [a, b, c, d, kind @ ..] = header;
        let (size, body) = match u32::from_be_bytes([a, b, c, d]) {
            // The last box, up to the end.
            0 => (range.end - at, 8),
            1 => {
                let mut long = [0u8; 8];
                source.read_exact_at(at + 8, &mut long).ok()?;
                (u64::from_be_bytes(long), 16)
            }
            size => (u64::from(size), 8),
        };
        if size < body {
            return None;
        }
        range.start = at.saturating_add(size).min(range.end);
        Some((kind, (at + body).min(range.start)..range.start))
    })
}

fn child(source: &Source, range: Range<u64>, kind: &[u8; 4]) -> Option<Range<u64>> {
    boxes(source, range).find(|(found, _)| found == kind).map(|(_, contents)| contents)
}

/// Refuses what Windows' MP4 reader does not survive: it takes the whole program down over a
/// track without the boxes that describe its media, and never comes back from a time table
/// that counts far more samples than the track has.
pub(super) fn check(source: &Source) -> Result<()> {
    let Some(moov) = child(source, 0..source.size(), b"moov") else { return Ok(()) };
    for (_, track) in boxes(source, moov).filter(|(kind, _)| kind == b"trak") {
        let table = [b"mdia", b"minf", b"stbl"].into_iter().try_fold(track, |parent, kind| child(source, parent, kind)).ok_or_else(super::damaged)?;
        let number = |at: u64| -> Option<u64> {
            let mut bytes = [0u8; 4];
            source.read_exact_at(at, &mut bytes).ok()?;
            Some(u64::from(u32::from_be_bytes(bytes)))
        };
        let described = child(source, table.clone(), b"stsd").is_some_and(|formats| number(formats.start + 4) > Some(0) && boxes(source, formats.start + 8..formats.end).next().is_some());
        ensure!(described, super::damaged());
        let sizes = child(source, table.clone(), b"stsz").or_else(|| child(source, table.clone(), b"stz2"));
        if let Some(samples) = sizes.and_then(|sizes| number(sizes.start + 8))
            && let Some(times) = child(source, table, b"stts")
        {
            // Files do disagree with themselves by a few samples.
            let most = samples * 2 + 1024;
            let mut timed = 0;
            let entries = number(times.start + 4).unwrap_or(0);
            ensure!(entries <= most, super::damaged());
            let mut data = vec![0u8; (entries * 8).min(times.end.saturating_sub(times.start + 8)) as usize];
            source.read_exact_at(times.start + 8, &mut data)?;
            for entry in data.chunks_exact(8) {
                timed += u64::from(u32::from_be_bytes([entry[0], entry[1], entry[2], entry[3]]));
            }
            ensure!(timed <= most, super::damaged());
        }
    }
    Ok(())
}

/// How a display matrix turns the picture. One that also scales or slants it is ignored, as it
/// is when the picture is copied.
fn turn(matrix: [i32; 9]) -> Turn {
    const ONE: i32 = 0x10000;
    // A column of the picture goes along (a, b) on the screen and a row along (c, d).
    match matrix {
        [a, 0, 0, 0, d, 0, _, _, 0x4000_0000] if a.abs() == ONE && d.abs() == ONE => Turn { transpose: false, flip_x: a < 0, flip_y: d < 0 },
        [0, b, 0, c, 0, 0, _, _, 0x4000_0000] if b.abs() == ONE && c.abs() == ONE => Turn { transpose: true, flip_x: c < 0, flip_y: b < 0 },
        _ => Turn::default(),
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
    let pixel_aspect = video.and_then(|video| video.pixel_aspect).or_else(|| super::stream_aspect(&codec, &private));
    Track {
        index,
        id: track.id,
        kind,
        codec,
        private,
        codec_name: String::from_utf8_lossy(&format).trim_matches(['\0', ' ']).to_owned(),
        width: video.map_or(track.width, |video| u32::from(video.width)),
        height: video.map_or(track.height, |video| u32::from(video.height)),
        pixel_aspect,
        turn: turn(track.matrix),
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

/// Where the edit that shows media ends, on the file's timeline. With several of them the media
/// plays on from the first one, sound and picture alike, so none is the end.
fn presentation_end(track: &iso::Track, movie_timescale: u32) -> Option<f64> {
    let shows = |edit: &&iso::Edit| edit.media_time != -1;
    let edit = track.edits.iter().find(shows)?;
    // A zero duration (fragmented files) means the whole media.
    if edit.segment_duration == 0 || edit.media_rate != 0x0001_0000 || track.edits.iter().filter(shows).count() > 1 {
        return None;
    }
    let start = track.edits.iter().take_while(|edit| edit.media_time == -1).fold(0u64, |start, pause| start.saturating_add(pause.segment_duration));
    Some(start.saturating_add(edit.segment_duration) as f64 / f64::from(movie_timescale.max(1)))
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

#[cfg(test)]
mod tests {
    use super::*;

    /// A sound track shown through `edits`: (length, start in the media, rate), the length in
    /// thousandths of a second.
    fn track(edits: &[(u64, i64, i32)]) -> Result<iso::Track> {
        let mut writer = iso::Mp4Writer::new(std::io::Cursor::new(Vec::new()), iso::WriterOptions::new(iso::Brand::Mp4)).map_err(error)?;
        let sound = writer.add_track(iso::TrackConfig::new(iso::SampleEntry::aac(vec![0x11, 0x90], 2, 48_000), 48_000)).map_err(error)?;
        writer.write_sample(sound, iso::WriteSample { data: &[1], duration: 1024, composition_offset: 0, is_sync: true }).map_err(error)?;
        let bytes = writer.finish().map_err(error)?.into_inner();
        let mut track = iso::open(bytes.as_slice()).map_err(error)?.tracks.remove(0);
        track.edits = edits.iter().map(|&(segment_duration, media_time, media_rate)| iso::Edit { segment_duration, media_time, media_rate }).collect();
        Ok(track)
    }

    #[test]
    fn a_track_ends_with_the_edit_that_shows_it() -> Result<()> {
        const NORMAL: i32 = 0x0001_0000;
        assert_eq!(presentation_end(&track(&[])?, 1000), None);
        assert_eq!(presentation_end(&track(&[(2500, 1024, NORMAL)])?, 1000), Some(2.5));
        assert_eq!(presentation_end(&track(&[(2500, 1024, NORMAL)])?, 600), Some(2500.0 / 600.0));
        // The pauses before the media count.
        assert_eq!(presentation_end(&track(&[(500, -1, NORMAL), (250, -1, NORMAL), (2000, 0, NORMAL)])?, 1000), Some(2.75));
        assert_eq!(presentation_end(&track(&[(500, -1, NORMAL)])?, 1000), None);
        // A pause after the media changes nothing, another part of the media does.
        assert_eq!(presentation_end(&track(&[(2000, 0, NORMAL), (500, -1, NORMAL)])?, 1000), Some(2.0));
        assert_eq!(presentation_end(&track(&[(500, 0, NORMAL), (450, 38_400, NORMAL)])?, 1000), None);
        // An open end and another speed say nothing about where the sound ends.
        assert_eq!(presentation_end(&track(&[(500, -1, NORMAL), (0, 0, NORMAL)])?, 1000), None);
        assert_eq!(presentation_end(&track(&[(2000, 0, NORMAL / 2)])?, 1000), None);
        assert_eq!(presentation_end(&track(&[(u64::MAX, -1, NORMAL), (2000, 0, NORMAL)])?, 0), Some(u64::MAX as f64));
        Ok(())
    }

    fn element(kind: &[u8; 4], data: &[u8]) -> Vec<u8> {
        [&(data.len() as u32 + 8).to_be_bytes()[..], kind, data].concat()
    }

    /// Whether Windows may read a file of these bytes.
    fn survives(bytes: &[u8]) -> Result<bool> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("file.mp4");
        std::fs::write(&path, bytes)?;
        Ok(super::super::check(&path).is_ok())
    }

    #[test]
    fn windows_is_not_given_tracks_without_their_media() -> Result<()> {
        let formats = |count: u8| element(b"stsd", &[&[0, 0, 0, 0, 0, 0, 0, count][..], &element(b"mp4a", &[0; 28])].concat());
        // A sample table of `samples` samples timed in runs of `times`.
        let table = |samples: u32, times: &[u32]| {
            let runs: Vec<u8> = times.iter().flat_map(|count| [count.to_be_bytes(), 512u32.to_be_bytes()].concat()).collect();
            let sizes = [[0; 4], [0; 4], samples.to_be_bytes()].concat();
            element(b"stbl", &[formats(1), element(b"stts", &[&[0; 4][..], &(times.len() as u32).to_be_bytes(), &runs].concat()), element(b"stsz", &sizes)].concat())
        };
        let track = |table: &[u8]| element(b"trak", &[element(b"tkhd", &[0; 84]), element(b"mdia", &[element(b"mdhd", &[0; 24]), element(b"minf", table)].concat())].concat());
        let start = element(b"ftyp", b"isom\0\0\0\0");
        let file = |tracks: &[Vec<u8>]| [&start[..], &element(b"mdat", &[0; 50]), &element(b"moov", &[element(b"mvhd", &[0; 100]), tracks.concat()].concat())].concat();
        let whole = track(&table(1000, &[1, 999]));
        for tracks in [&[whole.clone()][..], &[whole.clone(), track(&table(0, &[]))], &[], &[track(&element(b"stbl", &formats(1)))], &[track(&table(1000, &[1003]))]] {
            assert!(survives(&file(tracks))?);
        }
        for broken in [element(b"trak", &[]), track(&[]), element(b"trak", &element(b"mdia", &[])), track(&element(b"stbl", &[])), track(&element(b"stbl", &formats(0))), track(&element(b"stbl", &element(b"stsd", &[0, 0, 0, 0, 0, 0, 0, 1]))), track(&table(1000, &[1, 0xFF00_03E7]))] {
            assert!(!survives(&file(&[whole.clone(), broken]))?);
        }
        // More runs than samples, whatever they count.
        let mut endless = whole.clone();
        let at = endless.windows(4).position(|window| window == b"stts").unwrap();
        endless[at + 8] = 0xFF;
        assert!(!survives(&file(&[endless]))?);
        // A box that ends past its track hides the media; long sizes and the open end do not.
        let mut swallowed = whole.clone();
        swallowed[8 + 2] = 0xFF;
        assert!(!survives(&file(&[swallowed]))?);
        let long = [&1u32.to_be_bytes()[..], b"trak", &(whole.len() as u64 + 8).to_be_bytes(), &whole[8..]].concat();
        assert!(survives(&file(&[long]))?);
        let mut open = file(&[whole]);
        let at = open.windows(4).position(|window| window == b"moov").unwrap() - 4;
        open[at..at + 4].fill(0);
        assert!(survives(&open)?);
        // Other files are not the MP4 reader's.
        for bytes in [&b""[..], b"moov", &[0; 5000], &[0xFF; 5000], b"RIFF\x10\0\0\0WAVEfmt "] {
            assert!(survives(bytes)?);
        }
        Ok(())
    }

    #[test]
    fn opus_setup_becomes_an_opus_head() {
        let stereo = iso::OpusConfig { output_channels: 2, pre_skip: 312, input_sample_rate: 44_100, output_gain: -256, channel_mapping_family: 0, channel_mapping: vec![9, 9] };
        // RFC 7845: little endian, and no mapping table for family 0.
        assert_eq!(opus_head(&stereo), [&b"OpusHead"[..], &[1, 2, 0x38, 0x01, 0x44, 0xAC, 0, 0, 0x00, 0xFF, 0]].concat());
        let surround = iso::OpusConfig { output_channels: 6, channel_mapping_family: 1, channel_mapping: vec![4, 2, 0, 4, 1, 2, 3, 5], ..stereo };
        let head = opus_head(&surround);
        assert_eq!((head[9], &head[18..]), (6, &[1, 4, 2, 0, 4, 1, 2, 3, 5][..]));
    }

    /// A descriptor, its length in `width` bytes of seven bits.
    fn descriptor(tag: u8, width: usize, data: &[u8]) -> Vec<u8> {
        let mut out = vec![tag];
        for index in (0..width).rev() {
            out.push(((data.len() >> (7 * index)) & 0x7F) as u8 | if index > 0 { 0x80 } else { 0 });
        }
        out.extend_from_slice(data);
        out
    }

    /// An ES_Descriptor with these flags (and the fields they stand for) around `info`.
    fn elementary(flags: u8, width: usize, object: u8, info: &[u8]) -> Vec<u8> {
        let config = [&[object][..], &[0x11; 12], &descriptor(5, width, info)].concat();
        let mut data = vec![0, 1, flags];
        if flags & 0x80 != 0 {
            data.extend([0, 7]);
        }
        if flags & 0x40 != 0 {
            data.extend([3, b'u', b'r', b'l']);
        }
        if flags & 0x20 != 0 {
            data.extend([0, 9]);
        }
        data.extend(descriptor(4, width, &config));
        data.extend(descriptor(6, 1, &[2]));
        descriptor(3, width, &data)
    }

    #[test]
    fn decoder_setup_is_found_behind_every_optional_field() {
        let info: Vec<u8> = (0..200u8).collect();
        for flags in [0, 0x80, 0x40, 0x20, 0xE0, 0x1F] {
            for width in [2, 3, 4] {
                assert_eq!(descriptor_info(&elementary(flags, width, 0x20, &info)), Some((0x20, info.clone())), "flags {flags:#x}, {width} bytes");
            }
        }
        // MPEG-2 video needs no setup.
        assert_eq!(descriptor_info(&descriptor(3, 1, &[&[0, 1, 0][..], &descriptor(4, 1, &[&[0x61][..], &[0; 12]].concat())].concat())), Some((0x61, Vec::new())));
        assert_eq!(descriptor_info(&descriptor(5, 1, &[1, 2])), None);
    }

    #[test]
    fn cut_decoder_setup_gives_what_is_there() {
        let whole = elementary(0xE0, 4, 0x20, &[7; 40]);
        for length in 0..whole.len() {
            if let Some((object, info)) = descriptor_info(&whole[..length]) {
                assert!(object == 0x20 && info.len() <= 40 && info.iter().all(|byte| *byte == 7), "{length} bytes");
            }
        }
    }

    #[test]
    fn a_sample_entry_is_searched_for_its_setup() {
        let esds = element(b"esds", &[&[0; 4][..], &elementary(0, 1, 0x20, &[1, 2, 3])].concat());
        let entry = [&[0u8; 78][..], &element(b"pasp", &[0; 8]), &esds].concat();
        assert_eq!(visual_esds(&entry), Some((0x20, vec![1, 2, 3])));
        assert_eq!(visual_esds(&entry[..entry.len() - 1]), None);
        assert_eq!(visual_esds(&[&[0u8; 78][..], &element(b"pasp", &[0; 8])].concat()), None);
        assert_eq!(visual_esds(&[0; 40]), None);
        // A box of no size must not be walked for ever.
        assert_eq!(visual_esds(&[&[0u8; 86][..], &esds].concat()), None);
        assert_eq!(visual_esds(&[&[0u8; 78][..], &element(b"esds", &[0; 2])].concat()), None);
    }
}
