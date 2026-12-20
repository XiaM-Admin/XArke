//! 权限范围、路径防护与资源限额：插件沙箱的纯逻辑部分。

use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use wasmtime::ResourceLimiter;
use wasmtime_wasi::{FsPerms, WasiCtx};

use crate::error::{PluginError, PluginResult};
use crate::manifest::Permissions;

/// 默认线性内存上限（128 MiB）。
pub const DEFAULT_MEMORY_LIMIT: usize = 128 * 1024 * 1024;
/// `high_memory` 权限下的线性内存上限（512 MiB）。
pub const HIGH_MEMORY_LIMIT: usize = 512 * 1024 * 1024;
/// 默认单插件实例允许的 WebAssembly 实例数。
pub const DEFAULT_INSTANCE_LIMIT: usize = 10_000;
/// 默认单插件实例允许的表数量。
pub const DEFAULT_TABLE_LIMIT: usize = 10_000;
/// 默认单插件实例允许的内存数量。
pub const DEFAULT_MEMORY_COUNT_LIMIT: usize = 10_000;

/// 一次插件调用可用的能力子集（动态范围）。
///
/// 与清单中的静态 [`Permissions`] 不同，本结构体由宿主在每次调用前根据
/// 清单权限与用户选中的文件临时构造，是文件/域名拦截的唯一依据。
#[derive(Debug, Clone, Default)]
#[allow(clippy::struct_excessive_bools, reason = "能力开关为独立的 deny-by-default 布尔项，保持与清单权限一一对应")]
pub struct ScopedCap {
    /// 已授权的可读绝对路径（规范化后）。
    pub fs_read: Vec<PathBuf>,
    /// 已授权的可写绝对路径（规范化后）。
    pub fs_write: Vec<PathBuf>,
    /// 是否允许在授权文件旁创建同名兄弟文件。
    pub fs_create_sibling: bool,
    /// 是否允许枚举目录。
    pub fs_read_dir: bool,
    /// 是否允许读写系统剪贴板。
    pub clipboard: bool,
    /// 是否允许系统通知。
    pub notify: bool,
    /// 是否允许插件私有持久化存储。
    pub storage: bool,
    /// 允许访问的 HTTPS 域名白名单（仅裸主机名）。
    pub net_hosts: Vec<String>,
}

impl ScopedCap {
    /// 由清单静态权限构造一次调用的默认能力范围。
    ///
    /// 文件读写路径保持为空，需由宿主按用户选择逐次补充。
    #[must_use]
    pub fn from_permissions(permissions: &Permissions) -> Self {
        Self {
            fs_create_sibling: permissions.fs_create_sibling,
            fs_read_dir: permissions.fs_read_dir,
            clipboard: permissions.clipboard,
            notify: permissions.notify,
            storage: permissions.storage,
            net_hosts: permissions.net_hosts.clone(),
            ..Self::default()
        }
    }

    /// 判断给定（规范化后的）路径是否落在任一授权可读路径内。
    #[must_use]
    pub fn allows_read(&self, path: &Path) -> bool {
        self.fs_read.iter().any(|granted| path.starts_with(granted))
    }

    /// 判断给定（规范化后的）路径是否落在任一授权可写路径内。
    #[must_use]
    pub fn allows_write(&self, path: &Path) -> bool {
        self.fs_write.iter().any(|granted| path.starts_with(granted))
    }

    /// 判断给定的裸主机名是否在域名白名单内（大小写不敏感精确匹配）。
    #[must_use]
    pub fn allows_host(&self, host: &str) -> bool {
        self.net_hosts
            .iter()
            .any(|granted| granted.eq_ignore_ascii_case(host))
    }
}

/// 规范化一个必须已存在的路径（跟随符号链接、折叠 `.`/`..`）。
pub fn canonicalize_existing(path: &Path) -> PluginResult<PathBuf> {
    Ok(path.canonicalize()?)
}

