//! AVI and OpenDML AVI through `filmcraft-avi`. Chunk `i` of a video stream is frame `i`:
//! its time is `(start + i) × scale / rate`, empty chunks (dropped frames) included.
use super::{CodecId, Container, Demuxer, Packet, PcmFormat, Source, Track, TrackKind};
use anyhow::{Result, anyhow};
use filmcraft_avi as avi;

pub(super) struct Avi {
    source: Source,
    file: avi::AviFile,
    tracks: Vec<Track>,
    selected: Vec<bool>,
    cursor: Vec<usize>,
    /// Start time of every chunk of every stream, in seconds.
    times: Vec<Vec<f64>>,
    duration: Option<f64>,
}

fn error(error: avi::Error) -> anyhow::Error {
    anyhow!("AVI: {error}")
}

impl Avi {
    pub fn open(source: Source) -> Result<Self> {
        let file = avi::open(&source).map_err(error)?;
        let mut tracks = Vec::new();
        let mut times = Vec::new();
        for (index, stream) in file.streams.iter().enumerate() {
            let rate = f64::from(stream.rate.max(1)) / f64::from(stream.scale.max(1));
            let start = f64::from(stream.start) / rate;
            let mut track = Track { index, id: index as u32, time_base: (u64::from(stream.scale.max(1)), u64::from(stream.rate.max(1))), ..Track::default() };
            let mut chunk_times = Vec::with_capacity(stream.chunks.len());
            match stream.kind {
                avi::StreamKind::Video => {
                    track.kind = TrackKind::Video;
                    if let Some(video) = &stream.video {
                        track.codec = if video.is_rgb() { CodecId::Other("rgb".into()) } else { CodecId::from_fourcc(video.compression) };
                        track.codec_name = String::from_utf8_lossy(&video.compression).trim_matches(['\0', ' ']).to_owned();
                        track.width = video.width.unsigned_abs();
                        track.height = video.height.unsigned_abs();
                        track.private = video.extra.clone();
                    }
                    if matches!(&track.codec, CodecId::Other(name) if name.is_empty()) {
                        track.codec = CodecId::from_fourcc(stream.handler);
                    }
                    track.decode_order_times = true;
                    track.frame_rate = super::snap_rate(rate);
                    chunk_times.extend((0..stream.chunks.len()).map(|frame| start + frame as f64 / rate));
                }
                avi::StreamKind::Audio => {
                    track.kind = TrackKind::Audio;
                    if let Some(audio) = &stream.audio {
                        track.codec = CodecId::from_format_tag(audio.format_tag);
                        track.codec_name = format!("0x{:04x}", audio.format_tag);
                        track.sample_rate = audio.sample_rate;
                        track.channels = audio.channels;
                        track.private = audio.extra.clone();
                        track.pcm = wave_pcm(audio);
                    }
                    // Fixed-size samples (PCM) count bytes; others count one block per chunk. Empty
                    // chunks (writers leave them where the video waits) hold no time.
                    let mut position = 0u64;
                    for chunk in &stream.chunks {
                        chunk_times.push(start + position as f64 / rate);
                        position += if stream.sample_size > 0 { u64::from(chunk.size / stream.sample_size) } else { u64::from(chunk.size > 0) };
                    }
                }
                avi::StreamKind::Other(_) => track.codec = CodecId::Unknown,
            }
            if let Some(name) = &stream.name {
                track.name = name.clone();
            }
            let length = f64::from(stream.length) / rate;
            let end = chunk_times.last().map(|last| last + if track.kind == TrackKind::Video { 1.0 / rate } else { 0.0 });
            track.duration = (length > 0.0).then_some(start + length).or(end).filter(|seconds| *seconds > 0.0);
            super::check_size(&track)?;
            tracks.push(track);
            times.push(chunk_times);
        }
        let duration = tracks.iter().filter(|track| track.kind == TrackKind::Video).find_map(|track| track.duration).or_else(|| tracks.iter().filter_map(|track| track.duration).reduce(f64::max));
        Ok(Self { selected: vec![true; tracks.len()], cursor: vec![0; tracks.len()], source, file, tracks, times, duration })
    }
}

/// The sample layout of a WAVE format that holds PCM (`WAVE_FORMAT_EXTENSIBLE` names its
/// own format in the first two bytes of its sub-format GUID).
fn wave_pcm(format: &avi::WaveFormat) -> Option<PcmFormat> {
    let tag = match format.format_tag {
        0xFFFE => u16::from_le_bytes([*format.extra.get(6)?, *format.extra.get(7)?]),
        tag => tag,
    };
    let bits = match format.bits_per_sample {
        0 => (format.block_align / format.channels.max(1)) * 8,
        bits => bits.div_ceil(8) * 8,
    };
    match tag {
        1 => Some(PcmFormat { bits, float: false, big_endian: false, signed: bits > 8 }),
        3 => Some(PcmFormat { bits, float: true, big_endian: false, signed: true }),
        _ => None,
    }
}

