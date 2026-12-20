//! 插件发布工具链：`cargo xtask plugin-{validate,pack,sign,publish}`。
//!
//! 与云端仓库契约（`crates/plugins/src/registry.rs` 与总体设计 §3.1）对应：
//!
//! ```text
//! <id>-<version>.xarke-plugin             plugin.toml + plugin.wasm，可选的
//!                                         icon.svg / locales/** / assets/**
//! <id>-<version>.xarke-plugin.sha256      `<hex>  <filename>\n`（取第一个词作摘要）
//! <id>-<version>.xarke-plugin.minisig     trusted_comment: file:<name> id:<id> version:<ver>
//! registry.json                           schema 1 的全量插件索引
//! registry.json.minisig                   trusted_comment: file:registry.json schema:1
//! ```
//!
//! R2 对象布局（桶 `xarke`）：
//!
//! ```text
//! plugins/v1/registry.json (+ .minisig)
//! plugins/v1/packages/<id>/<version>/<pkg.xarke-plugin> (+ .minisig, + .sha256)
//! ```

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Component, Path, PathBuf};
use std::process::Command;

use anyhow::{Context as _, Result, anyhow, bail, ensure};
use arke_plugins::PluginEngine;
use arke_plugins::RuntimeConfig;
use arke_plugins::manifest::{API_VERSION, Manifest, PluginMeta};
use arke_plugins::registry::{INDEX_FILE, PACKAGE_SUFFIX, RegistryIndex};
use arke_plugins::watcher::{MANIFEST_FILE, WASM_FILE};

/// 索引签名 trusted_comment（与客户端 `verify_index` 校验的绑定一致）。
const INDEX_COMMENT: &str = "file:registry.json schema:1";
/// 签名文件的 untrusted comment（不参与校验，只作人类可读说明）。
const SIGNATURE_COMMENT: &str = "arke plugin signature";
/// 默认的 R2 桶名。
const DEFAULT_BUCKET: &str = "xarke";

/// `cargo xtask plugin-validate <dir>`：校验 `plugin.toml` 并编译 `plugin.wasm`。
pub(crate) fn cmd_validate(args: &[String]) -> Result<()> {
    let dir = args
        .first()
        .context("usage: cargo xtask plugin-validate <dir>")?;
    let manifest = validate_plugin_dir(Path::new(dir))?;
    println!(
        "valid: {} ({}) v{} api {}",
        manifest.plugin.id.trim(),
        manifest.plugin.name.trim(),
        manifest.plugin.version.trim(),
        manifest.plugin.api_version.trim()
    );
    Ok(())
}

/// `cargo xtask plugin-pack <dir> [--out <dir>]`：把插件目录打成 `.xarke-plugin` 并写 `.sha256`。
pub(crate) fn cmd_pack(args: &[String]) -> Result<()> {
    const USAGE: &str = "usage: cargo xtask plugin-pack <dir> [--out <dir>]";
    let dir = args
        .first()
        .filter(|arg| !arg.starts_with("--"))
        .map(PathBuf::from)
        .context(USAGE)?;
    let out = crate::value_of(args, "--out").map(PathBuf::from);
    let pkg = pack_plugin(&dir, out.as_deref())?;
    println!("{}", pkg.display());
    Ok(())
}

/// `cargo xtask plugin-sign <pkg.xarke-plugin>`：用 `MINISIGN_SECRET_KEY` 对包签名。
pub(crate) fn cmd_sign(args: &[String]) -> Result<()> {
    let pkg = args
        .first()
        .context("usage: cargo xtask plugin-sign <pkg.xarke-plugin>")?;
    let key = crate::signing_key()?;
    let keys = crate::arke_keys()?;
    let signature = sign_package_with(Path::new(pkg), &key, &keys)?;
    println!("{}", signature.display());
    Ok(())
}

/// `cargo xtask plugin-publish [--dry-run] [--bucket <name>]`：生成 `registry.json`、签名并用
/// `cf r2 objects put` 上传插件仓库。`--dry-run` 只写索引与打印命令，不调用 `cf`。
pub(crate) fn cmd_publish(args: &[String]) -> Result<()> {
    let dry_run = args.iter().any(|arg| arg == "--dry-run");
    let bucket = crate::value_of(args, "--bucket").unwrap_or_else(|| DEFAULT_BUCKET.to_owned());
    let base = crate::root().join("dist").join("plugins");
    let uploads = stage_publish(&base.join("packages"), &base.join("v1"), dry_run)?;
    for upload in &uploads {
        if dry_run {
            println!("{}", cf_put_command(upload, &bucket));
            continue;
        }
        let status = Command::new("cmd")
            .args([
                "/C",
                "cf",
                "r2",
                "objects",
                "put",
                &upload.key,
                "--bucket-name",
                &bucket,
                "--file",
            ])
            .arg(&upload.path)
            .args(["--content-type", upload.mime])
            .status()
            .context("running cf (Cloudflare CLI): is it installed and logged in?")?;
        ensure!(status.success(), "cf failed for {}", upload.key);
        println!("uploaded: {}", upload.key);
    }
    Ok(())
}

