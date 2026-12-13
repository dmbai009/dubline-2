//! Cross-module scenario tests, grouped by area. Tests that need private items stay next
//! to the code they test.

mod data;
mod engine;
#[cfg(windows)]
mod export;
mod free;
mod media;
mod multiplayer;
mod workflow;
