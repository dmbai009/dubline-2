//! Frame-accurate random access to the video track of a file, over a demuxer and a decoder
//! [`Chain`].
//!
//! [`Player::frame_at`] returns the frame shown at a time: the one whose presentation time is
//! at or before it, until the next one's. Moving forward a little decodes on from where the
//! decoder is; moving back, or past a keyframe, seeks to the keyframe at or before the time
//! and decodes forward, leaving out the frames before it. When a decoder fails, the next
//! backend of the chain takes over from the last keyframe and the frames already passed are
//! skipped.
use super::chain::{Backend, Chain, Factory, default_factories};
use super::{VideoDecoder, VideoFrame, convert, square_size};
use crate::media::demux::{self, Container, Demuxer, Track, TrackKind};
use crate::media::{Frame, VideoInfo};
use anyhow::{Context, Result};
use std::collections::VecDeque;
use std::path::Path;

/// A newer request made [`Player::frame_at`] stop early (see [`Player::set_interrupt`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Interrupted;

impl std::fmt::Display for Interrupted {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("The frame request was replaced by a newer one")
    }
}

impl std::error::Error for Interrupted {}

/// Moving forward by more than this without a keyframe index seeks instead.
const FORWARD_LIMIT: f64 = 2.0;
/// Seeking is worth it once a keyframe lies this far past the current frame.
const KEYFRAME_GAIN: f64 = 0.3;

pub struct Player {
    demuxer: Box<dyn Demuxer>,
    track: Track,
    chain: Chain,
    info: VideoInfo,
    keyframes: Option<Vec<f64>>,
    /// Frames decoded but not reached yet.
    ahead: VecDeque<VideoFrame>,
    /// The frame handed out or passed last; the decoder is past it.
    current: Option<VideoFrame>,
    /// The demuxer and decoder follow on from `current` (false before the first seek).
    in_sync: bool,
    /// The demuxer has no more packets and the decoder was flushed.
    ended: bool,
    /// The keyframe time decoding started from.
    started_at: f64,
    /// The time asked for by the last seek (an unindexed file may start well before it).
    sought: f64,
    /// After a fallback: frames up to this time were handed out already.
    skip_until: Option<f64>,
    /// The time of the last frame [`Player::next_frame`] handed out.
    delivered: Option<f64>,
    interrupt: Option<Box<dyn Fn() -> bool + Send>>,
    /// The last RGBA conversion, handed out again for the same frame and size.
    last_rgba: Option<(f64, (usize, usize), Frame)>,
    /// The last picture turned upright by the time it is shown at, handed out again likewise.
    last_turned: Option<VideoFrame>,
}

impl Player {
    /// Opens the video track of a file with the default backends.
    pub fn open(path: &Path) -> Result<Self> {
        Self::with_factories(path, default_factories())
    }

    pub fn with_factories(path: &Path, factories: Vec<Factory>) -> Result<Self> {
        Self::from_demuxer(demux::open(path)?, factories)
    }

    /// Plays the default (else first) video track of `demuxer`.
    pub fn from_demuxer(mut demuxer: Box<dyn Demuxer>, factories: Vec<Factory>) -> Result<Self> {
        let (track, info) = describe(&mut *demuxer)?;
        // Without an index an AVI only starts over from its first picture.
        let start = || (demuxer.container() == Container::Avi).then(|| vec![0.0]);
        let keyframes = demuxer.keyframes(track.index).filter(|times| !times.is_empty()).or_else(start);
        let chain = Chain::open(&track, factories)?;
        Ok(Self {
            demuxer,
            track,
            chain,
            info,
            keyframes,
            ahead: VecDeque::new(),
            current: None,
            in_sync: false,
            ended: false,
            started_at: 0.0,
            sought: 0.0,
            skip_until: None,
            delivered: None,
            interrupt: None,
            last_rgba: None,
            last_turned: None,
        })
    }

    pub fn info(&self) -> VideoInfo {
        self.info
    }

    pub fn track(&self) -> &Track {
        &self.track
    }

    /// The backend decoding now.
    pub fn backend(&self) -> Option<Backend> {
        self.chain.backend()
    }

    /// The name of the decoder in use.
    pub fn decoder_name(&self) -> String {
        self.chain.name()
    }

    /// Makes [`Player::frame_at`] stop with [`Interrupted`] once `interrupt` returns true
    /// (checked between packets), keeping its position for the next request.
    pub fn set_interrupt(&mut self, interrupt: Box<dyn Fn() -> bool + Send>) {
        self.interrupt = Some(interrupt);
    }

    /// Moves to the keyframe at or before `time`.
    fn seek(&mut self, time: f64) -> Result<()> {
        self.chain.reset_for_seek();
        self.ahead.clear();
        self.current = None;
        // Delivery and fallback bookkeeping describe the previous decoding
        // run. The first packet after a rewind may itself require a fallback.
        self.delivered = None;
        self.skip_until = None;
        self.ended = false;
        self.in_sync = false;
        self.sought = time;
        self.started_at = self.demuxer.seek(self.track.index, time)?;
        self.in_sync = true;
        Ok(())
    }