/// 校验插件目录：解析 `plugin.toml`；逻辑插件要求 `plugin.wasm` 存在并用宿主引擎编译它，
/// 证明它是合法的 Component Model 组件；纯数据插件（主题 / 图标包）无需 wasm，改为校验资产。
fn validate_plugin_dir(dir: &Path) -> Result<Manifest> {
    ensure!(dir.is_dir(), "{} is not a plugin directory", dir.display());
    let manifest_path = dir.join(MANIFEST_FILE);
    let text = std::fs::read_to_string(&manifest_path)
        .with_context(|| format!("reading {}", manifest_path.display()))?;
    let manifest = Manifest::from_toml_str(&text)
        .with_context(|| format!("invalid manifest {}", manifest_path.display()))?;
    if manifest.is_data_only() {
        match manifest.kind() {
            arke_plugins::manifest::PluginKind::Theme => {
                arke_plugins::load_theme_package(dir)
                    .with_context(|| format!("invalid theme package {}", dir.display()))?;
            }
            arke_plugins::manifest::PluginKind::IconPack => {
                arke_plugins::load_icon_pack(dir)
                    .with_context(|| format!("invalid icon pack {}", dir.display()))?;
            }
            arke_plugins::manifest::PluginKind::Logic => {}
        }
        return Ok(manifest);
    }
    let wasm_path = dir.join(WASM_FILE);
    ensure!(
        wasm_path.is_file(),
        "{} is missing: a logical plugin needs a compiled component",
        wasm_path.display()
    );
    let bytes =
        std::fs::read(&wasm_path).with_context(|| format!("reading {}", wasm_path.display()))?;
    let engine =
        PluginEngine::new(&RuntimeConfig::default()).context("creating the plugin engine")?;
    engine.compile(&bytes).with_context(|| {
        format!(
            "{} is not a valid Component Model component",
            wasm_path.display()
        )
    })?;
    Ok(manifest)
}

/// 打包插件目录，返回生成的 `.xarke-plugin` 路径。
///
/// `out` 为 `None` 时写入 `dist/plugins/packages/<id>/<version>/`（工作区根下）。
fn pack_plugin(dir: &Path, out: Option<&Path>) -> Result<PathBuf> {
    let manifest = validate_plugin_dir(dir)?;
    let id = manifest.plugin.id.trim();
    let version = manifest.plugin.version.trim();
    let filename = format!("{id}-{version}{PACKAGE_SUFFIX}");
    let out_dir = out.map_or_else(
        || {
            crate::root()
                .join("dist/plugins/packages")
                .join(id)
                .join(version)
        },
        Path::to_path_buf,
    );
    std::fs::create_dir_all(&out_dir).with_context(|| format!("creating {}", out_dir.display()))?;
    let pkg = out_dir.join(&filename);
    let files = package_files(dir, &manifest)?;
    write_package_zip(&pkg, &files)?;
    crate::write_sha256(&pkg)?;
    Ok(pkg)
}

/// 收集要打进包的文件：必需的 `plugin.toml` 与逻辑插件的 `plugin.wasm`，可选的 `icon.svg` 与
/// `locales/**`、`assets/**`；其余文件一律跳过。
fn package_files(dir: &Path, manifest: &Manifest) -> Result<Vec<(String, PathBuf)>> {
    let mut files = Vec::new();
    files.push((MANIFEST_FILE.to_owned(), dir.join(MANIFEST_FILE)));
    if !manifest.is_data_only() || dir.join(WASM_FILE).is_file() {
        files.push((WASM_FILE.to_owned(), dir.join(WASM_FILE)));
    }
    let icon = dir.join("icon.svg");
    if icon.is_file() {
        files.push(("icon.svg".to_owned(), icon));
    }
    for folder in ["locales", "assets"] {
        let root = dir.join(folder);
        if root.is_dir() {
            collect_package_dir(dir, &root, &mut files)?;
        }
    }
    files.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(files)
}

/// 递归收集 `folder` 下的普通文件；拒绝符号链接与任何越界路径名。
fn collect_package_dir(
    plugin_dir: &Path,
    folder: &Path,
    out: &mut Vec<(String, PathBuf)>,
) -> Result<()> {
    for entry in std::fs::read_dir(folder).with_context(|| format!("reading {}", folder.display()))?
    {
        let entry = entry.with_context(|| format!("reading {}", folder.display()))?;
        let path = entry.path();
        let file_type = entry.file_type()?;
        ensure!(
            !file_type.is_symlink(),
            "{} is a symbolic link: not allowed in a plugin package",
            path.display()
        );
        if file_type.is_dir() {
            collect_package_dir(plugin_dir, &path, out)?;
        } else if file_type.is_file() {
            let relative = path
                .strip_prefix(plugin_dir)
                .with_context(|| format!("{} is outside {}", path.display(), plugin_dir.display()))?;
            out.push((zip_name(relative)?, path));
        }
    }
    Ok(())
}

