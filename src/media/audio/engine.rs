//! The engine as a [`decode`](crate::media::decode) backend: demuxing and decoding run on a
//! worker thread, the blocks they give are placed on the file's timeline here.
//!
//! Timing follows an edit-list-aware player: the first sample of a track plays at the
//! presentation time of its first packet (MP4 edit lists and Matroska codec delays move it
//! before zero, so the encoder's priming is left out); after it, samples follow each other,
//! and a jump of the packet times past a tenth of a second is filled with silence, one of half
//! a minute or more only when the packets after it go on from there. AVI has no packet times:
//! there the bytes that gave no sound tell how much silence to leave. What lies
//! past an MP4 edit list's end or a Matroska block's discard padding is left out. Sample 0
//! of the output is time 0 of the file, where its video starts.
use super::framing::{Frame, Framer};
use super::{AudioDecoder, Block, Factory, Mix, factories};
use crate::audio::Stereo;
use crate::media::codecs::{self, Codec};
use crate::media::decode::{AudioSource, Outcome, Pick, RATES, Resample, select};
use crate::media::demux::{self, Demuxer, Track, TrackKind};
use crate::media::AudioStream;
use crate::model::MAX_DURATION;
use anyhow::{Result, anyhow};
use crossbeam_channel::{Receiver, RecvTimeoutError, Sender, bounded};
use std::collections::VecDeque;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use std::time::{Duration, Instant};

/// How long opening a file may take: transport streams and Matroska files without an index
/// are read through once.
const OPENING: Duration = Duration::from_secs(120);
/// How long one packet may take to decode before the decoder counts as hung.
const DEADLINE: Duration = Duration::from_secs(20);
/// How long the way to the next packet may take: a sound track that ends before the video, or
/// pauses, can have gigabytes of other tracks behind it on a slow drive.
const READING: Duration = Duration::from_secs(600);
/// Damaged frames in a row after which a decoder that never worked is given up.
const REFUSALS: usize = 16;
/// A jump of the packet times past this many seconds is filled with silence…
const GAP: f64 = 0.1;
/// …unless it is this long and the packets do not bear it out: then the times are broken, not
/// the stream.
const LONGEST_GAP: f64 = 30.0;
/// How many packets after such a jump are looked at.
const FOLLOWING: usize = 16;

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
    /// times hold after the first (AVI counts chunks, which some writers leave empty), and
    /// how long the file lasts.
    Start { codec: Codec, end: Option<f64>, steady: bool, duration: Option<f64> },
    /// Decoded audio; `pts` is the time of its first sample when known, `discard` the seconds
    /// at its end not to play.
    Audio { block: Block, pts: Option<f64>, discard: f64 },
    /// A frame was lost (damaged, or its decoder crashed): the next packet time is followed
    /// closely, so the audio after it keeps its place.
    Lost,
    /// About this many seconds of the track gave no audio before the next block.
    Missing(f64),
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

/// The worker's next event. One that is silent for longer than `quiet` hangs, unless it is
/// still `reading`: that may take up to `longest`.
fn next(received: &Receiver<Event>, quiet: Duration, longest: Duration, reading: &AtomicBool) -> Event {
    let started = Instant::now();
    loop {
        match received.recv_timeout(quiet) {
            Ok(event) => return event,
            Err(RecvTimeoutError::Disconnected) => return Event::Failed("The audio decoder stopped".into()),
            Err(RecvTimeoutError::Timeout) if reading.load(Ordering::Relaxed) && started.elapsed() < longest => {}
            Err(RecvTimeoutError::Timeout) => return Event::Failed("The audio decoder stopped responding".into()),
        }
    }
}

