//! 与平台无关的算法库：供 Arke 桌面应用与官方 WASM 插件共用。
//!
//! 这里只放纯 Rust 库能完成的字节/流处理（`zip`、`image`、`quick-xml`），不依赖 Windows API
//! 或应用层的 UI 状态，所以能编译到 `wasm32-wasip2`。

// Tests may unwrap / panic (the migrated core tests were written that way).
#![cfg_attr(
    test,
    allow(
        clippy::unwrap_used,
        clippy::expect_used,
        clippy::unwrap_in_result,
        clippy::panic,
        reason = "a failing test should stop right there"
    )
)]

pub mod excel_compress;
pub mod image_convert;
