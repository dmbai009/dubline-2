//! The engine as a [`decode`](crate::media::decode) backend: demuxing and decoding run on a
//! worker thread, the blocks they give are placed on the file's timeline here.
//!
//! Timing follows an edit-list-aware player: the first sample of a track plays at the
//! presentation time of its first packet (MP4 edit lists and Matroska codec delays move it
//! before zero, so the encoder's priming is left out); after it, samples follow each other,
//! and a jump of the packet times past a tenth of a second is filled with silence. What lies
//! past an MP4 edit list's end or a Matroska block's discard padding is left out. Sample 0
//! of the output is time 0 of the file, where its video starts.
use super::framing::{Frame, Framer};
use super::{AudioDecoder, Block, Factory, Mix, factories};
use crate::audio::Stereo;
use crate::media::codecs::{self, Codec};
use crate::media::decode::{AudioSource, Outcome, Pick, Resample, select};
use crate::media::demux::{self, Demuxer, Track, TrackKind};
use crate::media::AudioStream;
use anyhow::{Result, anyhow};
use crossbeam_channel::{RecvTimeoutError, Sender, bounded};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::time::Duration;

/// How long opening a file may take: transport streams and Matroska files without an index
/// are read through once.
const OPENING: Duration = Duration::from_secs(120);
/// How long one packet may take to decode before the decoder counts as hung.
const DEADLINE: Duration = Duration::from_secs(20);
/// Damaged frames in a row after which a decoder that never worked is given up.
const REFUSALS: usize = 16;
/// Damaged frames in a row after which a stream counts as ending there.
const BREAKS: usize = 500;
/// A jump of the packet times past this many seconds is filled with silence…
const GAP: f64 = 0.1;
/// …unless it is this long: then the times are broken, not the stream.
const LONGEST_GAP: f64 = 30.0;

/// The in-app demuxers and decoders.
pub struct Engine;

impl AudioSource for Engine {
    fn name(&self) -> &'static str {
        "in-app decoders"
    }

    fn streams(&self, path: &Path) -> Result<Vec<AudioStream>> {
        let demuxer = demux::open(path)?;
        Ok(audio_streams(demuxer.tracks(), demuxer.container()))
    }

    fn supports(&self, path: &Path, pick: Pick) -> Outcome {
        run(path, pick, true, &mut |_, _| Ok(())).unwrap_or(Outcome::Unsupported(None))
    }

    fn decode(&self, path: &Path, pick: Pick, consume: &mut dyn FnMut(Stereo) -> Result<()>) -> Result<Outcome> {
        let mut resample = Resample::new();
        let outcome = run(path, pick, false, &mut |rate, frame| resample.push(rate, frame, consume))?;
        Ok(match outcome {
            Outcome::Decoded(_) => {
                resample.finish(consume)?;
                Outcome::Decoded(resample.written)
            }
            refused => refused,
        })
    }
}

/// Decodes a track to stereo at its own sample rate: `sink` gets the rate and every frame,
/// the first one at time 0 of the file.
pub fn decode_native(path: &Path, pick: Pick, sink: &mut dyn FnMut(u32, Stereo) -> Result<()>) -> Result<Outcome> {
    run(path, pick, false, sink)
}

/// The audio tracks of a file, with what the container says about them.
fn audio_streams(tracks: &[Track], container: demux::Container) -> Vec<AudioStream> {
    tracks
        .iter()
        .filter(|track| track.kind == TrackKind::Audio)
        .enumerate()
        .map(|(index, track)| AudioStream {
            stream: index as u32,
            id: track.id,
            index,
            language: if track.language.eq_ignore_ascii_case("und") { String::new() } else { track.language.clone() },
            label: name(track, container),
            codec: track.codec.tag(),
            channels: track.channels,
        })
        .collect()
}

/// The track's name, leaving out the handler names MP4 writers put in every file.
fn name(track: &Track, container: demux::Container) -> String {
    let name = track.name.trim();
    let generic = matches!(container, demux::Container::Mp4 | demux::Container::QuickTime) && {
        let lower = name.to_ascii_lowercase();
        lower.contains("handler") || lower.starts_with("core media") || lower.starts_with("iso media") || lower.contains("gpac") || lower == "sound"
    };
    if generic { String::new() } else { name.to_owned() }
}