/// 把相对路径转换成 zip 条目名（`/` 分隔），拒绝绝对路径、盘符与 `..` 穿越。
fn zip_name(relative: &Path) -> Result<String> {
    let mut parts = Vec::new();
    for component in relative.components() {
        let Component::Normal(part) = component else {
            bail!("unsafe package path `{}`", relative.display());
        };
        let Some(part) = part.to_str() else {
            bail!("package path `{}` is not valid UTF-8", relative.display());
        };
        ensure!(
            part != "." && part != ".." && !part.contains(['/', '\\', ':']),
            "unsafe package entry name `{part}`"
        );
        parts.push(part);
    }
    ensure!(!parts.is_empty(), "empty package path");
    Ok(parts.join("/"))
}

/// 把 `(zip 条目名, 源文件)` 写成 deflate 压缩的 zip 包。
fn write_package_zip(pkg: &Path, files: &[(String, PathBuf)]) -> Result<()> {
    use std::io::Write as _;
    use zip::write::SimpleFileOptions;

    let file = std::fs::File::create(pkg).with_context(|| format!("creating {}", pkg.display()))?;
    let mut zip = zip::ZipWriter::new(file);
    let options = SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated);
    for (name, path) in files {
        let bytes = std::fs::read(path).with_context(|| format!("reading {}", path.display()))?;
        zip.start_file(name.clone(), options)?;
        zip.write_all(&bytes)
            .with_context(|| format!("writing {name} to {}", pkg.display()))?;
    }
    zip.finish()
        .with_context(|| format!("finishing {}", pkg.display()))?;
    Ok(())
}

/// 从插件包 zip 内读取并校验 `plugin.toml`。
fn read_manifest_from_zip(pkg: &Path) -> Result<Manifest> {
    use std::io::Read as _;

    let file = std::fs::File::open(pkg).with_context(|| format!("opening {}", pkg.display()))?;
    let mut archive = zip::ZipArchive::new(file)
        .with_context(|| format!("{} is not a valid plugin package", pkg.display()))?;
    let mut entry = archive
        .by_name(MANIFEST_FILE)
        .with_context(|| format!("{} has no {MANIFEST_FILE}", pkg.display()))?;
    let mut text = String::new();
    entry
        .read_to_string(&mut text)
        .with_context(|| format!("reading {MANIFEST_FILE} from {}", pkg.display()))?;
    Manifest::from_toml_str(&text)
        .with_context(|| format!("invalid {MANIFEST_FILE} in {}", pkg.display()))
}

/// 包签名的 trusted_comment：绑定包文件名、插件 ID 与版本（客户端 `verify_package` 校验）。
fn package_comment(filename: &str, id: &str, version: &str) -> String {
    format!("file:{filename} id:{id} version:{version}")
}

/// 对 `file` 的字节签名并校验签名属于 `verify_keys` 之一，再写到 `<file>.minisig` 并返回路径。
fn sign_file_with_comment(
    file: &Path,
    comment: &str,
    key: &minisign::SecretKey,
    verify_keys: &[minisign::PublicKey],
) -> Result<PathBuf> {
    let data = std::fs::File::open(file).with_context(|| format!("reading {}", file.display()))?;
    let signature = minisign::sign(None, key, data, Some(comment), Some(SIGNATURE_COMMENT))
        .map_err(|e| anyhow!("signing {}: {e}", file.display()))?;
    // 不是 Arke 内置公钥对应的私钥签出来的东西，客户端永远不会接受。
    let checks = verify_keys.iter().any(|public| {
        std::fs::File::open(file).is_ok_and(|data| {
            minisign::verify(public, &signature, data, true, false, false).is_ok()
        })
    });
    ensure!(
        checks,
        "the signing key doesn't match the update keys in {}",
        crate::UPDATE_KEYS_FILE
    );
    let name = file
        .file_name()
        .map_or_default(|n| n.to_string_lossy().into_owned());
    let sig_path = file.with_file_name(format!("{name}.minisig"));
    std::fs::write(&sig_path, signature.to_string())
        .with_context(|| format!("writing {}", sig_path.display()))?;
    Ok(sig_path)
}

/// 用给定私钥对插件包签名（trusted_comment 取自包内清单），校验后写到 `<pkg>.minisig`。
fn sign_package_with(
    pkg: &Path,
    key: &minisign::SecretKey,
    verify_keys: &[minisign::PublicKey],
) -> Result<PathBuf> {
    ensure!(pkg.is_file(), "{} does not exist", pkg.display());
    let manifest = read_manifest_from_zip(pkg)?;
    let filename = pkg
        .file_name()
        .map_or_default(|n| n.to_string_lossy().into_owned());
    let comment = package_comment(
        &filename,
        manifest.plugin.id.trim(),
        manifest.plugin.version.trim(),
    );
    sign_file_with_comment(pkg, &comment, key, verify_keys)
}

/// 一个待上传到 R2 的对象：对象 key、本地文件与 MIME 类型。
#[derive(Debug)]
struct Upload {
    key: String,
    path: PathBuf,
    mime: &'static str,
}

/// `cf r2 objects put ...` 命令文本；dry-run 打印与真实上传共用同一形状。
fn cf_put_command(upload: &Upload, bucket: &str) -> String {
    format!(
        "cf r2 objects put {} --bucket-name {bucket} --file {} --content-type {}",
        upload.key,
        upload.path.display(),
        upload.mime
    )
}

