//! MPEG transport streams (`.ts`, `.m2ts`) and program streams (`.mpg`, `.vob`) through
//! `filmcraft-mpegts`. Opening indexes every access unit, so it reads the whole file once.
//! Times count from the earliest presentation time of the file.
use super::{CodecId, Container, Demuxer, Packet, Source, Track, TrackKind};
use anyhow::{Result, anyhow};
use filmcraft_mpegts as ts;

pub(super) struct Ts {
    source: Source,
    file: ts::File,
    container: Container,
    tracks: Vec<Track>,
    selected: Vec<bool>,
    cursor: Vec<usize>,
    /// Presentation and decoding times of every unit, in seconds.
    times: Vec<Vec<(f64, f64)>>,
    duration: Option<f64>,
}

const CLOCK: f64 = 90_000.0;

fn error(error: ts::Error) -> anyhow::Error {
    anyhow!("MPEG stream: {error}")
}

impl Ts {
    pub fn open(source: Source, container: Container) -> Result<Self> {
        let file = ts::open(&source).map_err(error)?;
        // The presentation time of every unit that has one, in ticks.
        let mut rates = vec![None; file.streams.len()];
        let mut stamps: Vec<Vec<Option<f64>>> = file.streams.iter().map(|stream| stream.units.iter().map(|unit| unit.pts.map(|pts| pts as f64)).collect()).collect();
        for (index, stream) in file.streams.iter().enumerate() {
            if !matches!(stream.codec, ts::Codec::Mpeg1Video | ts::Codec::Mpeg2Video) || stream.units.iter().all(|unit| unit.pts.is_some()) {
                continue;
            }
            let header = stream.units.iter().position(|unit| unit.picture.is_some_and(|picture| picture.sequence_header)).and_then(|unit| file.read_unit(&source, index, unit).ok());
            if let Some((rate, progressive)) = header.and_then(|data| frame_rate(&data))
                && let Some((times, fps)) = picture_times(&stream.units, rate, progressive)
            {
                stamps[index] = times.into_iter().map(Some).collect();
                rates[index] = super::snap_rate(fps);
            }
        }
        // Time 0 is the first picture or sound shown, as players and Media Foundation count;
        // pictures decoded before it get negative decoding times.
        let first = |(stream, stamps): (&ts::Stream, &Vec<Option<f64>>)| stream.units.iter().zip(stamps).filter_map(|(unit, pts)| pts.or(unit.dts.map(|dts| dts as f64))).reduce(f64::min);
        let base = file.streams.iter().zip(&stamps).filter_map(first).reduce(f64::min).unwrap_or(0.0);
        let mut tracks = Vec::new();
        let mut times = Vec::new();
        for (index, stream) in file.streams.iter().enumerate() {
            let codec = match &stream.codec {
                ts::Codec::Mpeg1Video | ts::Codec::Mpeg2Video => CodecId::Mpeg2,
                ts::Codec::H264 => CodecId::H264,
                ts::Codec::Hevc => CodecId::Hevc,
                ts::Codec::MpegAudio => CodecId::Mp2,
                ts::Codec::AacAdts | ts::Codec::AacLatm => CodecId::Aac,
                ts::Codec::Ac3 => CodecId::Ac3,
                ts::Codec::Eac3 => CodecId::Eac3,
                ts::Codec::Dts => CodecId::Dts,
                ts::Codec::TrueHd => CodecId::TrueHd,
                ts::Codec::LpcmBluray | ts::Codec::LpcmDvd => CodecId::Pcm,
                ts::Codec::Subtitle(_) => CodecId::Subtitle,
                ts::Codec::Unknown(kind) => CodecId::Other(format!("stream type 0x{kind:02x}")),
            };
            let kind = match stream.kind() {
                ts::Kind::Video => TrackKind::Video,
                ts::Kind::Audio => TrackKind::Audio,
                ts::Kind::Subtitle => TrackKind::Subtitle,
                ts::Kind::Other => TrackKind::Other,
            };
            let stamps = &stamps[index];
            let shown: Vec<f64> = stamps.iter().flatten().take(240).map(|pts| (pts - base) / CLOCK).collect();
            let frame_rate = if kind == TrackKind::Video { rates[index].or_else(|| super::rate_from_times(&shown)) } else { None };
            let step = frame_rate.map_or(0.0, |fps| 1.0 / fps);
            // Units without timestamps follow the one before.
            let mut unit_times = Vec::with_capacity(stream.units.len());
            let (mut last_pts, mut last_dts) = (0.0, 0.0);
            for (unit, pts) in stream.units.iter().zip(stamps) {
                let dts = unit.dts.or(unit.pts).map_or(last_dts + step, |dts| (dts as f64 - base) / CLOCK);
                let pts = pts.map_or(last_pts + step, |pts| (pts - base) / CLOCK);
                unit_times.push((pts, dts));
                (last_pts, last_dts) = (pts, dts);
            }
            let end = unit_times.iter().map(|(pts, _)| *pts).fold(f64::NEG_INFINITY, f64::max);
            // The stream headers carry no picture size: the first sequence header does.
            let ((width, height), pixel_aspect) = if kind == TrackKind::Video {
                (0..stream.units.len().min(8)).find_map(|unit| file.read_unit(&source, index, unit).ok().and_then(|data| picture_shape(&codec, &data))).unwrap_or_default()
            } else {
                Default::default()
            };
            let id = match stream.id {
                ts::StreamId::Pid(pid) => u32::from(pid),
                ts::StreamId::Ps { stream_id, sub_id } => u32::from(stream_id) << 8 | u32::from(sub_id.unwrap_or(0)),
            };
            tracks.push(Track {
                index,
                id,
                kind,
                codec,
                codec_name: stream.codec.name(),
                width,
                height,
                pixel_aspect,
                frame_rate,
                sample_rate: stream.lpcm.map_or(0, |lpcm| lpcm.sample_rate),
                channels: stream.lpcm.map_or(0, |lpcm| lpcm.channels as u16),
                language: stream.language.clone().unwrap_or_default(),
                time_base: (1, 90_000),
                duration: end.is_finite().then_some(end + step).filter(|seconds| *seconds > 0.0),
                ..Track::default()
            });
            times.push(unit_times);
        }
        let duration = tracks.iter().filter_map(|track| track.duration).reduce(f64::max);
        Ok(Self { selected: vec![true; tracks.len()], cursor: vec![0; tracks.len()], source, file, container, tracks, times, duration })
    }
}

