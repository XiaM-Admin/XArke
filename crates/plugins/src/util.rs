//! 插件 crate 内部共享的小工具：摘要与原子落盘。

use std::io;
use std::path::Path;

use sha2::{Digest, Sha256};

/// 计算字节序列的 SHA-256 十六进制摘要（小写）。
pub(crate) fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(64);
    for byte in digest {
        use std::fmt::Write as _;
        // `write!` 到 `String` 不会失败，忽略返回值。
        let _ = write!(out, "{byte:02x}");
    }
    out
}

/// 以“写临时文件后改名”的方式原子替换 `path`，避免读到半写文件。
///
/// Windows 上目标已存在时需先删除；写入失败时尽量清理临时文件。
pub(crate) fn atomic_replace(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let tmp = temp_sibling(path);
    std::fs::write(&tmp, bytes)?;
    if let Err(e) = replace_file(&tmp, path) {
        let _ = std::fs::remove_file(&tmp);
        return Err(e);
    }
    Ok(())
}

/// 生成与目标同目录的临时文件名（带随机后缀，避免并发冲突）。
fn temp_sibling(path: &Path) -> std::path::PathBuf {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.subsec_nanos());
    let name = path
        .file_name()
        .map_or_else(|| "tmp".to_owned(), |n| n.to_string_lossy().into_owned());
    let mut tmp = path.to_path_buf();
    tmp.set_file_name(format!(".{name}.{nanos}.tmp"));
    tmp
}

/// 跨平台改名：目标存在时先删除（Windows `rename` 不允许覆盖）。
fn replace_file(from: &Path, to: &Path) -> io::Result<()> {
    match std::fs::rename(from, to) {
        Ok(()) => Ok(()),
        Err(_) if to.exists() => {
            std::fs::remove_file(to)?;
            std::fs::rename(from, to)
        }
        Err(e) => Err(e),
    }
}