/// 按文件后缀决定上传的 Content-Type。
fn mime_for(path: &Path) -> &'static str {
    match path.extension().and_then(|ext| ext.to_str()) {
        Some("xarke-plugin") => "application/octet-stream",
        Some("json") => "application/json",
        _ => "text/plain",
    }
}

/// 扫描到的一个插件包及其清单元数据。
struct PackageEntry {
    id: String,
    version: semver::Version,
    version_text: String,
    meta: PluginMeta,
    filename: String,
    sha256: String,
    size: u64,
    pkg: PathBuf,
    minisig: Option<PathBuf>,
    sha_file: PathBuf,
}

/// 生成 `<v1_dir>/registry.json`（可签名）并返回需要上传的对象列表。
///
/// `packages_dir` 递归扫描 `.xarke-plugin`；非 dry-run 时每个包必须已有同名 `.minisig`。
fn stage_publish(packages_dir: &Path, v1_dir: &Path, dry_run: bool) -> Result<Vec<Upload>> {
    let entries = scan_packages(packages_dir, dry_run)?;
    let text = registry_json(&entries)?;
    std::fs::create_dir_all(v1_dir)
        .with_context(|| format!("creating {}", v1_dir.display()))?;
    let registry_path = v1_dir.join(INDEX_FILE);
    std::fs::write(&registry_path, &text)
        .with_context(|| format!("writing {}", registry_path.display()))?;
    let plugins = entries
        .iter()
        .map(|entry| entry.id.as_str())
        .collect::<BTreeSet<_>>()
        .len();
    println!(
        "wrote {} ({plugins} plugin(s), {} package(s))",
        registry_path.display(),
        entries.len()
    );
    // 索引签名：非 dry-run 必须成功；dry-run 下密钥缺失或无效只提示跳过。
    if dry_run {
        match sign_registry(&registry_path) {
            Ok(path) => println!("signed: {}", path.display()),
            Err(err) => println!("note: registry signing skipped in --dry-run: {err:#}"),
        }
    } else {
        let path = sign_registry(&registry_path)?;
        println!("signed: {}", path.display());
    }
    Ok(upload_plan(&entries, &registry_path))
}

/// 扫描 `packages_dir` 下所有 `.xarke-plugin`，按插件 ID 与 semver 升序返回。
fn scan_packages(packages_dir: &Path, dry_run: bool) -> Result<Vec<PackageEntry>> {
    ensure!(
        packages_dir.is_dir(),
        "{} is missing: run `cargo xtask plugin-pack` first",
        packages_dir.display()
    );
    let mut files = Vec::new();
    crate::collect_files(packages_dir, &mut files)?;
    files.retain(|path| path.extension().and_then(|ext| ext.to_str()) == Some("xarke-plugin"));
    files.sort();
    ensure!(
        !files.is_empty(),
        "no plugin packages in {}",
        packages_dir.display()
    );
    let mut entries = Vec::new();
    for pkg in files {
        entries.push(scan_package(&pkg, dry_run)?);
    }
    entries.sort_by(|a, b| a.id.cmp(&b.id).then_with(|| a.version.cmp(&b.version)));
    for pair in entries.windows(2) {
        ensure!(
            !(pair[0].id == pair[1].id && pair[0].version == pair[1].version),
            "duplicate plugin package {}@{}",
            pair[0].id,
            pair[0].version_text
        );
    }
    Ok(entries)
}

/// 读取单个包：清单元数据、SHA-256 与字节数（并刷新同名 `.sha256`）、签名文件。
fn scan_package(pkg: &Path, dry_run: bool) -> Result<PackageEntry> {
    let filename = pkg
        .file_name()
        .map_or_default(|name| name.to_string_lossy().into_owned());
    let meta = read_manifest_from_zip(pkg)?.plugin;
    let id = meta.id.trim().to_owned();
    let version_text = meta.version.trim().to_owned();
    let version: semver::Version = version_text
        .parse()
        .with_context(|| format!("{}: invalid version `{version_text}`", pkg.display()))?;
    let (sha256, size) = crate::write_sha256(pkg)?;
    let minisig_path = pkg.with_file_name(format!("{filename}.minisig"));
    let minisig = if minisig_path.is_file() {
        Some(minisig_path)
    } else if dry_run {
        println!(
            "missing signature (not uploaded): {}",
            minisig_path.display()
        );
        None
    } else {
        bail!(
            "{} is missing: sign it with `cargo xtask plugin-sign {}`",
            minisig_path.display(),
            pkg.display()
        );
    };
    let sha_file = pkg.with_file_name(format!("{filename}.sha256"));
    Ok(PackageEntry {
        id,
        version,
        version_text,
        meta,
        filename,
        sha256,
        size,
        pkg: pkg.to_path_buf(),
        minisig,
        sha_file,
    })
}