impl Demuxer for Avi {
    fn container(&self) -> Container {
        Container::Avi
    }

    fn tracks(&self) -> &[Track] {
        &self.tracks
    }

    fn select(&mut self, tracks: &[usize]) {
        self.selected = (0..self.tracks.len()).map(|index| tracks.contains(&index)).collect();
    }

    fn read(&mut self) -> Result<Option<Packet>> {
        loop {
            let next = (0..self.tracks.len())
                .filter(|&stream| self.selected[stream])
                .filter_map(|stream| self.file.streams[stream].chunks.get(self.cursor[stream]).map(|chunk| (stream, chunk.offset)))
                .min_by_key(|(_, offset)| *offset);
            let Some((stream, _)) = next else { return Ok(None) };
            let index = self.cursor[stream];
            self.cursor[stream] += 1;
            let chunk = self.file.streams[stream].chunks[index];
            // An empty video chunk repeats the previous frame.
            if chunk.size == 0 {
                continue;
            }
            let data = self.file.read_chunk(&self.source, stream, index).map_err(error)?;
            let times = &self.times[stream];
            let pts = times[index];
            let duration = times.get(index + 1).map_or(0.0, |next| next - pts);
            let keyframe = chunk.key || !self.file.streams[stream].keyframes_known && index == 0;
            return Ok(Some(Packet { track: stream, pts, dts: Some(pts), duration, keyframe, data: data.into() }));
        }
    }

    fn seek(&mut self, track: usize, time: f64) -> Result<f64> {
        let stream = self.file.streams.get(track).ok_or_else(|| anyhow!("No stream {track}"))?;
        let times = &self.times[track];
        let known = stream.keyframes_known;
        let is_key = |index: usize| stream.chunks[index].size > 0 && (if known { stream.chunks[index].key } else { index == 0 });
        let found = (0..stream.chunks.len()).rev().find(|&index| times[index] <= time + 1e-9 && is_key(index)).or_else(|| (0..stream.chunks.len()).find(|&index| is_key(index)));
        let index = found.unwrap_or(0);
        let at = times.get(index).copied().unwrap_or(0.0);
        for other in 0..self.tracks.len() {
            self.cursor[other] = if other == track { index } else { self.times[other].partition_point(|start| *start < at) };
        }
        Ok(at)
    }

    fn duration(&self) -> Option<f64> {
        self.duration
    }

    fn keyframes(&self, track: usize) -> Option<Vec<f64>> {
        let stream = self.file.streams.get(track)?;
        if !stream.keyframes_known {
            return None;
        }
        Some(stream.chunks.iter().zip(&self.times[track]).filter(|(chunk, _)| chunk.key && chunk.size > 0).map(|(_, time)| *time).collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wave_formats_name_their_samples() {
        let wave = |format_tag, bits_per_sample, block_align, extra: &[u8]| {
            wave_pcm(&avi::WaveFormat { format_tag, channels: 2, sample_rate: 48_000, avg_bytes_per_sec: 0, block_align, bits_per_sample, extra: extra.to_vec() })
                .map(|format| (format.bits, format.float, format.signed, format.big_endian))
        };
        // Eight bits are unsigned, more are signed.
        assert_eq!(wave(1, 8, 2, &[]), Some((8, false, false, false)));
        assert_eq!(wave(1, 16, 4, &[]), Some((16, false, true, false)));
        assert_eq!(wave(1, 24, 6, &[]), Some((24, false, true, false)));
        assert_eq!(wave(1, 32, 8, &[]), Some((32, false, true, false)));
        assert_eq!(wave(3, 32, 8, &[]), Some((32, true, true, false)));
        assert_eq!(wave(3, 64, 16, &[]), Some((64, true, true, false)));
        // Twenty bits fill three bytes, and a missing depth follows from the block.
        assert_eq!(wave(1, 20, 6, &[]), Some((24, false, true, false)));
        assert_eq!(wave(1, 0, 4, &[]), Some((16, false, true, false)));
        // WAVE_FORMAT_EXTENSIBLE: valid bits, speakers, then the format it extends.
        let extensible = |tag: u8| [&[24, 0, 3, 0, 0, 0, tag, 0, 0, 0, 0, 0, 0x10, 0][..], &[0x80, 0, 0, 0xAA, 0, 0x38, 0x9B, 0x71]].concat();
        assert_eq!(wave(0xFFFE, 24, 6, &extensible(1)), Some((24, false, true, false)));
        assert_eq!(wave(0xFFFE, 32, 8, &extensible(3)), Some((32, true, true, false)));
        assert_eq!(wave(0xFFFE, 32, 8, &extensible(0x55)), None);
        assert_eq!(wave(0xFFFE, 32, 8, &[24, 0, 3]), None);
        assert_eq!(wave(0x55, 0, 1, &[]), None);
    }
}