    /// Whether reaching `target` from the current frame is quicker by seeking.
    fn should_seek(&self, target: f64) -> bool {
        if !self.in_sync {
            return true;
        }
        let from = match &self.current {
            Some(current) => {
                // `next_frame` may have read past the frame reached last: what lies between, and
                // at the end everything, only comes again from a keyframe.
                let passed = self.delivered.is_some_and(|delivered| delivered > current.pts + 1e-6 && (self.ended || target + 1e-6 < delivered));
                if passed {
                    return true;
                }
                current.pts
            }
            // Freshly sought or interrupted: decoding goes on from the keyframe, unless
            // `next_frame` read to the end since.
            None if self.ended => return true,
            None => self.started_at,
        };
        if target + 1e-6 < from {
            return true;
        }
        match &self.keyframes {
            Some(keyframes) => keyframes.iter().any(|&key| key > from + KEYFRAME_GAIN && key <= target + 1e-6),
            // Asking again for the same time would only start over.
            None => target - from.max(self.sought) > FORWARD_LIMIT,
        }
    }

    /// The frame shown at `time` (clamped to the video), standing upright.
    pub fn frame_at(&mut self, time: f64) -> Result<VideoFrame> {
        let frame = self.stored_at(time)?;
        Ok(self.upright(frame))
    }

    /// A decoded frame as the file says to show it: turned upright, with the size it has with
    /// square pixels.
    fn upright(&mut self, mut frame: VideoFrame) -> VideoFrame {
        if !self.track.is_shaped() {
            return frame;
        }
        if let Some(last) = &self.last_turned
            && last.pts == frame.pts
        {
            return last.clone();
        }
        let (width, height) = square_size((frame.width as u32, frame.height as u32), self.track.pixel_aspect);
        frame.shown = Some((width as usize, height as usize)).filter(|shown| *shown != (frame.width, frame.height));
        if self.track.turn.is_none() {
            return frame;
        }
        let turned = convert::turned(&frame, self.track.turn);
        self.last_turned = Some(turned.clone());
        turned
    }

    /// [`Player::frame_at`] as the decoder made it.
    fn stored_at(&mut self, time: f64) -> Result<VideoFrame> {
        let fps = f64::from(self.info.fps.max(1.0));
        let target = if time.is_finite() { time.clamp(0.0, (self.info.duration - 0.5 / fps).max(0.0)) } else { 0.0 };
        if let Some(current) = &self.current
            && current.covers(target)
        {
            return Ok(current.clone());
        }
        if self.should_seek(target) {
            self.seek(target)?;
        }
        let mut retried = false;
        loop {
            let Some(frame) = self.next_stored()? else {
                // Past the last frame: it stays on screen.
                return self.current.clone().context("The video has no frames");
            };
            if frame.pts > target + 1e-6 {
                if let Some(current) = &self.current {
                    let current = current.clone();
                    self.delivered = Some(current.pts);
                    self.ahead.push_front(frame);
                    return Ok(current);
                }
                // The keyframe found starts after the target (leading pictures of an open GOP):
                // start from the one before.
                if !retried && self.started_at > 0.0 {
                    retried = true;
                    let earlier = self.started_at;
                    self.seek(earlier - 1e-3)?;
                    if self.started_at < earlier {
                        continue;
                    }
                }
                self.current = Some(frame.clone());
                return Ok(frame);
            }
            let covers = frame.covers(target);
            self.current = Some(frame.clone());
            if covers {
                return Ok(frame);
            }
        }
    }

    /// The next frame in display order from where the player is (the first frame of the file
    /// on the first call), standing upright.
    pub fn next_frame(&mut self) -> Result<Option<VideoFrame>> {
        let frame = self.next_stored()?;
        Ok(frame.map(|frame| self.upright(frame)))
    }

    /// [`Player::next_frame`] as the decoder made it.
    fn next_stored(&mut self) -> Result<Option<VideoFrame>> {
        if !self.in_sync {
            self.seek(0.0)?;
        }
        loop {
            let frame = match self.ahead.pop_front() {
                Some(frame) => Some(frame),
                None => self.chain.receive(),
            };
            if let Some(mut frame) = frame {
                if !frame.pts.is_finite() {
                    frame.pts = self.current.as_ref().map_or(self.started_at, |current| current.end());
                }
                if self.skip_until.is_some_and(|until| frame.pts <= until + 1e-6) {
                    continue;
                }
                self.skip_until = None;
                self.delivered = Some(frame.pts);
                return Ok(Some(frame));
            }
            if self.ended {
                return Ok(None);
            }
            if self.interrupt.as_ref().is_some_and(|interrupted| interrupted()) {
                return Err(Interrupted.into());
            }
            match self.demuxer.read() {
                Ok(Some(packet)) => {
                    if packet.track != self.track.index {
                        continue;
                    }
                    if let Err(error) = self.chain.decode(&packet) {
                        self.fail_over(error)?;
                    }
                }
                // A damaged or cut-off file ends where it can no longer be read.
                Ok(None) | Err(_) => {
                    self.ended = true;
                    if let Err(error) = self.chain.flush() {
                        self.fail_over(error)?;
                    }
                }
            }
        }
    }

