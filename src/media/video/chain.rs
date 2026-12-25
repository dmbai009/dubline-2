//! Which decoder plays a track: backends in order of preference, each allowed to refuse a
//! track when opening (codec, profile, size, no device) or to fail later, in which case the
//! next one takes over ([`Chain::fail_over`]; the [`super::Player`] then decodes again from
//! the last keyframe).
//!
//! The graphics card decodes first when hardware decoding is allowed ([`factories`],
//! [`set_hardware`]): NVIDIA's decoder, then Windows' decoders on any card, then the in-app
//! software decoders, then Windows' decoders on the processor.
use super::guard::{DEADLINE, Guarded};
use super::{VideoDecoder, VideoFrame};
use crate::media::demux::{Packet, Track};
use anyhow::{Result, anyhow};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

/// Where decoding happens.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Backend {
    /// NVIDIA's video decoder on GeForce, Quadro and RTX cards, with its own bitstream parser
    /// (see `nvdec.rs`).
    Nvdec,
    /// Direct3D 11 video decoding on any card with the app's own bitstream parsers. Not built:
    /// Windows' decoders on the graphics card ([`Backend::MediaFoundationGpu`]) cover AMD and
    /// Intel cards today. Doing it in-app would need a parser per codec filling the DXVA
    /// picture parameters, slice controls and reference lists (an H.264 prototype on BSD-3
    /// parsers decoded bit for bit at about 900 fps for 1080p).
    D3d11va,
    /// The decoders of Windows (and of its Store extensions) on the graphics card, through a
    /// Direct3D 11 device: AMD, Intel and NVIDIA cards alike.
    MediaFoundationGpu,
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

    /// The Media Foundation decoder transforms of Windows on the graphics card.
    #[cfg(windows)]
    pub fn media_foundation_gpu() -> Self {
        Self::new(Backend::MediaFoundationGpu, super::mf::open_gpu)
    }

    /// NVIDIA's video decoder.
    #[cfg(windows)]
    pub fn nvdec() -> Self {
        Self::new(Backend::Nvdec, super::nvdec::open)
    }
}

impl std::fmt::Debug for Factory {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Factory({:?})", self.backend)
    }
}

/// Whether the graphics card may decode (the Acceleration setting: off means the processor).
static HARDWARE: AtomicBool = AtomicBool::new(true);

/// Allows or forbids decoding on the graphics card for the decoders opened from now on.
pub fn set_hardware(allowed: bool) {
    HARDWARE.store(allowed, Ordering::Relaxed);
}

/// Whether decoders opened now may use the graphics card.
pub fn hardware_allowed() -> bool {
    HARDWARE.load(Ordering::Relaxed)
}

/// The backends tried for every track, best first, with the graphics card when
/// [`set_hardware`] allows it.
pub fn default_factories() -> Vec<Factory> {
    factories(true)
}

/// The backends tried for every track, best first. With `hardware` (and [`set_hardware`]
/// allowing it): NVIDIA's decoder when the PC has an NVIDIA card, then Windows' decoders on
/// the graphics card. Each refuses a track it cannot decode exactly, so the software decoders
/// come next: their pictures are exact and their behaviour is the same on every PC. Windows'
/// decoders on the processor take the codecs a build leaves out.
pub fn factories(hardware: bool) -> Vec<Factory> {
    let mut factories = Vec::new();
    #[cfg(windows)]
    if hardware && hardware_allowed() {
        if super::nvdec::available() {
            factories.push(Factory::nvdec());
        }
        factories.push(Factory::media_foundation_gpu());
    }
    #[cfg(not(windows))]
    let _ = hardware;
    factories.push(Factory::software());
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
    /// The factory whose decoder showed pictures last, with the failures known then.
    proven: Option<(usize, usize)>,
    deadline: Duration,
}

impl Chain {
    /// Opens the first backend that takes the track.
    pub fn open(track: &Track, factories: Vec<Factory>) -> Result<Self> {
        Self::with_deadline(track, factories, DEADLINE)
    }

    /// Like [`Chain::open`], with a custom per-call deadline for the watchdog.
    pub fn with_deadline(track: &Track, factories: Vec<Factory>, deadline: Duration) -> Result<Self> {
        let mut chain = Self { track: track.clone(), factories, next: 0, current: None, failures: Vec::new(), proven: None, deadline };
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
        let frame = self.current.as_mut()?.1.receive()?;
        self.proven = Some((self.next - 1, self.failures.len()));
        Some(frame)
    }

    fn reset_for_seek(&mut self) {
        if let Some((_, decoder)) = &mut self.current {
            decoder.reset_for_seek();
        } else if let Some((factory, failures)) = self.proven {
            // The last decoder gave up on a damaged part; it may well play another.
            self.next = factory;
            self.failures.truncate(failures);
            let _ = self.open_next();
        }
    }
}