/// 将 `rel` 约束在 `root` 之内并返回规范化后的绝对路径。
///
/// 纯词法解析 `..` 与 `.`，不要求目标路径存在；一旦规范化结果逃逸出
/// `root` 即返回 [`PluginError::PermissionDenied`]，用于拦截路径穿越与符号
/// 链接逃逸（符号链接由后续 `canonicalize_existing` 再校验一次）。
pub fn resolve_within(root: &Path, rel: &Path) -> PluginResult<PathBuf> {
    let root = canonicalize_existing(root)?;
    let joined = if rel.is_absolute() {
        rel.to_path_buf()
    } else {
        root.join(rel)
    };
    let normalized = normalize_lexically(&joined);
    if normalized.starts_with(&root) {
        Ok(normalized)
    } else {
        Err(PluginError::PermissionDenied(format!(
            "路径 `{}` 逃逸出授权根目录 `{}`",
            rel.display(),
            root.display()
        )))
    }
}

/// 校验插件私有存储键，返回可安全拼接的相对路径。
///
/// 拒绝空键、`.`、`..`、路径分隔符与盘符，避免存储键逃逸出插件私有目录。
pub fn sanitize_storage_key(key: &str) -> PluginResult<PathBuf> {
    let key = key.trim();
    if key.is_empty() {
        return Err(PluginError::PermissionDenied("存储键不能为空".to_owned()));
    }
    if key == "." || key == ".." {
        return Err(PluginError::PermissionDenied(format!(
            "存储键 `{key}` 非法"
        )));
    }
    let bad = key
        .chars()
        .any(|c| matches!(c, '/' | '\\' | ':' | '\0') || c.is_control());
    let has_parent = key
        .split(['/', '\\'])
        .any(|seg| seg == ".." || seg == ".");
    if bad || has_parent {
        return Err(PluginError::PermissionDenied(format!(
            "存储键 `{key}` 包含路径分隔符或 `..`"
        )));
    }
    Ok(PathBuf::from(key))
}

/// 校验单个文件名（不含路径分隔符、控制字符与非法字符），返回原样文件名。
pub fn sanitize_file_name(name: &str) -> PluginResult<String> {
    let name = name.trim();
    if name.is_empty() || name == "." || name == ".." {
        return Err(PluginError::PermissionDenied(
            "文件名不能为空或为 `.`/`..`".to_owned(),
        ));
    }
    if name.len() > 200 {
        return Err(PluginError::PermissionDenied("文件名过长".to_owned()));
    }
    let bad = name.chars().any(|c| {
        matches!(c, '/' | '\\' | ':' | '\0' | '<' | '>' | '"' | '|' | '?' | '*') || c.is_control()
    });
    if bad || name.ends_with('.') || name.ends_with(' ') {
        return Err(PluginError::PermissionDenied(format!("文件名 `{name}` 非法")));
    }
    Ok(name.to_owned())
}

/// 从 URL 中提取裸主机名（仅接受 `https://`）。
///
/// 严格拒绝包含 userinfo（`@`）、反斜杠（`\`）、端口（`:`）或空白/控制字符
/// 的 URL，防止 `https://api.example.com@evil.com`、
/// `https://evil.com\api.example.com` 或非常规端口造成的 SSRF 绕过。
pub fn extract_https_host(url: &str) -> PluginResult<&str> {
    if url.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err(PluginError::PermissionDenied(format!(
            "URL `{url}` 包含空白或控制字符"
        )));
    }
    let rest = url.strip_prefix("https://").ok_or_else(|| {
        PluginError::PermissionDenied(format!("仅允许 https:// URL，收到 `{url}`"))
    })?;
    let host = rest
        .split(['/', '?', '#'])
        .next()
        .ok_or_else(|| PluginError::PermissionDenied(format!("URL `{url}` 缺少主机名")))?;
    if host.is_empty() {
        return Err(PluginError::PermissionDenied(format!(
            "URL `{url}` 缺少主机名"
        )));
    }
    if host.chars().any(|c| c == '@' || c == '\\' || c == ':') {
        return Err(PluginError::PermissionDenied(format!(
            "URL `{url}` 主机名包含 userinfo、反斜杠或端口"
        )));
    }
    Ok(host)
}