/// The frame rate of an MPEG-1/2 sequence header, and whether it holds whole frames only
/// (`progressive_sequence`).
fn frame_rate(data: &[u8]) -> Option<(f64, bool)> {
    let at = data.windows(4).position(|window| window == [0, 0, 1, 0xB3])? + 4;
    let rate = match data.get(at + 3)? & 0x0F {
        1 => 24_000.0 / 1001.0,
        2 => 24.0,
        3 => 25.0,
        4 => 30_000.0 / 1001.0,
        5 => 30.0,
        6 => 50.0,
        7 => 60_000.0 / 1001.0,
        8 => 60.0,
        _ => return None,
    };
    // The sequence extension of MPEG-2 (identifier 1), if one follows.
    let extension = data[at..].windows(6).find(|window| window[..4] == [0, 0, 1, 0xB5] && window[4] >> 4 == 1);
    Some((rate, extension.is_some_and(|window| window[5] & 0x08 != 0)))
}

/// The presentation time (ticks) of every MPEG-1/2 picture of a stream that stamps only some of
/// them, as DVDs do, and the pictures per second. A picture without a stamp is timed from the
/// nearest one that has it: a group numbers its pictures in display order, and their headers
/// say how many fields each is shown for.
fn picture_times(units: &[ts::Unit], rate: f64, progressive: bool) -> Option<(Vec<f64>, f64)> {
    let field = CLOCK / rate / 2.0;
    let pictures: Vec<ts::PictureInfo> = units.iter().map(|unit| unit.picture).collect::<Option<_>>()?;
    let fields = |picture: &ts::PictureInfo| match (picture.repeat_first_field, progressive) {
        (false, _) => 2.0,
        (true, false) => 3.0,
        // Whole frames are repeated once or twice.
        (true, true) => if picture.top_field_first { 6.0 } else { 4.0 },
    };
    let mut times = vec![0.0; units.len()];
    // Where a group without any stamp starts: where the one before ended.
    let mut next = units.iter().filter_map(|unit| unit.pts).min()? as f64;
    let mut from = 0;
    while from < units.len() {
        let to = (from + 1..units.len()).find(|&index| pictures[index].gop).unwrap_or(units.len());
        // The numbers start over after 1023 where no group header restarts them.
        let (mut numbered, mut last) = (Vec::with_capacity(to - from), i64::from(pictures[from].temporal_reference));
        for index in from..to {
            let number = i64::from(pictures[index].temporal_reference);
            last += (number - last + 512).rem_euclid(1024) - 512;
            numbered.push((last, index));
        }
        numbered.sort_unstable();
        let stamp = |index: usize| units[index].pts.map(|pts| pts as f64);
        // Back from the first stamped picture to the start of the group, then on from there.
        let mut before = 0.0;
        let first = numbered.iter().find_map(|&(_, index)| {
            let found = stamp(index);
            before += if found.is_none() { fields(&pictures[index]) * field } else { 0.0 };
            found
        });
        let mut at = first.map_or(next, |first| first - before);
        for (_, index) in numbered {
            times[index] = stamp(index).unwrap_or(at);
            at = times[index] + fields(&pictures[index]) * field;
        }
        next = at;
        from = to;
    }
    let shown: f64 = pictures.iter().map(fields).sum();
    Some((times, 2.0 * rate * pictures.len() as f64 / shown))
}

