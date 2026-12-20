//! 插件系统统一错误类型。

use std::io;

/// 插件系统的统一 `Result` 别名。
pub type PluginResult<T> = Result<T, PluginError>;

/// 插件系统所有可恢复错误的统一类型。
///
/// 宿主侧永远不把底层 `wasmtime` 的错误直接抛给调用方，而是映射到本枚举中的
/// 语义化变体，便于上层（清单校验、动作面板、运维中心）做稳定的错误分流。
#[derive(Debug, thiserror::Error)]
pub enum PluginError {
    /// 清单（`plugin.toml`）缺失、无法解析或字段非法。
    #[error("插件清单错误：{0}")]
    Manifest(String),

    /// 插件 ID 与路径不一致，或 ID 格式非法。
    #[error("插件 ID 非法：{0}")]
    InvalidId(String),

    /// 插件版本不是合法 `semver`，或与宿主 `api_version` 不兼容。
    #[error("插件版本不兼容：{0}")]
    Version(String),

    /// 组件字节缺失、损坏，或与 `arke:plugin` 契约不匹配。
    #[error("插件组件无效：{0}")]
    InvalidComponent(String),

    /// 组件缺少宿主要求的导出（例如 `init`）。
    #[error("插件缺少必需导出：{0}")]
    MissingExport(String),

    /// 插件越权访问未授权的路径、域名或能力，被沙箱拒绝。
    #[error("权限拒绝：{0}")]
    PermissionDenied(String),

    /// 插件执行超过调用时限（epoch 超时）。
    #[error("插件执行超时：{0}")]
    Timeout(String),

    /// 插件调用被外部取消令牌中断。
    #[error("插件调用已取消：{0}")]
    Cancelled(String),

    /// 插件内存、表或实例数超过限额。
    #[error("插件资源超限：{0}")]
    ResourceLimit(String),

    /// 插件主动返回业务错误（例如 `init` 返回 `err`）。
    #[error("插件返回错误：{0}")]
    Guest(String),

    /// 插件执行触发 WebAssembly trap。
    #[error("插件执行 trap：{0}")]
    Trap(String),

    /// 插件命中熔断器，短时间内被拒绝执行。
    #[error("插件已熔断：{0}")]
    CircuitOpen(String),

    /// 底层 `wasmtime`/`wasmtime-wasi` 引擎错误。
    #[error("插件引擎错误：{0}")]
    Engine(String),

    /// 本地文件系统 / IO 错误。
    #[error("插件 IO 错误：{0}")]
    Io(#[from] io::Error),
}