    /// Hands decoding to the next backend, which starts again from the keyframe before the
    /// frames already passed.
    fn fail_over(&mut self, error: anyhow::Error) -> Result<()> {
        if error.is::<Interrupted>() {
            return Err(error);
        }
        if let Err(failed) = self.chain.fail_over(&error) {
            // The next request starts at a keyframe again, which may lie behind the damage.
            self.in_sync = false;
            return Err(failed.context(format!("{error:#}")));
        }
        let resume = self.current.as_ref().map(|frame| frame.pts).or(self.delivered);
        let skip = match (self.delivered, resume) {
            (Some(delivered), Some(resume)) => Some(delivered.max(resume)),
            (delivered, resume) => delivered.or(resume),
        };
        let at = resume.unwrap_or(self.started_at);
        let current = self.current.take();
        self.seek(at)?;
        self.current = current;
        self.skip_until = skip;
        Ok(())
    }

    /// The frame shown at `time` as RGBA, scaled down to fit `limit`.
    pub fn rgba_at(&mut self, time: f64, limit: Option<(usize, usize)>) -> Result<Frame> {
        let frame = self.frame_at(time)?;
        let size = fit(frame.shown_size(), limit);
        if let Some((pts, last_size, rgba)) = &self.last_rgba
            && *pts == frame.pts
            && *last_size == size
        {
            return Ok(rgba.clone());
        }
        let rgba = Frame { width: size.0, height: size.1, rgba: convert::to_rgba(&frame, size.0, size.1).into() };
        self.last_rgba = Some((frame.pts, size, rgba.clone()));
        Ok(rgba)
    }
}

/// The video track `demuxer` plays (the default one, else the first) and what the app needs
/// to know about the file, leaving the demuxer at the start with only that track selected.
pub fn describe(demuxer: &mut dyn Demuxer) -> Result<(Track, VideoInfo)> {
    let tracks = demuxer.tracks();
    let mut track = demux::video_track(tracks).context("File has no supported video track")?.clone();
    let has_audio = tracks.iter().any(|track| track.kind == TrackKind::Audio);
    demuxer.select(&[track.index]);
    let measured = measure_rate(demuxer, &track);
    track.frame_rate = match (track.frame_rate, measured) {
        (Some(declared), Some(measured)) if (declared - measured).abs() > measured * 0.05 => Some(measured),
        (declared, measured) => declared.or(measured),
    };
    let fps = track.frame_rate.unwrap_or(25.0);
    let duration = demuxer.duration().or(track.duration).context("The video does not say how long it is")?;
    anyhow::ensure!(
        duration > 0.0 && duration <= crate::model::MAX_DURATION && (1..=16_384).contains(&track.width) && (1..=16_384).contains(&track.height),
        "Unsupported video dimensions or duration"
    );
    let (width, height) = track.shown_size();
    let info = VideoInfo { duration, width, height, fps: fps as f32, has_audio };
    Ok((track, info))
}

/// A size scaled down (never up) to fit `limit`, keeping the aspect ratio.
pub fn fit((width, height): (usize, usize), limit: Option<(usize, usize)>) -> (usize, usize) {
    let Some((max_width, max_height)) = limit else { return (width, height) };
    let scale = (max_width as f64 / width as f64).min(max_height as f64 / height as f64).min(1.0);
    ((scale * width as f64).round().max(1.0) as usize, (scale * height as f64).round().max(1.0) as usize)
}

/// Frames per second from the times of the first packets, leaving the demuxer at the start.
fn measure_rate(demuxer: &mut dyn Demuxer, track: &Track) -> Option<f64> {
    let mut times = Vec::new();
    while times.len() < 48 {
        match demuxer.read() {
            Ok(Some(packet)) if packet.track == track.index => times.push(packet.pts),
            Ok(Some(_)) => {}
            _ => break,
        }
    }
    let rate = demux::rate_from_times(&times);
    let _ = demuxer.seek(track.index, 0.0);
    rate
}

impl crate::media::VideoSource for Player {
    fn info(&self) -> VideoInfo {
        self.info
    }

    fn frame(&mut self, time: f64, limit: Option<(usize, usize)>) -> Result<Frame> {
        self.rgba_at(time, limit)
    }

    fn video_frame(&mut self, time: f64) -> Result<VideoFrame> {
        self.frame_at(time)
    }

    fn set_interrupt(&mut self, interrupt: Box<dyn Fn() -> bool + Send>) {
        Player::set_interrupt(self, interrupt);
    }
}
