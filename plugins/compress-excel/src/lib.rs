//! Official Compress Excel plugin: parses the declarative form, reads the selected `.xlsx`
//! through the host, runs the shared compression algorithm and commits the result back.
//!
//! The pure form/preset/summary logic lives in [`logic`] so it can be unit tested on the host.

pub mod logic;

#[cfg(target_arch = "wasm32")]
mod guest;