/// 构建默认拒绝（deny-by-default）的 WASI 上下文。
///
/// 不注入任何环境变量、命令行参数、标准输入输出或裸 socket；仅当本次调用
/// 授权了 `storage` 权限时，才把插件私有数据目录预打开为 guest 内的 `/data`，
/// 否则不预打开任何宿主机目录。
pub fn build_wasi_ctx(data_dir: &Path, storage: bool) -> PluginResult<WasiCtx> {
    let mut builder = WasiCtx::builder();
    if storage {
        builder
            .preopened_dir(data_dir, "/data", FsPerms::ReadWrite)
            .map_err(|e| {
                PluginError::Engine(format!(
                    "预打开插件数据目录 `{}` 失败：{e}",
                    data_dir.display()
                ))
            })?;
    }
    Ok(builder.build())
}

/// 词法规范化路径：折叠 `.` 与 `..`，不访问文件系统。
fn normalize_lexically(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                // 根目录/前缀之上无法回退，多余的 `..` 静默丢弃。
                let _ = out.pop();
            }
            Component::Normal(seg) => out.push(seg),
            Component::RootDir | Component::Prefix(_) => out.push(comp.as_os_str()),
        }
    }
    out
}

/// 同步资源限额器：限制插件线性内存、表、实例数量，并在内存超限时打标记。
pub struct PluginLimiter {
    memory_limit: usize,
    table_limit: usize,
    instance_limit: usize,
    table_count_limit: usize,
    memory_count_limit: usize,
    memory_denied: Arc<AtomicBool>,
}

impl PluginLimiter {
    /// 构造资源限额器。
    ///
    /// `memory_limit` 为线性内存上限（字节）；`memory_denied` 在任意一次内存
    /// 增长被拒绝时被置位，供调用方在 trap 后区分「内存超限」与普通 trap。
    #[must_use]
    pub const fn new(memory_limit: usize, memory_denied: Arc<AtomicBool>) -> Self {
        Self {
            memory_limit,
            table_limit: DEFAULT_TABLE_LIMIT,
            instance_limit: DEFAULT_INSTANCE_LIMIT,
            table_count_limit: DEFAULT_TABLE_LIMIT,
            memory_count_limit: DEFAULT_MEMORY_COUNT_LIMIT,
            memory_denied,
        }
    }

    /// 返回本次调用是否发生过内存增长被拒绝。
    #[must_use]
    pub fn memory_denied(&self) -> bool {
        self.memory_denied.load(Ordering::SeqCst)
    }
}

impl ResourceLimiter for PluginLimiter {
    fn memory_growing(
        &mut self,
        _current: usize,
        desired: usize,
        _maximum: Option<usize>,
    ) -> wasmtime::Result<bool> {
        if desired > self.memory_limit {
            self.memory_denied.store(true, Ordering::SeqCst);
            return Err(wasmtime::Error::new(std::io::Error::other(format!(
                "插件线性内存超过上限 {} 字节",
                self.memory_limit
            ))));
        }
        Ok(true)
    }

    fn table_growing(
        &mut self,
        _current: usize,
        desired: usize,
        _maximum: Option<usize>,
    ) -> wasmtime::Result<bool> {
        if desired > self.table_limit {
            return Err(wasmtime::Error::new(std::io::Error::other(format!(
                "插件表元素数超过上限 {}",
                self.table_limit
            ))));
        }
        Ok(true)
    }

    fn instances(&self) -> usize {
        self.instance_limit
    }

    fn tables(&self) -> usize {
        self.table_count_limit
    }

