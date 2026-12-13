//! Cross-module scenario tests, grouped by area. Tests that need private items stay next
//! to the code they test.

mod audio;
mod data;
mod display;
mod engine;
#[cfg(windows)]
mod export;
mod free;
mod hardware;
mod media;
mod multiplayer;
mod workflow;
