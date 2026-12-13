//! Which decoder plays a track: backends in order of preference, each allowed to refuse a
//! track when opening (codec, profile, size, no device) or to fail later, in which case the
//! next one takes over ([`Chain::fail_over`]; the [`super::Player`] then decodes again from
//! the last keyframe).
//!
//! Hardware backends plug in through [`default_factories`]: add a [`Factory`] for
//! [`Backend::Nvdec`] or [`Backend::D3d11va`] before the others.
use super::guard::{DEADLINE, Guarded};
use super::{VideoDecoder, VideoFrame};
use crate::media::demux::{Packet, Track};
use anyhow::{Result, anyhow};
use std::sync::Arc;
use std::time::Duration;

/// Where decoding happens.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Backend {
    /// NVIDIA's video decoder (not built yet).
    Nvdec,
    /// Direct3D 11 video decoding on any GPU (not built yet).
    D3d11va,
    /// The decoders Windows has (and its Store extensions add), as Media Foundation transforms.
    MediaFoundation,
    /// The decoders built into the app (see the `sw-*` features).
    Software,
}

/// Opens a decoder of one backend for a track, or refuses it.
pub type Opener = Arc<dyn Fn(&Track) -> Result<Box<dyn VideoDecoder>> + Send + Sync>;

/// A backend with the function that opens its decoders.
#[derive(Clone)]
pub struct Factory {
    pub backend: Backend,
    pub open: Opener,
}

impl Factory {
    pub fn new(backend: Backend, open: impl Fn(&Track) -> Result<Box<dyn VideoDecoder>> + Send + Sync + 'static) -> Self {
        Self { backend, open: Arc::new(open) }
    }

    /// The in-app software decoders.
    pub fn software() -> Self {
        Self::new(Backend::Software, super::software::open)
    }

    /// The Media Foundation decoder transforms of Windows.
    #[cfg(windows)]
    pub fn media_foundation() -> Self {
        Self::new(Backend::MediaFoundation, super::mf::open)
    }
}

impl std::fmt::Debug for Factory {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Factory({:?})", self.backend)
    }
}

/// The backends tried for every track, best first. Hardware decoders, once they exist, go
/// before these two. Software comes before Media Foundation: its pictures are exact and its
/// behaviour is the same on every PC; Windows takes the codecs a build leaves out.
pub fn default_factories() -> Vec<Factory> {
    let mut factories = vec![Factory::software()];
    #[cfg(windows)]
    factories.push(Factory::media_foundation());
    factories
}

/// The decoder of one track, with the backends still left to fall back on.
pub struct Chain {
    track: Track,
    factories: Vec<Factory>,
    /// The factory the next fallback tries.
    next: usize,
    current: Option<(Backend, Guarded)>,
    failures: Vec<String>,
    deadline: Duration,
}

impl Chain {
    /// Opens the first backend that takes the track.
    pub fn open(track: &Track, factories: Vec<Factory>) -> Result<Self> {
        Self::with_deadline(track, factories, DEADLINE)
    }

    /// Like [`Chain::open`], with a custom per-call deadline for the watchdog.
    pub fn with_deadline(track: &Track, factories: Vec<Factory>, deadline: Duration) -> Result<Self> {
        let mut chain = Self { track: track.clone(), factories, next: 0, current: None, failures: Vec::new(), deadline };
        chain.open_next()?;
        Ok(chain)
    }

    fn open_next(&mut self) -> Result<()> {
        self.current = None;
        while let Some(factory) = self.factories.get(self.next).cloned() {
            self.next += 1;
            let opened = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| (factory.open)(&self.track)))
                .unwrap_or_else(|_| Err(anyhow!("crashed while opening")))
                .and_then(|decoder| Guarded::new(decoder, self.deadline));
            match opened {
                Ok(decoder) => {
                    self.current = Some((factory.backend, decoder));
                    return Ok(());
                }
                Err(error) => self.failures.push(format!("{:?}: {error:#}", factory.backend)),
            }
        }
        Err(anyhow!("No decoder can play this {} video ({})", self.track.codec.tag(), self.failures.join("; ")))
    }

    /// The backend decoding now.
    pub fn backend(&self) -> Option<Backend> {
        self.current.as_ref().map(|(backend, _)| *backend)
    }

    /// Gives up the current decoder after `error` and opens the next backend.
    pub fn fail_over(&mut self, error: &anyhow::Error) -> Result<()> {
        if let Some((backend, decoder)) = &self.current {
            self.failures.push(format!("{backend:?} ({}): {error:#}", decoder.name()));
        }
        self.open_next()
    }

    /// Why earlier backends gave up.
    pub fn failures(&self) -> &[String] {
        &self.failures
    }

    fn decoder(&mut self) -> Result<&mut Guarded> {
        match &mut self.current {
            Some((_, decoder)) => Ok(decoder),
            None => Err(anyhow!("No decoder left for this video")),
        }
    }
}

impl VideoDecoder for Chain {
    fn name(&self) -> String {
        self.current.as_ref().map_or_else(|| "none".into(), |(_, decoder)| decoder.name())
    }

    fn decode(&mut self, packet: &Packet) -> Result<()> {
        self.decoder()?.decode(packet)
    }

    fn flush(&mut self) -> Result<()> {
        self.decoder()?.flush()
    }

    fn receive(&mut self) -> Option<VideoFrame> {
        self.current.as_mut()?.1.receive()
    }

    fn reset_for_seek(&mut self) {
        if let Some((_, decoder)) = &mut self.current {
            decoder.reset_for_seek();
        }
    }
}