    fn memories(&self) -> usize {
        self.memory_count_limit
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolve_within_keeps_relative_path() -> PluginResult<()> {
        let root = tempfile::tempdir()?;
        let canonical_root = std::fs::canonicalize(root.path())?;
        let resolved = resolve_within(root.path(), Path::new("a/b.txt"))?;
        assert!(resolved.starts_with(&canonical_root));
        assert!(resolved.ends_with(Path::new("a").join("b.txt")));
        Ok(())
    }

    #[test]
    fn resolve_within_blocks_parent_traversal() -> PluginResult<()> {
        let root = tempfile::tempdir()?;
        let result = resolve_within(root.path(), Path::new("../outside.txt"));
        assert!(matches!(result, Err(PluginError::PermissionDenied(_))));
        Ok(())
    }

    #[test]
    fn resolve_within_blocks_absolute_escape() -> PluginResult<()> {
        let root = tempfile::tempdir()?;
        let other = tempfile::tempdir()?;
        let result = resolve_within(root.path(), other.path());
        assert!(matches!(result, Err(PluginError::PermissionDenied(_))));
        Ok(())
    }

    #[test]
    fn storage_key_rejects_separators() {
        assert!(matches!(
            sanitize_storage_key("a/b"),
            Err(PluginError::PermissionDenied(_))
        ));
        assert!(matches!(
            sanitize_storage_key("..\\secret"),
            Err(PluginError::PermissionDenied(_))
        ));
        assert!(matches!(
            sanitize_storage_key("C:data"),
            Err(PluginError::PermissionDenied(_))
        ));
    }

    #[test]
    fn storage_key_accepts_plain_key() -> PluginResult<()> {
        let path = sanitize_storage_key("state.json")?;
        assert_eq!(path, PathBuf::from("state.json"));
        Ok(())
    }

    #[test]
    fn extract_host_parses_bare_host() -> PluginResult<()> {
        assert_eq!(
            extract_https_host("https://api.example.com/v1?x=1")?,
            "api.example.com"
        );
        Ok(())
    }

    #[test]
    fn extract_host_rejects_userinfo_port_backslash_whitespace() {
        for url in [
            "https://user@example.com/path",
            "https://api.example.com@evil.com",
            "https://example.com:8443/x",
            "https://evil.com\\api.example.com",
            "https://example.com/x y",
            "https://example.com/\t",
        ] {
            assert!(
                matches!(extract_https_host(url), Err(PluginError::PermissionDenied(_))),
                "URL `{url}` 应被拒绝"
            );
        }
    }

    #[test]
    fn extract_host_rejects_non_https() {
        assert!(matches!(
            extract_https_host("http://example.com"),
            Err(PluginError::PermissionDenied(_))
        ));
    }

    #[test]
    fn scoped_cap_allows_listed_host_case_insensitively() {
        let cap = ScopedCap {
            net_hosts: vec!["api.example.com".to_owned()],
            ..ScopedCap::default()
        };
        assert!(cap.allows_host("API.EXAMPLE.COM"));
        assert!(!cap.allows_host("evil.example.com"));
    }

    #[test]
    fn limiter_marks_memory_denied() {
        let denied = Arc::new(AtomicBool::new(false));
        let mut limiter = PluginLimiter::new(64 * 1024, Arc::clone(&denied));
        assert!(limiter.memory_growing(0, 128 * 1024, None).is_err());
        assert!(denied.load(Ordering::SeqCst));
        assert!(limiter.memory_denied());
    }

    #[test]
    fn limiter_allows_within_budget() {
        let denied = Arc::new(AtomicBool::new(false));
        let mut limiter = PluginLimiter::new(1024 * 1024, Arc::clone(&denied));
        assert!(limiter.memory_growing(0, 512 * 1024, None).is_ok());
        assert!(!denied.load(Ordering::SeqCst));
    }
}
