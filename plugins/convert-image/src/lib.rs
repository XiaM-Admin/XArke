//! Official Convert Image plugin: converts selected images to the format named by the action id,
//! writing each result beside its source through `create-sibling`.
//!
//! Pure action/path/summary helpers live in [`logic`] so they can be unit tested on the host.

pub mod logic;

#[cfg(target_arch = "wasm32")]
mod guest;