/// [`run`] with these decoders instead of the build's.
fn run_with(path: &Path, pick: Pick, probe: bool, decoders: Option<Vec<Factory>>, sink: &mut dyn FnMut(u32, Stereo) -> Result<()>) -> Result<Outcome> {
    let (events, received) = bounded::<Event>(16);
    let file = path.to_path_buf();
    let reading = Arc::new(AtomicBool::new(false));
    let worker_reading = reading.clone();
    std::thread::Builder::new().name("audio decoder".into()).spawn(move || work(file, pick, decoders, events, &worker_reading))?;
    let mut codec = None;
    let mut timeline = Timeline::default();
    let mut deadline = OPENING;
    loop {
        let event = next(&received, deadline, READING, &reading);
        deadline = DEADLINE;
        match event {
            Event::Start { codec: found, end, steady, duration } => {
                codec = Some(found);
                timeline.end = end;
                timeline.duration = duration;
                timeline.steady = steady;
            }
            Event::Anchor(pts) => timeline.anchor = timeline.anchor.or(Some(pts)),
            Event::Lost => timeline.lost = true,
            Event::Missing(seconds) => timeline.missing += seconds,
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
    /// How long the file lasts, when known.
    duration: Option<f64>,
    /// Whether a jump of the packet times means a gap in the audio.
    steady: bool,
    /// The time the decoder's output starts at, when its first frame gave none.
    anchor: Option<f64>,
    /// Whether a frame was lost since the last block.
    lost: bool,
    /// The seconds before the next block known to have given no audio.
    missing: f64,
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
        // Sound cannot start past the end of the file.
        let latest = self.duration.unwrap_or(MAX_DURATION).min(MAX_DURATION);
        let start = match pts.filter(|pts| pts.is_finite()) {
            // A first time there is as broken as an endless gap.
            Some(pts) if !self.started && pts >= LONGEST_GAP && pts > latest => 0,
            Some(pts) if !self.started => (pts * rate).round() as i64,
            _ if !self.steady => {
                let at = self.position + (self.missing * rate).round() as i64;
                if at as f64 / rate <= latest { at } else { self.position }
            }
            Some(pts) => {
                let at = (pts * rate).round() as i64;
                let gap = (at - self.position) as f64 / rate;
                let least = if self.lost { 1e-3 } else { GAP };
                let real = gap < LONGEST_GAP || gap < self.missing + GAP && pts <= latest;
                if gap > least && real { at } else { self.position }
            }
            None => self.position,
        };
        self.started = true;
        self.lost = false;
        self.missing = 0.0;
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

fn work(path: PathBuf, pick: Pick, decoders: Option<Vec<Factory>>, events: Sender<Event>, reading: &AtomicBool) {
    let outcome = catch_unwind(AssertUnwindSafe(|| decode_track(&path, pick, decoders, &events, reading)));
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

fn decode_track(path: &Path, pick: Pick, decoders: Option<Vec<Factory>>, events: &Sender<Event>, reading: &AtomicBool) -> std::result::Result<(), Stop> {
    let (demuxer, track) = open(path, pick).map_err(|_| Stop::Refused)?;
    let send = |event: Event| events.send(event).map_err(|_| Stop::Gone);
    send(Event::Start { codec: codecs::audio_tag(&track.codec.tag()), end: track.end, steady: steady(demuxer.container()), duration: demuxer.duration() })?;
    let candidates = decoders.unwrap_or_else(|| factories(&track));
    let mut demuxer = Some(demuxer);
    for at in 0..candidates.len() {
        let demuxer = match demuxer.take() {
            Some(demuxer) => demuxer,
            None => {
                reading.store(true, Ordering::Relaxed);
                let again = open(path, pick).map_err(|_| Stop::Refused)?.0;
                reading.store(false, Ordering::Relaxed);
                again
            }
        };
        let mut stream = Stream::new(&track, &candidates[at..], reading, &send);
        match stream.run(demuxer) {
            Err(Stop::Refused) => continue,
            other => return other,
        }
    }
    Err(Stop::Refused)
}

/// Whether the packet times of a container hold after the first (see [`Event::Start`]).
fn steady(container: demux::Container) -> bool {
    container != demux::Container::Avi
}

/// A packet with the seconds at its end not to play.
type Read = Result<Option<(demux::Packet, f64)>>;

/// Whether the packets read `ahead` go on from `pts`. Times are broken one at a time: those after
/// a broken one lie before it.
fn goes_on(pts: f64, ahead: &VecDeque<Read>) -> bool {
    let after: Vec<f64> = ahead.iter().filter_map(|read| Some(read.as_ref().ok()?.as_ref()?.0.pts)).collect();
    after.iter().filter(|next| **next >= pts).count() * 2 > after.len()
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
    /// The last packet time that was not broken.
    clock: Option<f64>,
    /// The last such time of a frame that gave audio.
    heard: Option<f64>,
    /// AVI: where the last decoded frame ends in the track, and the bytes and seconds of the
    /// frames that gave audio.
    decoded: Option<u64>,
    bytes: u64,
    seconds: f64,
    /// Set while the demuxer looks for the next packet.
    reading: &'a AtomicBool,
    send: &'a dyn Fn(Event) -> std::result::Result<(), Stop>,
}

impl<'a> Stream<'a> {
    fn new(track: &'a Track, factories: &'a [Factory], reading: &'a AtomicBool, send: &'a dyn Fn(Event) -> std::result::Result<(), Stop>) -> Self {
        Self { track, factories, current: 0, decoder: None, produced: false, anchored: false, failures: 0, clock: None, heard: None, decoded: None, bytes: 0, seconds: 0.0, reading, send }
    }

    fn read(&self, demuxer: &mut dyn Demuxer) -> Read {
        self.reading.store(true, Ordering::Relaxed);
        let packet = demuxer.read();
        self.reading.store(false, Ordering::Relaxed);
        Ok(packet?.map(|packet| (packet, demuxer.discard_padding())))
    }

    /// Whether the time of a packet holds: it is near the one before it (or the start of the
    /// file), or the packets after it, which this reads `ahead`, go on from there.
    fn holds(&self, pts: f64, demuxer: &mut dyn Demuxer, ahead: &mut VecDeque<Read>) -> bool {
        // Sound to leave out before the start of the file is short.
        if !pts.is_finite() || pts <= -LONGEST_GAP {
            return false;
        }
        if (pts - self.clock.unwrap_or(0.0)).abs() < LONGEST_GAP {
            return true;
        }
        while ahead.len() < FOLLOWING && !matches!(ahead.back(), Some(Ok(None) | Err(_))) {
            ahead.push_back(self.read(demuxer));
        }
        // Nothing speaks against the time of an only packet.
        goes_on(pts, ahead) || self.clock.is_none() && matches!(ahead.front(), Some(Ok(None) | Err(_)))
    }

    fn run(&mut self, mut demuxer: Box<dyn Demuxer>) -> std::result::Result<(), Stop> {
        let steady = steady(demuxer.container());
        let mut framer = Framer::new(self.track, demuxer.container());
        let mut frames = Vec::new();
        let mut ahead = VecDeque::new();
        loop {
            let packet = ahead.pop_front().unwrap_or_else(|| self.read(&mut *demuxer));
            let (packet, discard) = match packet {
                Ok(Some(packet)) => packet,
                Ok(None) => break,
                // A damaged file ends where its demuxer cannot go on.
                Err(_) if self.produced => break,
                Err(_) => return Err(Stop::Refused),
            };
            let holds = self.holds(packet.pts, &mut *demuxer, &mut ahead);
            if holds {
                self.clock = Some(packet.pts);
            }
            framer.push(&packet.data, if holds { packet.pts } else { f64::NAN }, &mut frames);
            let last = frames.len().saturating_sub(1);
            for (index, frame) in frames.drain(..).enumerate() {
                self.frame(&framer, frame, if index == last { discard } else { 0.0 }, steady)?;
            }
        }
        framer.finish(&mut frames);
        for frame in frames.drain(..) {
            self.frame(&framer, frame, 0.0, steady)?;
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
    fn frame(&mut self, framer: &Framer, frame: Frame, discard: f64, steady: bool) -> std::result::Result<(), Stop> {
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
                let time = frame.pts.filter(|pts| pts.is_finite());
                if !self.anchored
                    && let Some(pts) = time
                {
                    self.anchored = true;
                    if blocks.iter().all(|block| block.frames() == 0) {
                        (self.send)(Event::Anchor(pts))?;
                    }
                }
                if !steady {
                    self.count(&frame, &blocks)?;
                } else if let Some(pts) = time
                    && blocks.iter().any(|block| block.frames() > 0)
                {
                    let missing = pts - self.heard.replace(pts).unwrap_or(0.0);
                    if missing >= LONGEST_GAP {
                        (self.send)(Event::Missing(missing))?;
                    }
                }
                let count = blocks.len();
                let mut pts = time;
                for (index, block) in blocks.into_iter().enumerate() {
                    self.emit(block, pts.take(), if index + 1 == count { discard } else { 0.0 })?;
                }
                Ok(())
            }
            Ok(Err(_)) => {
                // A damaged frame is skipped, as players do, and the audio after it keeps its
                // time, however long the damage lasts.
                self.failures += 1;
                if self.produced {
                    (self.send)(Event::Lost)?;
                }
                if !self.produced && self.failures >= REFUSALS {
                    return Err(Stop::Refused);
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

    /// Tells how much of an AVI track gave no audio before a decoded frame: the bytes between it
    /// and the one decoded before, at the rate of the frames so far.
    fn count(&mut self, frame: &Frame, blocks: &[Block]) -> std::result::Result<(), Stop> {
        let size = frame.bytes.end - frame.bytes.start;
        let skipped = self.decoded.replace(frame.bytes.end).map_or(0, |end| frame.bytes.start - end);
        // Less than a frame is no damage: tags and padding lie between frames too.
        if skipped >= size && self.bytes > 0 {
            (self.send)(Event::Missing(skipped as f64 * self.seconds / self.bytes as f64))?;
        }
        let seconds: f64 = blocks.iter().filter(|block| block.rate > 0).map(|block| block.frames() as f64 / f64::from(block.rate)).sum();
        // The first frames of some codecs only prepare the decoder.
        if seconds > 0.0 || self.produced {
            self.bytes += size;
            self.seconds += seconds;
        }
        Ok(())
    }

    fn emit(&mut self, block: Block, pts: Option<f64>, discard: f64) -> std::result::Result<(), Stop> {
        if block.frames() == 0 || !RATES.contains(&block.rate) {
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

    /// Damaged frames in a row: 16 seconds of AC-3.
    const BREAKS: usize = 500;

    /// Gives 32 ms of full scale for a frame of ones and fails on every other.
    struct Fragile;

    impl AudioDecoder for Fragile {
        fn name(&self) -> &'static str {
            "fragile"
        }
        fn decode(&mut self, frame: &[u8], out: &mut Vec<Block>) -> Result<()> {
            anyhow::ensure!(frame == [1], "damaged");
            out.push(block(32, 1.0));
            Ok(())
        }
    }

    /// Packets of 32 ms each.
    struct Packets {
        track: Track,
        frames: std::vec::IntoIter<u8>,
        read: usize,
    }

    impl Demuxer for Packets {
        fn container(&self) -> demux::Container {
            demux::Container::Matroska
        }
        fn tracks(&self) -> &[Track] {
            std::slice::from_ref(&self.track)
        }
        fn select(&mut self, _: &[usize]) {}
        fn read(&mut self) -> Result<Option<demux::Packet>> {
            let pts = self.read as f64 * 0.032;
            self.read += 1;
            Ok(self.frames.next().map(|frame| demux::Packet { track: 0, pts, dts: None, duration: 0.032, keyframe: true, data: vec![frame].into() }))
        }
        fn seek(&mut self, _: usize, _: f64) -> Result<f64> {
            Ok(0.0)
        }
        fn duration(&self) -> Option<f64> {
            None
        }
        fn keyframes(&self, _: usize) -> Option<Vec<f64>> {
            None
        }
    }

    /// Decodes the packets of a track: what comes out, at which rate, and how the track ended.
    fn listen(track: &Track, decoders: &[Factory], demuxer: Box<dyn Demuxer>) -> (Vec<f32>, u32, std::result::Result<(), Stop>) {
        let mut timeline = Timeline { steady: steady(demuxer.container()), ..Timeline::default() };
        let events = std::cell::RefCell::new(Vec::new());
        let send = |event: Event| {
            events.borrow_mut().push(event);
            Ok(())
        };
        let reading = AtomicBool::new(false);
        let ended = Stream::new(track, decoders, &reading, &send).run(demuxer);
        let mut out = Vec::new();
        for event in events.into_inner() {
            match event {
                Event::Lost => timeline.lost = true,
                Event::Missing(seconds) => timeline.missing += seconds,
                Event::Anchor(pts) => timeline.anchor = timeline.anchor.or(Some(pts)),
                Event::Audio { block, pts, discard } => out.extend(place(&mut timeline, &block, pts, discard)),
                _ => {}
            }
        }
        (out, timeline.rate, ended)
    }

    /// Plays runs of `(good, frames)` through [`Fragile`]: what comes out at 1 kHz, and how
    /// the track ended.
    fn play(runs: &[(bool, usize)]) -> (Vec<f32>, std::result::Result<(), Stop>) {
        let frames: Vec<u8> = runs.iter().flat_map(|(good, count)| std::iter::repeat_n(u8::from(*good), *count)).collect();
        let track = Track { codec: demux::CodecId::Ac3, ..Track::default() };
        let decoders = [Factory { name: "fragile", open: |_| Ok(Box::new(Fragile)) }];
        let (out, _, ended) = listen(&track, &decoders, Box::new(Packets { track: track.clone(), frames: frames.into_iter(), read: 0 }));
        (out, ended)
    }

    /// The samples of runs of sound and silence, 32 for every frame.
    fn sound(runs: &[(bool, usize)]) -> Vec<f32> {
        runs.iter().flat_map(|(good, count)| std::iter::repeat_n(f32::from(u8::from(*good)), count * 32)).collect()
    }

    #[test]
    fn damaged_frames_leave_silence_and_the_rest_keeps_its_time() {
        // At the start, in the middle and at the end (where nothing follows).
        for runs in [&[(false, REFUSALS - 1), (true, 5)][..], &[(true, 10), (false, 1), (true, 5)], &[(true, 10), (false, BREAKS - 1), (true, 5)], &[(true, 10), (false, 3 * BREAKS), (true, 5)]] {
            let (out, ended) = play(runs);
            assert!(ended.is_ok() && out == sound(runs), "{runs:?}: {} samples", out.len());
        }
        let (out, ended) = play(&[(true, 10), (false, 30)]);
        assert!(ended.is_ok() && out == sound(&[(true, 10)]));
        // A decoder that manages none of the first frames is not the right one.
        let (out, ended) = play(&[(false, REFUSALS), (true, 100)]);
        assert!(matches!(ended, Err(Stop::Refused)) && out.is_empty());
    }

    #[test]
    fn a_long_damaged_stretch_keeps_the_sound_before_it() -> Result<()> {
        use filmcraft_matroska as mkv;
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("damaged.mkv");
        let mut spec = mkv::TrackSpec::new(mkv::TrackKind::Audio, "A_AC3");
        spec.audio = Some((48_000.0, 2, None));
        spec.default_duration_ns = Some(32_000_000);
        let mut writer = mkv::MkvWriter::new(std::fs::File::create(&path)?, vec![spec], mkv::MuxOptions::default())?;
        let damaged = 10..10 + BREAKS + 100;
        for index in 0..damaged.end + 5 {
            writer.write_frame(0, index as i64 * 32_000_000, true, &[u8::from(!damaged.contains(&index))], None)?;
        }
        writer.finish()?;
        let fragile = Factory { name: "fragile", open: |_| Ok(Box::new(Fragile)) };
        let mut out = Vec::new();
        let outcome = run_with(&path, Pick::First, false, Some(vec![fragile]), &mut |_, [left, _]| {
            out.push(left);
            Ok(())
        })?;
        assert!(matches!(outcome, Outcome::Decoded(_)), "{outcome:?}");
        assert_eq!(out[..320], sound(&[(true, 10)]));
        assert_eq!(out, sound(&[(true, 10), (false, BREAKS + 100), (true, 5)]), "The sound after it keeps its time");
        Ok(())
    }

    #[test]
    fn a_worker_that_reads_gets_more_time_than_one_that_decodes() {
        let quiet = Duration::from_millis(20);
        for (busy_reading, longest, ends) in [(true, Duration::from_secs(60), true), (true, quiet, false), (false, Duration::from_secs(60), false)] {
            let (events, received) = bounded(1);
            let reading = AtomicBool::new(busy_reading);
            let event = std::thread::scope(|scope| {
                scope.spawn(move || {
                    std::thread::sleep(Duration::from_millis(300));
                    let _ = events.send(Event::End);
                });
                next(&received, quiet, longest, &reading)
            });
            assert_eq!(matches!(event, Event::End), ends, "reading {busy_reading}, at most {longest:?}");
        }
    }

    #[test]
    fn a_rate_change_and_odd_packet_times_keep_the_timeline() {
        let mut timeline = Timeline { steady: true, ..Timeline::default() };
        place(&mut timeline, &block(500, 1.0), Some(0.0), 0.0);
        // Half a second at 1 kHz, then the same track at 2 kHz: no gap, no overlap.
        let faster = Block { rate: 2_000, ..block(500, 0.5) };
        let mut rates = Vec::new();
        timeline
            .place(&faster, Some(0.5), 0.0, &mut |rate, [left, _]| {
                rates.push((rate, left));
                Ok(())
            })
            .unwrap();
        assert_eq!(rates, vec![(2_000, 0.5); 500]);
        assert_eq!((timeline.emitted, timeline.position), (1_500, 1_500));
        // A gap is measured at the new rate: 0.75 s to 1 s is 500 samples.
        let gap = place(&mut timeline, &faster, Some(1.0), 0.0);
        assert_eq!((gap.len(), gap[499], gap[500]), (1_000, 0.0, 0.5));

        // Times that jump back, overlap or leap over half a minute are broken: the sound goes on.
        let mut timeline = Timeline { steady: true, ..Timeline::default() };
        place(&mut timeline, &block(100, 1.0), Some(0.0), 0.0);
        for pts in [Some(0.05), Some(-5.0), Some(0.0), Some(40.0), Some(1e6), Some(f64::NAN), Some(f64::INFINITY), None] {
            assert_eq!(place(&mut timeline, &block(100, 1.0), pts, 0.0), [1.0; 100], "{pts:?}");
        }
        assert_eq!(timeline.emitted, 900);
        // Just under half a minute is a gap.
        assert_eq!(place(&mut timeline, &block(100, 1.0), Some(30.8), 0.0).len(), 29_900 + 100);
        // A first time the file cannot have is broken; one within it, or a little late, is not.
        for (duration, pts, silence) in [(Some(90.0), 360_000.0, 0), (None, 360_000.0, 0), (Some(90.0), 60.0, 60_000), (Some(5.0), 10.0, 10_000)] {
            let mut late = Timeline { duration, ..Timeline::default() };
            assert_eq!(place(&mut late, &block(100, 1.0), Some(pts), 0.0).len(), silence + 100, "{pts} of {duration:?}");
        }
        // Blocks without a rate or channels are nothing.
        assert!(place(&mut timeline, &Block { rate: 0, ..block(5, 1.0) }, None, 0.0).is_empty());
        assert!(place(&mut timeline, &Block::default(), None, 0.0).is_empty());
    }

    /// A long track of real packets whose times go on through a zero-filled hole.
    struct Holed {
        container: demux::Container,
        track: Track,
        packets: Vec<(Vec<u8>, f64)>,
        read: usize,
    }

    impl Demuxer for Holed {
        fn container(&self) -> demux::Container {
            self.container
        }
        fn tracks(&self) -> &[Track] {
            std::slice::from_ref(&self.track)
        }
        fn select(&mut self, _: &[usize]) {}
        fn read(&mut self) -> Result<Option<demux::Packet>> {
            let next = self.packets.get(self.read).cloned();
            self.read += 1;
            Ok(next.map(|(data, pts)| demux::Packet { track: 0, pts, dts: None, duration: 0.0, keyframe: true, data: data.into() }))
        }
        fn seek(&mut self, _: usize, _: f64) -> Result<f64> {
            Ok(0.0)
        }
        fn duration(&self) -> Option<f64> {
            None
        }
        fn keyframes(&self, _: usize) -> Option<Vec<f64>> {
            None
        }
    }

    #[test]
    fn sound_after_a_zero_filled_hole_keeps_its_time() -> Result<()> {
        let mut wrong = Vec::new();
        for (name, hole) in ["ac3_51.mkv", "eac3_51.mp4", "dts_51.mkv", "truehd_51.mkv", "aac.mp4", "aac_51.mkv", "he_aac.m4a", "mp2_mono.mkv", "opus.webm", "vorbis.webm", "flac.mkv", "alac.mov", "ac3.ts", "aac.ts", "mp2.ts", "ac3.avi", "mp3.avi"].into_iter().flat_map(|name| [(name, 3.0), (name, 40.0)]) {
            let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/media").join(name);
            let (mut demuxer, track) = open(&path, Pick::First)?;
            let mut clip = Vec::new();
            while let Ok(Some(packet)) = demuxer.read() {
                clip.push((packet.data.to_vec(), packet.pts));
            }
            let step = (clip[clip.len() - 1].1 - clip[0].1) / (clip.len() - 1) as f64;
            let length = step * clip.len() as f64;
            // The clip, a hole of the same packets zeroed, the clip again.
            let holes = (hole / length).ceil() as usize;
            let mut packets = Vec::new();
            for round in 0..holes + 2 {
                for (data, pts) in &clip {
                    let data = if round == 0 || round == holes + 1 { data.clone() } else { vec![0; data.len()] };
                    packets.push((data, pts - clip[0].1 + round as f64 * length));
                }
            }
            let holed = Holed { container: demuxer.container(), track: track.clone(), packets, read: 0 };
            let (out, rate, ended) = listen(&track, &factories(&track), Box::new(holed));
            let seconds = out.len() as f64 / f64::from(rate.max(1));
            let expected = length * (holes + 2) as f64;
            if ended.is_err() || (seconds - expected).abs() > 0.2 {
                wrong.push(format!("{name}: {seconds:.2} s of {expected:.2} s"));
            }
        }
        assert!(wrong.is_empty(), "The sound after the hole comes too early: {wrong:#?}");
        Ok(())
    }

    /// Packets of 32 ms with these times, without damage.
    fn timed(times: &[f64]) -> usize {
        let track = Track { codec: demux::CodecId::Ac3, ..Track::default() };
        let packets = times.iter().map(|pts| (vec![1], *pts)).collect();
        let decoders = [Factory { name: "fragile", open: |_| Ok(Box::new(Fragile)) }];
        let (out, _, ended) = listen(&track, &decoders, Box::new(Holed { container: demux::Container::Matroska, track: track.clone(), packets, read: 0 }));
        assert!(ended.is_ok() && out.iter().filter(|sample| **sample == 1.0).count() == times.len() * 32, "{times:?}");
        out.len()
    }

    #[test]
    fn a_long_jump_of_the_times_counts_when_the_packets_go_on_from_it() {
        let run = |from: f64, count: usize| (0..count).map(move |index| from + index as f64 * 0.032);
        // A track that pauses for 100 seconds, or starts after as many.
        assert_eq!(timed(&run(0.0, 20).chain(run(100.0, 20)).collect::<Vec<_>>()), 100_640);
        assert_eq!(timed(&run(100.0, 20).collect::<Vec<_>>()), 100_640);
        assert_eq!(timed(&[100.0]), 100_032);
        // One broken time at the start, inside or at the end, before zero too.
        for at in [0, 10, 39] {
            for broken in [36_000.0, 1e9, -36_000.0, f64::NAN] {
                let mut times: Vec<f64> = run(0.0, 40).collect();
                times[at] = broken;
                assert_eq!(timed(&times), 40 * 32, "{broken} at {at}");
            }
        }
        // Sound that starts late behind a broken time.
        assert_eq!(timed(&[36_000.0].into_iter().chain(run(50.0, 20)).collect::<Vec<_>>()), 50_640);
        // No file lasts longer than a day.
        assert_eq!(timed(&run(0.0, 20).chain(run(360_000.0, 20)).collect::<Vec<_>>()), 40 * 32);
    }

    /// An unfinished recording (no declared duration) with one broken first time.
    #[test]
    fn a_broken_first_time_in_an_unfinished_recording_is_not_silence() -> Result<()> {
        use filmcraft_matroska as mkv;
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("live.mkv");
        let mut spec = mkv::TrackSpec::new(mkv::TrackKind::Audio, "A_AC3");
        spec.audio = Some((48_000.0, 2, None));
        spec.default_duration_ns = Some(32_000_000);
        let mut writer = mkv::MkvWriter::new(std::fs::File::create(&path)?, vec![spec], mkv::MuxOptions::default())?;
        writer.write_frame(0, 10 * 3_600 * 1_000_000_000, true, &[1], None)?;
        for index in 1..100i64 {
            writer.write_frame(0, index * 32_000_000, true, &[1], None)?;
        }
        writer.finish()?;
        let mut bytes = std::fs::read(&path)?;
        // The Duration element becomes an unknown one, as if it had never been written.
        let at = bytes.windows(3).position(|window| window == [0x44, 0x89, 0x88]).expect("a duration");
        bytes[at + 1] = 0x8A;
        std::fs::write(&path, bytes)?;
        let fragile = Factory { name: "fragile", open: |_| Ok(Box::new(Fragile)) };
        let mut out = 0u64;
        run_with(&path, Pick::First, false, Some(vec![fragile]), &mut |_, _| {
            out += 1;
            Ok(())
        })?;
        assert!(out < 60_000, "{} hours of sound from three seconds", out as f64 / 3_600_000.0);
        Ok(())
    }
}
