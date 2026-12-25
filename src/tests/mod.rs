//! Cross-module scenario tests, grouped by area. Tests that need private items stay next
//! to the code they test.

mod audio;
mod containers;
mod data;
mod display;
mod engine;
#[cfg(windows)]
mod export;
mod free;
mod hardware;
mod media;
mod multiplayer;
mod pictures;
mod rooms;
mod rules;
mod sound;
mod storage;
mod workflow;
