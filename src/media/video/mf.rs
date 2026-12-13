//! Media Foundation decoder transforms as a backend.
use super::VideoDecoder;
use crate::media::demux::Track;
use anyhow::{Result, bail};

pub fn open(track: &Track) -> Result<Box<dyn VideoDecoder>> {
    bail!("Media Foundation has no decoder for {}", track.codec.tag())
}