/// 构造 `registry.json` 文本：按插件 ID 分组，版本按 semver 升序。
fn registry_json(entries: &[PackageEntry]) -> Result<String> {
    let mut grouped: BTreeMap<&str, Vec<&PackageEntry>> = BTreeMap::new();
    for entry in entries {
        grouped.entry(entry.id.as_str()).or_default().push(entry);
    }
    let mut plugins_json = Vec::new();
    for (id, versions) in &grouped {
        let latest = versions.last().context("plugin has no versions")?;
        let versions_json: Vec<serde_json::Value> = versions
            .iter()
            .map(|entry| {
                serde_json::json!({
                    "version": entry.version_text,
                    "min_api_version": API_VERSION,
                    "max_api_version": API_VERSION,
                    "package": entry.filename,
                    "sha256": entry.sha256,
                    "size": entry.size,
                })
            })
            .collect();
        plugins_json.push(serde_json::json!({
            "id": id,
            "name": latest.meta.name.trim(),
            "description": latest.meta.description.trim(),
            "author": latest.meta.author.trim(),
            "versions": versions_json,
        }));
    }
    let registry = serde_json::json!({ "schema": 1, "plugins": plugins_json });
    let text = format!(
        "{}\n",
        serde_json::to_string_pretty(&registry).context("serializing registry.json")?
    );
    // 自检：生成的索引用客户端同一解析器必须通过。
    RegistryIndex::parse(&text).context("generated registry.json does not parse")?;
    Ok(text)
}

/// 组装上传计划：索引与签名在前，随后按 ID/版本顺序排列每个包的包体、签名与校验和。
fn upload_plan(entries: &[PackageEntry], registry_path: &Path) -> Vec<Upload> {
    let mut uploads = vec![
        Upload {
            key: format!("plugins/v1/{INDEX_FILE}"),
            path: registry_path.to_path_buf(),
            mime: mime_for(registry_path),
        },
        Upload {
            key: format!("plugins/v1/{INDEX_FILE}.minisig"),
            path: registry_path.with_file_name(format!("{INDEX_FILE}.minisig")),
            mime: "text/plain",
        },
    ];
    for entry in entries {
        let prefix = format!("plugins/v1/packages/{}/{}", entry.id, entry.version_text);
        uploads.push(Upload {
            key: format!("{prefix}/{}", entry.filename),
            path: entry.pkg.clone(),
            mime: mime_for(&entry.pkg),
        });
        if let Some(minisig) = &entry.minisig {
            uploads.push(Upload {
                key: format!("{prefix}/{}.minisig", entry.filename),
                path: minisig.clone(),
                mime: mime_for(minisig),
            });
        }
        uploads.push(Upload {
            key: format!("{prefix}/{}.sha256", entry.filename),
            path: entry.sha_file.clone(),
            mime: mime_for(&entry.sha_file),
        });
    }
    uploads
}

/// 用 Arke 内置公钥对应的私钥签名 `registry.json`，返回 `registry.json.minisig` 路径。
fn sign_registry(registry: &Path) -> Result<PathBuf> {
    let key = crate::signing_key()?;
    let keys = crate::arke_keys()?;
    sign_file_with_comment(registry, INDEX_COMMENT, &key, &keys)
}

#[cfg(test)]
#[allow(clippy::unwrap_used, reason = "a failing test should stop right there")]
mod tests {
    use super::*;

    const MANIFEST: &str = r#"[plugin]
id = "com.arke.sample"
name = "Sample Plugin"
version = "1.0.0"
description = "A sample plugin"
author = "Arke"
api_version = "1"
"#;

    /// 写一个最小可校验插件目录（合法清单 + 最小 Component Model 组件）。
    fn sample_plugin(dir: &Path, version: &str) {
        std::fs::create_dir_all(dir).unwrap();
        let manifest = MANIFEST.replace("1.0.0", version);
        std::fs::write(dir.join(MANIFEST_FILE), manifest).unwrap();
        let wasm = wat::parse_str("(component)").unwrap();
        std::fs::write(dir.join(WASM_FILE), wasm).unwrap();
    }

    #[test]
    fn validates_a_plugin_directory() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("plugin");
        sample_plugin(&dir, "1.0.0");

        let manifest = validate_plugin_dir(&dir).unwrap();
        assert_eq!(manifest.plugin.id, "com.arke.sample");
        assert_eq!(manifest.plugin.version, "1.0.0");
        assert!(cmd_validate(&[dir.display().to_string()]).is_ok());
        assert!(cmd_validate(&[]).is_err());

