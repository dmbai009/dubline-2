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
        // Time 0 is the first picture or sound shown, as players and Media Foundation count;
        // pictures decoded before it get negative decoding times.
        let base = file.streams.iter().filter_map(|stream| stream.units.iter().filter_map(|unit| unit.pts.or(unit.dts)).min()).min().unwrap_or(0);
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
            let stamps: Vec<f64> = stream.units.iter().filter_map(|unit| unit.pts).take(240).map(|pts| (pts - base) as f64 / CLOCK).collect();
            let frame_rate = if kind == TrackKind::Video { super::rate_from_times(&stamps) } else { None };
            let step = frame_rate.map_or(0.0, |fps| 1.0 / fps);
            // Units without timestamps follow the one before.
            let mut unit_times = Vec::with_capacity(stream.units.len());
            let (mut last_pts, mut last_dts) = (0.0, 0.0);
            for unit in &stream.units {
                let dts = unit.dts.or(unit.pts).map_or(last_dts + step, |dts| (dts - base) as f64 / CLOCK);
                let pts = unit.pts.map_or(last_pts + step, |pts| (pts - base) as f64 / CLOCK);
                unit_times.push((pts, dts));
                (last_pts, last_dts) = (pts, dts);
            }
            let end = unit_times.iter().map(|(pts, _)| *pts).fold(f64::NEG_INFINITY, f64::max);
            // The stream headers carry no picture size: the first sequence header does.
            let (width, height) = if kind == TrackKind::Video {
                (0..stream.units.len().min(8)).find_map(|unit| file.read_unit(&source, index, unit).ok().and_then(|data| picture_size(&codec, &data))).unwrap_or((0, 0))
            } else {
                (0, 0)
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

/// The picture size from an MPEG-2 sequence header or an H.264/HEVC SPS.
fn picture_size(codec: &CodecId, data: &[u8]) -> Option<(u32, u32)> {
    use crate::media::video::nal;
    match codec {
        CodecId::Mpeg2 => {
            let at = data.windows(4).position(|window| window == [0, 0, 1, 0xB3])? + 4;
            let bytes = data.get(at..at + 3)?;
            Some((u32::from(bytes[0]) << 4 | u32::from(bytes[1] >> 4), u32::from(bytes[1] & 0x0F) << 8 | u32::from(bytes[2])))
        }
        CodecId::H264 => nal::annex_b(data).into_iter().find_map(nal::h264_sps).map(|sps| (sps.width, sps.height)),
        CodecId::Hevc => nal::annex_b(data).into_iter().find_map(nal::hevc_sps).map(|sps| (sps.width, sps.height)),
        _ => None,
    }
    .filter(|(width, height)| *width > 0 && *height > 0)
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