/// What the worker tells.
enum Event {
    /// The track was found: its codec, where its presentation ends and whether its packet
    /// times hold after the first (AVI counts chunks, which some writers leave empty).
    Start { codec: Codec, end: Option<f64>, steady: bool },
    /// Decoded audio; `pts` is the time of its first sample when known, `discard` the seconds
    /// at its end not to play.
    Audio { block: Block, pts: Option<f64>, discard: f64 },
    /// A frame was lost (damaged, or its decoder crashed): the next packet time is followed
    /// closely, so the audio after it keeps its place.
    Lost,
    /// The decoder took a first frame without giving audio for it (Vorbis): its output starts
    /// at that frame's time all the same.
    Anchor(f64),
    /// No decoder of this build could decode the track.
    Refused,
    /// The stream broke off after decoding started.
    Failed(String),
    End,
}

/// Decodes a track (or only its first block, to `probe` it), handing native-rate stereo
/// frames to `sink`.
fn run(path: &Path, pick: Pick, probe: bool, sink: &mut dyn FnMut(u32, Stereo) -> Result<()>) -> Result<Outcome> {
    run_with(path, pick, probe, None, sink)
}

/// [`run`] with these decoders instead of the build's.
fn run_with(path: &Path, pick: Pick, probe: bool, decoders: Option<Vec<Factory>>, sink: &mut dyn FnMut(u32, Stereo) -> Result<()>) -> Result<Outcome> {
    let (events, received) = bounded::<Event>(16);
    let file = path.to_path_buf();
    std::thread::Builder::new().name("audio decoder".into()).spawn(move || work(file, pick, decoders, events))?;
    let mut codec = None;
    let mut timeline = Timeline::default();
    let mut deadline = OPENING;
    loop {
        let event = match received.recv_timeout(deadline) {
            Ok(event) => event,
            Err(RecvTimeoutError::Disconnected) => Event::Failed("The audio decoder stopped".into()),
            Err(RecvTimeoutError::Timeout) => Event::Failed("The audio decoder stopped responding".into()),
        };
        deadline = DEADLINE;
        match event {
            Event::Start { codec: found, end, steady } => {
                codec = Some(found);
                timeline.end = end;
                timeline.steady = steady;
            }
            Event::Anchor(pts) => timeline.anchor = timeline.anchor.or(Some(pts)),
            Event::Lost => timeline.lost = true,
            Event::Audio { block, pts, discard } => {
                if probe && block.frames() > 0 {
                    return Ok(Outcome::Decoded(0));
                }
                timeline.place(&block, pts, discard, sink)?;
            }
            Event::End => break,
            Event::Refused => return Ok(Outcome::Unsupported(codec)),
            // Before the first sample another backend may still manage; after it the
            // track is what decoded.
            Event::Failed(_) if timeline.emitted == 0 => return Ok(Outcome::Unsupported(codec)),
            Event::Failed(error) => return Err(anyhow!(error)),
        }
    }
    if timeline.emitted == 0 {
        return Ok(Outcome::Unsupported(codec));
    }
    Ok(Outcome::Decoded(timeline.emitted as u64))
}

/// Places decoded blocks on the file's timeline.
#[derive(Default)]
struct Timeline {
    rate: u32,
    /// The time of the decoder's next sample, in samples at `rate` (negative before zero).
    position: i64,
    /// Whether the first block was placed.
    started: bool,
    /// Samples handed on (the next one is at this time).
    emitted: i64,
    end: Option<f64>,
    /// Whether a jump of the packet times means a gap in the audio.
    steady: bool,
    /// The time the decoder's output starts at, when its first frame gave none.
    anchor: Option<f64>,
    /// A frame went missing since the last block.
    lost: bool,
    mix: Option<Mix>,
}

