//! 插件分发所需的网络抽象。
//!
//! `crates/plugins` 不直接依赖宿主（`crates/app`）的 WinHTTP 实现，而是通过
//! [`HttpClient`] trait 注入文本拉取与断点续传下载能力。宿主的真实实现复用
//! `win_http`（系统代理、TLS 与 `Range` 续传），单元测试注入本地 loopback 服务，
//! 保证零外网依赖。

use std::fs::File;

use crate::error::PluginResult;

/// 插件仓库的网络后端，由宿主在运行时注入。
///
/// 实现必须线程安全：网络与磁盘操作可能发生在后台线程。
pub trait HttpClient: Send + Sync {
    /// GET `url` 并返回 UTF-8 正文。
    fn get_text(&self, url: &str) -> PluginResult<String>;

    /// GET `url` 并续写到 `file` 当前末尾之后。
    ///
    /// `progress(done, total)` 在每块数据后回调，`done` 为完整文件已写字节数，
    /// `total` 为服务器声明的总长度（可能为 `None`）。回调返回 `false` 时立即停止
    /// 下载并保留已写入的 `.part` 供下次续传。
    fn download_resumed(
        &self,
        url: &str,
        file: &mut File,
        progress: &mut dyn FnMut(u64, Option<u64>) -> bool,
    ) -> PluginResult<()>;
}