        // 缺少 plugin.wasm 必须失败。
        std::fs::remove_file(dir.join(WASM_FILE)).unwrap();
        let err = validate_plugin_dir(&dir).unwrap_err().to_string();
        assert!(err.contains("plugin.wasm"), "{err}");
        assert!(cmd_validate(&[dir.display().to_string()]).is_err());
    }

    #[test]
    fn rejects_bad_manifest_and_invalid_component() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("plugin");
        sample_plugin(&dir, "1.0.0");
        let good = std::fs::read_to_string(dir.join(MANIFEST_FILE)).unwrap();

        // 不支持的 api_version 与无法解析的 TOML 都必须被拒。
        std::fs::write(
            dir.join(MANIFEST_FILE),
            MANIFEST.replace("api_version = \"1\"", "api_version = \"2\""),
        )
        .unwrap();
        assert!(cmd_validate(&[dir.display().to_string()]).is_err());
        std::fs::write(dir.join(MANIFEST_FILE), "not toml [[[").unwrap();
        assert!(validate_plugin_dir(&dir).is_err());

        // 清单恢复后，非法的 wasm 字节必须被组件编译拒绝。
        std::fs::write(dir.join(MANIFEST_FILE), good).unwrap();
        std::fs::write(dir.join(WASM_FILE), b"not a wasm component").unwrap();
        let err = validate_plugin_dir(&dir).unwrap_err().to_string();
        assert!(err.contains("plugin.wasm"), "{err}");
    }

    #[test]
    fn packs_only_plugin_files_with_checksum() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("plugin");
        sample_plugin(&dir, "1.0.0");
        std::fs::write(dir.join("icon.svg"), "<svg/>").unwrap();
        std::fs::create_dir_all(dir.join("locales")).unwrap();
        std::fs::write(dir.join("locales/zh-CN.json"), "{}").unwrap();
        std::fs::create_dir_all(dir.join("assets/icons")).unwrap();
        std::fs::write(dir.join("assets/icons/a.svg"), "<svg/>").unwrap();
        // 不在白名单里的文件与目录被忽略。
        std::fs::write(dir.join("README.md"), "ignored").unwrap();
        std::fs::create_dir_all(dir.join("src")).unwrap();
        std::fs::write(dir.join("src/lib.rs"), "ignored").unwrap();

        let out = tmp.path().join("out");
        let pkg = pack_plugin(&dir, Some(&out)).unwrap();
        let filename = "com.arke.sample-1.0.0.xarke-plugin";
        assert_eq!(pkg, out.join(filename));

        let bytes = std::fs::read(&pkg).unwrap();
        let mut archive = zip::ZipArchive::new(std::io::Cursor::new(&bytes)).unwrap();
        let mut names = Vec::new();
        for index in 0..archive.len() {
            names.push(archive.by_index(index).unwrap().name().unwrap().into_owned());
        }
        names.sort();
        assert_eq!(
            names,
            [
                "assets/icons/a.svg",
                "icon.svg",
                "locales/zh-CN.json",
                "plugin.toml",
                "plugin.wasm",
            ]
        );
        let mut wasm = Vec::new();
        std::io::Read::read_to_end(&mut archive.by_name("plugin.wasm").unwrap(), &mut wasm).unwrap();
        assert!(wasm == wat::parse_str("(component)").unwrap());

        // 同目录的 .sha256 取第一个词即摘要，与包体一致。
        let sha = std::fs::read_to_string(out.join(format!("{filename}.sha256"))).unwrap();
        let hex = crate::sha256_hex(&bytes);
        assert_eq!(sha, format!("{hex}  {filename}\n"));
        assert_eq!(crate::expected_sha(&sha), hex);

        // CLI 形态的 --out 与默认命名一致。
        let cli_out = tmp.path().join("cli-out");
        cmd_pack(&[
            dir.display().to_string(),
            "--out".to_string(),
            cli_out.display().to_string(),
        ])
        .unwrap();
        assert!(cli_out.join(filename).is_file());
        assert!(cli_out.join(format!("{filename}.sha256")).is_file());
    }

    #[test]
    fn zip_names_reject_path_traversal() {
        assert_eq!(
            zip_name(Path::new("locales/zh-CN.json")).unwrap(),
            "locales/zh-CN.json"
        );
        for unsafe_name in [
            "../escape.txt",
            "locales/../../escape.txt",
            "/abs/path.txt",
            "C:/escape.txt",
        ] {
            assert!(zip_name(Path::new(unsafe_name)).is_err(), "{unsafe_name}");
        }
    }

    #[test]
    fn signs_package_with_bound_comment_and_verifies() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("plugin");
        sample_plugin(&dir, "1.0.0");
        let pkg = pack_plugin(&dir, Some(&tmp.path().join("out"))).unwrap();
        let pair = minisign::KeyPair::generate_unencrypted_keypair().unwrap();

        let sig_path = sign_package_with(&pkg, &pair.sk, std::slice::from_ref(&pair.pk)).unwrap();
        let filename = "com.arke.sample-1.0.0.xarke-plugin";
        assert_eq!(sig_path, pkg.with_file_name(format!("{filename}.minisig")));
        let sig_text = std::fs::read_to_string(&sig_path).unwrap();
        let bytes = std::fs::read(&pkg).unwrap();

        // trusted_comment 精确绑定文件名、ID 与版本；minisign 与客户端验签都通过。
        let expected = "file:com.arke.sample-1.0.0.xarke-plugin id:com.arke.sample version:1.0.0";
        let signature = minisign::SignatureBox::from_string(&sig_text).unwrap();
        assert_eq!(signature.trusted_comment().unwrap(), expected);
        minisign::verify(
            &pair.pk,
            &signature,
            std::io::Cursor::new(&bytes),
            true,
            false,
            false,
        )
        .unwrap();
        let keys = [pair.pk.to_base64()];
        arke_plugins::registry::verify_package(
            &bytes,
            &sig_text,
            filename,
            "com.arke.sample",
            "1.0.0",
            &keys,
        )
        .unwrap();

        // 绑定到其他版本的签名必须被客户端拒绝。
        let wrong = minisign::sign(
            None,
            &pair.sk,
            std::io::Cursor::new(&bytes),
            Some("file:com.arke.sample-1.0.0.xarke-plugin id:com.arke.sample version:9.9.9"),
            Some(SIGNATURE_COMMENT),
        )
        .unwrap();
        assert!(
            arke_plugins::registry::verify_package(
                &bytes,
                &wrong.to_string(),
                filename,
                "com.arke.sample",
                "1.0.0",
                &keys,
            )
            .is_err()
        );

        // 不是受信任公钥对应的私钥会被拒绝，且不写出 .minisig。
        let other = minisign::KeyPair::generate_unencrypted_keypair().unwrap();
        let other_out = tmp.path().join("out-other");
        let other_pkg = pack_plugin(&dir, Some(&other_out)).unwrap();
        let err = sign_package_with(&other_pkg, &other.sk, std::slice::from_ref(&pair.pk))
            .unwrap_err()
            .to_string();
        assert!(err.contains("doesn't match"), "{err}");
        assert!(!other_out.join(format!("{filename}.minisig")).exists());
    }

    #[test]
    fn publish_dry_run_builds_registry_and_upload_plan() {
        let tmp = tempfile::tempdir().unwrap();
        let packages = tmp.path().join("packages");
        let v1 = tmp.path().join("v1");
        let pair = minisign::KeyPair::generate_unencrypted_keypair().unwrap();

        // 先打高版本再打低版本，registry 里必须按 semver 升序排列。
        let mut pkgs = Vec::new();
        for version in ["1.2.0", "1.0.0"] {
            let dir = tmp.path().join(format!("src-{version}"));
            sample_plugin(&dir, version);
            let out = packages.join("com.arke.sample").join(version);
            let pkg = pack_plugin(&dir, Some(&out)).unwrap();
            sign_package_with(&pkg, &pair.sk, std::slice::from_ref(&pair.pk)).unwrap();
            pkgs.push(pkg);
        }

        let uploads = stage_publish(&packages, &v1, true).unwrap();

        // registry.json 可被客户端解析，sha256/size 与包体一致。
        let text = std::fs::read_to_string(v1.join(INDEX_FILE)).unwrap();
        let index = RegistryIndex::parse(&text).unwrap();
        assert_eq!(index.schema, 1);
        let plugin = index.plugin("com.arke.sample").unwrap();
        assert_eq!(plugin.name, "Sample Plugin");
        assert_eq!(plugin.description, "A sample plugin");
        assert_eq!(plugin.author, "Arke");
        let versions: Vec<&str> = plugin.versions.iter().map(|v| v.version.as_str()).collect();
        assert_eq!(versions, ["1.0.0", "1.2.0"]);
        for (entry, pkg) in plugin.versions.iter().zip([&pkgs[1], &pkgs[0]]) {
            let bytes = std::fs::read(pkg).unwrap();
            assert_eq!(entry.sha256, crate::sha256_hex(&bytes));
            assert_eq!(entry.size, bytes.len() as u64);
            assert_eq!(
                entry.package,
                pkg.file_name().unwrap().to_string_lossy()
            );
            assert_eq!(entry.min_api_version.as_deref(), Some("1"));
            assert_eq!(entry.max_api_version.as_deref(), Some("1"));
        }

        // 上传计划：索引 + 签名在前，随后是每个包的包体/.minisig/.sha256。
        let keys: Vec<&str> = uploads.iter().map(|u| u.key.as_str()).collect();
        assert_eq!(
            keys,
            [
                "plugins/v1/registry.json",
                "plugins/v1/registry.json.minisig",
                "plugins/v1/packages/com.arke.sample/1.0.0/com.arke.sample-1.0.0.xarke-plugin",
                "plugins/v1/packages/com.arke.sample/1.0.0/com.arke.sample-1.0.0.xarke-plugin.minisig",
                "plugins/v1/packages/com.arke.sample/1.0.0/com.arke.sample-1.0.0.xarke-plugin.sha256",
                "plugins/v1/packages/com.arke.sample/1.2.0/com.arke.sample-1.2.0.xarke-plugin",
                "plugins/v1/packages/com.arke.sample/1.2.0/com.arke.sample-1.2.0.xarke-plugin.minisig",
                "plugins/v1/packages/com.arke.sample/1.2.0/com.arke.sample-1.2.0.xarke-plugin.sha256",
            ]
        );
        // dry-run 只打印 cf 命令、不调用 cf：命令形态与 MIME 映射。
        let registry_cmd = cf_put_command(&uploads[0], "xarke");
        assert!(
            registry_cmd.starts_with(
                "cf r2 objects put plugins/v1/registry.json --bucket-name xarke --file "
            ),
            "{registry_cmd}"
        );
        assert!(
            registry_cmd.ends_with("--content-type application/json"),
            "{registry_cmd}"
        );
        assert!(
            cf_put_command(&uploads[1], "xarke").contains("--content-type text/plain"),
            "registry signature is text/plain"
        );
        assert!(
            cf_put_command(&uploads[2], "xarke")
                .contains("--content-type application/octet-stream"),
            "package is application/octet-stream"
        );
        // 每个将上传的包文件都已落盘。
        for upload in &uploads[2..] {
            assert!(upload.path.is_file(), "{}", upload.path.display());
        }
    }

    #[test]
    fn publish_requires_package_signatures_outside_dry_run() {
        let tmp = tempfile::tempdir().unwrap();
        let packages = tmp.path().join("packages");
        let v1 = tmp.path().join("v1");
        let dir = tmp.path().join("src");
        sample_plugin(&dir, "1.0.0");
        pack_plugin(&dir, Some(&packages.join("com.arke.sample").join("1.0.0"))).unwrap();

        // 非 dry-run：缺包签名必须报错并指出 plugin-sign，不写 registry.json。
        let err = stage_publish(&packages, &v1, false)
            .unwrap_err()
            .to_string();
        assert!(err.contains(".minisig") && err.contains("plugin-sign"), "{err}");
        assert!(!v1.join(INDEX_FILE).exists());

        // dry-run：缺包签名只提示跳过该 .minisig 上传，其余照常。
        let uploads = stage_publish(&packages, &v1, true).unwrap();
        assert!(v1.join(INDEX_FILE).is_file());
        let keys: Vec<&str> = uploads.iter().map(|u| u.key.as_str()).collect();
        assert!(keys.contains(&"plugins/v1/registry.json"));
        assert!(keys.contains(&"plugins/v1/registry.json.minisig"));
        assert!(keys.contains(&"plugins/v1/packages/com.arke.sample/1.0.0/com.arke.sample-1.0.0.xarke-plugin"));
        assert!(keys.contains(&"plugins/v1/packages/com.arke.sample/1.0.0/com.arke.sample-1.0.0.xarke-plugin.sha256"));
        assert!(!keys.iter().any(|key| key.ends_with(".xarke-plugin.minisig")));
    }

    /// 纯数据插件（主题 / 图标包）：无需 plugin.wasm 即可校验与打包，坏资产被拒绝。
    #[test]
    fn validates_and_packs_data_only_plugins() {
        let tmp = tempfile::tempdir().unwrap();
        let theme = tmp.path().join("theme");
        std::fs::create_dir_all(theme.join("assets")).unwrap();
        std::fs::write(
            theme.join(MANIFEST_FILE),
            MANIFEST.replace("api_version = \"1\"", "api_version = \"1\"
kind = \"theme\""),
        )
        .unwrap();
        std::fs::write(
            theme.join("assets/theme.json"),
            r##"{"light":{"surface":"#ffffff","ink":"#111111","signal":"#0b5fd0","on_signal":"#ffffff"}}"##,
        )
        .unwrap();
        assert!(validate_plugin_dir(&theme).unwrap().is_data_only());
        assert!(!theme.join(WASM_FILE).exists());

        // 打包：zip 只含 plugin.toml 与 assets/**，没有 plugin.wasm。
        let out = tmp.path().join("out");
        let pkg = pack_plugin(&theme, Some(&out)).unwrap();
        let mut archive = zip::ZipArchive::new(std::fs::File::open(&pkg).unwrap()).unwrap();
        let mut names: Vec<String> = Vec::new();
        for index in 0..archive.len() {
            names.push(archive.by_index(index).unwrap().name().unwrap().into_owned());
        }
        names.sort();
        assert_eq!(
            names,
            vec!["assets/theme.json".to_owned(), "plugin.toml".to_owned()]
        );

        // 损坏的主题资产（缺必需令牌 / 对比度不足）被拒绝。
        std::fs::write(theme.join("assets/theme.json"), "{}").unwrap();
        assert!(validate_plugin_dir(&theme).is_err());

        // 图标包：合法映射通过，恶意 SVG 条目在加载时被忽略（不算清单校验失败）。
        let pack = tmp.path().join("pack");
        std::fs::create_dir_all(pack.join("assets/icons")).unwrap();
        std::fs::write(
            pack.join(MANIFEST_FILE),
            MANIFEST.replace("api_version = \"1\"", "api_version = \"1\"
kind = \"icon-pack\""),
        )
        .unwrap();
        std::fs::write(
            pack.join("assets/icons.json"),
            r#"{"extensions":{"rs":"icons/rust.svg"}}"#,
        )
        .unwrap();
        std::fs::write(
            pack.join("assets/icons/rust.svg"),
            "<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 16 16\"><path d=\"M0 0h16v16H0z\"/></svg>",
        )
        .unwrap();
        assert!(validate_plugin_dir(&pack).unwrap().is_data_only());
        // 缺少 assets/icons.json 的图标包被拒绝。
        std::fs::remove_file(pack.join("assets/icons.json")).unwrap();
        assert!(validate_plugin_dir(&pack).is_err());
    }
}