impl Timeline {
    fn place(&mut self, block: &Block, pts: Option<f64>, discard: f64, sink: &mut dyn FnMut(u32, Stereo) -> Result<()>) -> Result<()> {
        let channels = block.layout.len();
        if block.rate == 0 || channels == 0 {
            return Ok(());
        }
        if block.rate != self.rate {
            if self.rate > 0 {
                let scale = f64::from(block.rate) / f64::from(self.rate);
                self.position = (self.position as f64 * scale).round() as i64;
                self.emitted = (self.emitted as f64 * scale).round() as i64;
            }
            self.rate = block.rate;
        }
        if self.mix.as_ref().is_none_or(|mix| mix.layout() != block.layout) {
            self.mix = Some(Mix::new(&block.layout));
        }
        let rate = f64::from(self.rate);
        let pts = if self.started { pts } else { self.anchor.or(pts) };
        let start = match pts.filter(|pts| pts.is_finite()) {
            Some(pts) if !self.started => (pts * rate).round() as i64,
            Some(_) if !self.steady => self.position,
            Some(pts) => {
                let at = (pts * rate).round() as i64;
                let gap = (at - self.position) as f64 / rate;
                let least = if self.lost { 1e-3 } else { GAP };
                if gap > least && gap < LONGEST_GAP { at } else { self.position }
            }
            None => self.position,
        };
        self.started = true;
        self.lost = false;
        let frames = block.frames().saturating_sub((discard * rate).round().max(0.0) as usize);
        self.position = start + frames as i64;
        let end = self.end.map_or(i64::MAX, |end| (end * rate).round() as i64);
        let Some(mix) = &self.mix else { return Ok(()) };
        for (index, frame) in block.samples.chunks_exact(channels).take(frames).enumerate() {
            let at = start + index as i64;
            if at < self.emitted {
                continue;
            }
            if at >= end {
                break;
            }
            while self.emitted < at {
                sink(self.rate, [0.0; 2])?;
                self.emitted += 1;
            }
            sink(self.rate, mix.apply(frame))?;
            self.emitted += 1;
        }
        Ok(())
    }
}

/// Why the worker stopped early.
enum Stop {
    Refused,
    Failed(String),
    /// Nobody listens any more.
    Gone,
}

fn work(path: PathBuf, pick: Pick, decoders: Option<Vec<Factory>>, events: Sender<Event>) {
    let outcome = catch_unwind(AssertUnwindSafe(|| decode_track(&path, pick, decoders, &events)));
    let event = match outcome {
        Ok(Ok(())) => Event::End,
        Ok(Err(Stop::Refused)) => Event::Refused,
        Ok(Err(Stop::Failed(error))) => Event::Failed(error),
        Ok(Err(Stop::Gone)) => return,
        Err(_) => Event::Failed("The audio decoder crashed".into()),
    };
    let _ = events.send(event);
}

/// The demuxer of a file and the track `pick` chooses.
fn open(path: &Path, pick: Pick) -> Result<(Box<dyn Demuxer>, Track)> {
    let mut demuxer = demux::open(path)?;
    let tracks: Vec<(u32, bool)> = demuxer.tracks().iter().map(|track| (track.id, track.kind == TrackKind::Audio)).collect();
    let at = select(&tracks, pick).ok_or_else(|| anyhow!("The file has no such audio track"))?;
    let track = demuxer.tracks()[at].clone();
    demuxer.select(&[track.index]);
    Ok((demuxer, track))
}

fn decode_track(path: &Path, pick: Pick, decoders: Option<Vec<Factory>>, events: &Sender<Event>) -> std::result::Result<(), Stop> {
    let (demuxer, track) = open(path, pick).map_err(|_| Stop::Refused)?;
    let send = |event: Event| events.send(event).map_err(|_| Stop::Gone);
    let steady = demuxer.container() != demux::Container::Avi;
    send(Event::Start { codec: codecs::audio_tag(&track.codec.tag()), end: track.end, steady })?;
    let candidates = decoders.unwrap_or_else(|| factories(&track));
    let mut demuxer = Some(demuxer);
    for at in 0..candidates.len() {
        let demuxer = match demuxer.take() {
            Some(demuxer) => demuxer,
            None => open(path, pick).map_err(|_| Stop::Refused)?.0,
        };
        let mut stream = Stream { track: &track, factories: &candidates[at..], current: 0, decoder: None, produced: false, anchored: false, failures: 0, send: &send };
        match stream.run(demuxer) {
            Err(Stop::Refused) => continue,
            other => return other,
        }
    }
    Err(Stop::Refused)
}

/// One pass over the packets of a track with a decoder (and the ones after it in the list
/// when it crashes once audio came out).
struct Stream<'a> {
    track: &'a Track,
    factories: &'a [Factory],
    current: usize,
    decoder: Option<Box<dyn AudioDecoder>>,
    produced: bool,
    /// Whether the decoder took a frame yet.
    anchored: bool,
    failures: usize,
    send: &'a dyn Fn(Event) -> std::result::Result<(), Stop>,
}