/// The picture size and the shape of its pixels (width to height, when said).
type Shape = ((u32, u32), Option<(u32, u32)>);

/// The shape of the pictures from an MPEG-2 sequence header or an H.264/HEVC SPS.
fn picture_shape(codec: &CodecId, data: &[u8]) -> Option<Shape> {
    use crate::media::video::nal;
    match codec {
        CodecId::Mpeg2 => {
            let at = data.windows(4).position(|window| window == [0, 0, 1, 0xB3])? + 4;
            let bytes = data.get(at..at + 4)?;
            let (width, height) = (u32::from(bytes[0]) << 4 | u32::from(bytes[1] >> 4), u32::from(bytes[1] & 0x0F) << 8 | u32::from(bytes[2]));
            // MPEG-2, which a sequence extension tells from MPEG-1, gives the shape of the
            // whole picture.
            let extended = data[at..].windows(5).any(|window| window[..4] == [0, 0, 1, 0xB5] && window[4] >> 4 == 1);
            let picture = match bytes[3] >> 4 {
                2 if extended => Some((4, 3)),
                3 if extended => Some((16, 9)),
                4 if extended => Some((221, 100)),
                _ => None,
            };
            Some(((width, height), picture.map(|(across, down)| (across * height, down * width))))
        }
        CodecId::H264 => nal::annex_b(data).into_iter().find_map(nal::h264_sps).map(|sps| ((sps.width, sps.height), sps.pixel_aspect)),
        CodecId::Hevc => nal::annex_b(data).into_iter().find_map(nal::hevc_sps).map(|sps| ((sps.width, sps.height), sps.pixel_aspect)),
        _ => None,
    }
    .filter(|((width, height), _)| *width > 0 && *height > 0)
}

impl Demuxer for Ts {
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
        let next = (0..self.tracks.len())
            .filter(|&stream| self.selected[stream])
            .filter_map(|stream| self.times[stream].get(self.cursor[stream]).map(|(_, dts)| (stream, *dts)))
            .min_by(|a, b| a.1.total_cmp(&b.1));
        let Some((stream, _)) = next else { return Ok(None) };
        let index = self.cursor[stream];
        self.cursor[stream] += 1;
        let data = self.file.read_unit(&self.source, stream, index).map_err(error)?;
        let (pts, dts) = self.times[stream][index];
        let duration = self.tracks[stream].frame_rate.map_or(0.0, |fps| 1.0 / fps);
        let keyframe = self.file.streams[stream].units[index].key;
        Ok(Some(Packet { track: stream, pts, dts: Some(dts), duration, keyframe, data: data.into() }))
    }

    fn seek(&mut self, track: usize, time: f64) -> Result<f64> {
        let units = &self.file.streams.get(track).ok_or_else(|| anyhow!("No stream {track}"))?.units;
        let times = &self.times[track];
        let found = (0..units.len()).rev().find(|&index| units[index].key && times[index].0 <= time + 1e-9).or_else(|| units.iter().position(|unit| unit.key));
        let index = found.unwrap_or(0);
        let (at, dts) = times.get(index).copied().unwrap_or_default();
        for other in 0..self.tracks.len() {
            self.cursor[other] = if other == track { index } else { self.times[other].partition_point(|(_, start)| *start < dts) };
        }
        Ok(at)
    }

    fn duration(&self) -> Option<f64> {
        self.duration
    }

    fn keyframes(&self, track: usize) -> Option<Vec<f64>> {
        let units = &self.file.streams.get(track)?.units;
        let mut times: Vec<f64> = units.iter().zip(&self.times[track]).filter(|(unit, _)| unit.key).map(|(_, (pts, _))| *pts).collect();
        times.sort_by(f64::total_cmp);
        Some(times)
    }
}