impl Stream<'_> {
    fn run(&mut self, mut demuxer: Box<dyn Demuxer>) -> std::result::Result<(), Stop> {
        let mut framer = Framer::new(self.track, demuxer.container());
        let mut frames = Vec::new();
        loop {
            let packet = match demuxer.read() {
                Ok(Some(packet)) => packet,
                Ok(None) => break,
                // A damaged file ends where its demuxer cannot go on.
                Err(_) if self.produced => break,
                Err(_) => return Err(Stop::Refused),
            };
            let discard = demuxer.discard_padding();
            framer.push(&packet.data, packet.pts, &mut frames);
            let last = frames.len().saturating_sub(1);
            for (index, frame) in frames.drain(..).enumerate() {
                self.frame(&framer, frame, if index == last { discard } else { 0.0 })?;
            }
        }
        framer.finish(&mut frames);
        for frame in frames.drain(..) {
            self.frame(&framer, frame, 0.0)?;
        }
        if let Some(decoder) = &mut self.decoder {
            let mut blocks = Vec::new();
            if let Ok(Ok(())) = catch_unwind(AssertUnwindSafe(|| decoder.flush(&mut blocks))) {
                for block in blocks {
                    self.emit(block, None, 0.0)?;
                }
            }
        }
        if self.produced { Ok(()) } else { Err(Stop::Refused) }
    }

    /// Decodes one frame; a decoder that keeps failing before any audio came out is refused
    /// (the next one gets the whole track), one that crashes later is replaced.
    fn frame(&mut self, framer: &Framer, frame: Frame, discard: f64) -> std::result::Result<(), Stop> {
        if self.decoder.is_none() {
            let mut track = self.track.clone();
            if track.private.is_empty()
                && let Some(config) = framer.config()
            {
                track.private = config.to_vec();
            }
            let factory = self.factories[self.current];
            match catch_unwind(AssertUnwindSafe(|| (factory.open)(&track))) {
                Ok(Ok(decoder)) => self.decoder = Some(decoder),
                _ if !self.produced => return Err(Stop::Refused),
                _ => return Err(Stop::Failed(format!("The {} decoder could not start again", factory.name))),
            }
        }
        let Some(decoder) = &mut self.decoder else { return Ok(()) };
        let mut blocks = Vec::new();
        match catch_unwind(AssertUnwindSafe(|| decoder.decode(&frame.data, &mut blocks))) {
            Ok(Ok(())) => {
                self.failures = 0;
                if !self.anchored
                    && let Some(pts) = frame.pts
                {
                    self.anchored = true;
                    if blocks.iter().all(|block| block.frames() == 0) {
                        (self.send)(Event::Anchor(pts))?;
                    }
                }
                let count = blocks.len();
                let mut pts = frame.pts;
                for (index, block) in blocks.into_iter().enumerate() {
                    self.emit(block, pts.take(), if index + 1 == count { discard } else { 0.0 })?;
                }
                Ok(())
            }
            Ok(Err(_)) => {
                // A damaged frame is skipped, as players do, and the audio after it keeps its
                // time.
                self.failures += 1;
                if self.produced {
                    (self.send)(Event::Lost)?;
                }
                if !self.produced && self.failures >= REFUSALS {
                    return Err(Stop::Refused);
                }
                if self.failures >= BREAKS {
                    return Err(Stop::Failed("The audio track is damaged".into()));
                }
                Ok(())
            }
            Err(_) => {
                if !self.produced {
                    return Err(Stop::Refused);
                }
                // The decoder's state is lost: carry on with the next decoder (or a fresh one).
                self.decoder = None;
                self.current = (self.current + 1).min(self.factories.len() - 1);
                self.failures += 1;
                (self.send)(Event::Lost)
            }
        }
    }

    fn emit(&mut self, block: Block, pts: Option<f64>, discard: f64) -> std::result::Result<(), Stop> {
        if block.frames() == 0 {
            return Ok(());
        }
        self.produced = true;
        (self.send)(Event::Audio { block, pts, discard })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::media::audio::layout::wave;

    fn block(frames: usize, value: f32) -> Block {
        Block { rate: 1_000, layout: wave(1), samples: vec![value; frames] }
    }

    fn place(timeline: &mut Timeline, block: &Block, pts: Option<f64>, discard: f64) -> Vec<f32> {
        let mut out = Vec::new();
        timeline
            .place(block, pts, discard, &mut |_, [left, _]| {
                out.push(left);
                Ok(())
            })
            .unwrap();
        out
    }

    #[test]
    fn places_audio_on_the_file_timeline() {
        // Priming before zero is left out; then samples follow each other.
        let mut timeline = Timeline::default();
        assert_eq!(place(&mut timeline, &block(10, 1.0), Some(-0.004), 0.0).len(), 6);
        assert_eq!(place(&mut timeline, &block(10, 1.0), Some(0.0061), 0.0).len(), 10);
        assert_eq!(timeline.emitted, 16);
        // A track that starts late starts with silence.
        let mut late = Timeline { steady: true, ..Timeline::default() };
        let out = place(&mut late, &block(4, 1.0), Some(0.003), 0.0);
        assert_eq!(out, [0.0, 0.0, 0.0, 1.0, 1.0, 1.0, 1.0]);
        // A gap in the times is filled; a small jitter is not.
        let out = place(&mut late, &block(2, 1.0), Some(0.2), 0.0);
        assert_eq!(out.len(), 2 + 200 - 7);
        // The end of the presentation and the discard padding cut the tail.
        let mut cut = Timeline { end: Some(0.012), ..Timeline::default() };
        assert_eq!(place(&mut cut, &block(10, 1.0), Some(0.0), 0.0).len(), 10);
        assert_eq!(place(&mut cut, &block(10, 1.0), None, 0.0).len(), 2);
        let mut padded = Timeline::default();
        assert_eq!(place(&mut padded, &block(10, 1.0), Some(0.0), 0.004).len(), 6);
        // After a lost frame even a short gap keeps the audio after it in place; AVI times
        // count for the first block only.
        let mut lost = Timeline { steady: true, ..Timeline::default() };
        place(&mut lost, &block(10, 1.0), Some(0.0), 0.0);
        lost.lost = true;
        assert_eq!(place(&mut lost, &block(10, 1.0), Some(0.02), 0.0).len(), 20);
        let mut avi = Timeline::default();
        place(&mut avi, &block(10, 1.0), Some(0.0), 0.0);
        assert_eq!(place(&mut avi, &block(10, 1.0), Some(0.5), 0.0).len(), 10);
    }

    /// A decoder that panics on its `after`-th frame and gives silence before.
    struct Crashing {
        frames: usize,
        after: usize,
    }

    impl AudioDecoder for Crashing {
        fn name(&self) -> &'static str {
            "crashing"
        }
        fn decode(&mut self, _: &[u8], out: &mut Vec<Block>) -> Result<()> {
            self.frames += 1;
            if self.frames > self.after {
                panic!("decoder bug");
            }
            out.push(Block { rate: 48_000, layout: wave(2), samples: vec![0.0; 2048] });
            Ok(())
        }
    }

    fn decode_with(decoders: Vec<Factory>) -> Result<(Outcome, usize)> {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/media/aac.mp4");
        let mut frames = 0;
        let outcome = run_with(&path, Pick::First, false, Some(decoders), &mut |_, _| {
            frames += 1;
            Ok(())
        })?;
        Ok((outcome, frames))
    }

    #[cfg(feature = "sw-symphonia")]
    #[test]
    fn a_decoder_that_crashes_hands_over_to_the_next() -> Result<()> {
        let at_once = Factory { name: "crashing", open: |_| Ok(Box::new(Crashing { frames: 0, after: 0 })) };
        let later = Factory { name: "crashing later", open: |_| Ok(Box::new(Crashing { frames: 0, after: 20 })) };
        let symphonia = factories(&Track { codec: demux::CodecId::Aac, private: vec![0x11, 0x90], ..Track::default() });
        // Before any audio came out the next decoder decodes the whole track…
        let (outcome, frames) = decode_with([vec![at_once], symphonia.clone()].concat())?;
        assert!(matches!(outcome, Outcome::Decoded(72_000)) && frames == 72_000, "{outcome:?} {frames}");
        // …after it, from where the first one stopped, and the track keeps its length.
        let (outcome, frames) = decode_with([vec![later], symphonia].concat())?;
        assert!(matches!(outcome, Outcome::Decoded(72_000)) && frames == 72_000, "{outcome:?} {frames}");
        // With no decoder left the track is refused, so another backend can try.
        assert!(matches!(decode_with(vec![at_once])?.0, Outcome::Unsupported(Some(_))));
        Ok(())
    }

    #[test]
    fn names_tracks_without_the_writers_handler_names() {
        let track = |name: &str| Track { kind: TrackKind::Audio, name: name.into(), ..Track::default() };
        assert_eq!(name(&track("SoundHandler"), demux::Container::Mp4), "");
        assert_eq!(name(&track("Core Media Audio"), demux::Container::QuickTime), "");
        assert_eq!(name(&track("Director's commentary"), demux::Container::Mp4), "Director's commentary");
        assert_eq!(name(&track("SoundHandler"), demux::Container::Matroska), "SoundHandler");
    }
}
