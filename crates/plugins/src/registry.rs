//! Cloudflare R2 / 第三方源的插件索引发现、验签、下载与离线缓存。
//!
//! 索引与插件包都由发布者用 minisign 私钥签名：
//!
//! * 索引签名 trusted_comment 绑定 `file:registry.json schema:1`；
//! * 包签名 trusted_comment 绑定 `file:<pkg> id:<plugin-id> version:<version>`，
//!   防止旧包或他包被重放。
//!
//! 官方源必须命中内置公钥；第三方源可绑定自定义公钥（无公钥时仅做 HTTPS +
//! SHA-256 校验，由上层显式标记风险）。网络失败时回退到上次验签通过的索引缓存。

use std::fs::OpenOptions;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use minisign_verify::{PublicKey, Signature};
use serde::{Deserialize, Serialize};

use crate::error::{PluginError, PluginResult};
use crate::http::HttpClient;
use crate::util::{self, atomic_replace};

/// 官方 R2 仓库根地址（`https://xarke.180402.xyz/plugins/v1`）。
pub const OFFICIAL_BASE_URL: &str = "https://xarke.180402.xyz/plugins/v1";
/// 索引文件名（`registry.json`）。
pub const INDEX_FILE: &str = "registry.json";
/// 插件包 ZIP 后缀（`.xarke-plugin`）。
pub const PACKAGE_SUFFIX: &str = ".xarke-plugin";

/// 插件分发源的信任层级。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PluginSource {
    /// 官方 R2 源：强制内置公钥验签。
    #[default]
    Official,
    /// 用户自定义第三方源：可选自定义公钥。
    ThirdParty,
    /// 本地侧载（离线 zip 或本地开发目录）：不验签。
    Local,
}

/// 一个可用的插件分发源。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Source {
    /// 信任层级。
    pub source: PluginSource,
    /// 展示名（官方源为空，第三方源为设置页里的名称）。
    pub name: String,
    /// 索引根地址（不含 `registry.json`）。
    pub base_url: String,
    /// 允许验签的 minisign 公钥集合；本地源恒为空。
    pub public_keys: Vec<String>,
}

impl Source {
    /// 构造官方源；公钥由宿主（`update_sig.rs` 同源）注入。
    #[must_use]
    pub fn official(public_keys: &[String]) -> Self {
        Self {
            source: PluginSource::Official,
            name: String::new(),
            base_url: OFFICIAL_BASE_URL.to_owned(),
            public_keys: public_keys.to_vec(),
        }
    }

    /// 构造第三方源。
    #[must_use]
    pub const fn third_party(name: String, base_url: String, public_keys: Vec<String>) -> Self {
        Self {
            source: PluginSource::ThirdParty,
            name,
            base_url,
            public_keys,
        }
    }

    /// 索引地址。
    fn registry_url(&self) -> String {
        format!("{}/{}", self.base_url.trim_end_matches('/'), INDEX_FILE)
    }

    /// 索引签名地址。
    fn signature_url(&self) -> String {
        format!("{}.minisig", self.registry_url())
    }

    /// 插件包地址。
    fn package_url(&self, id: &str, version: &str, filename: &str) -> String {
        format!(
            "{}/packages/{id}/{version}/{filename}",
            self.base_url.trim_end_matches('/')
        )
    }
}

/// 插件目录中一个插件版本条目。
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct RegistryVersion {
    /// `semver` 版本号。
    pub version: String,
    /// 支持的最低宿主 API 版本（`None` 表示无下限）。
    #[serde(default)]
    pub min_api_version: Option<String>,
    /// 支持的最高宿主 API 版本（`None` 表示无上限）。
    #[serde(default)]
    pub max_api_version: Option<String>,
    /// 包文件名；缺省按 `<id>-<version>.xarke-plugin` 推导。
    #[serde(default)]
    pub package: String,
    /// 包体 SHA-256（小写十六进制）。
    #[serde(default)]
    pub sha256: String,
    /// 包体解压前字节数（用于进度条，`0` 表示未知）。
    #[serde(default)]
    pub size: u64,
}

impl RegistryVersion {
    /// 返回该版本的包文件名，缺省时按约定推导。
    #[must_use]
    pub fn package_name(&self, id: &str) -> String {
        if self.package.is_empty() {
            format!("{id}-{}{PACKAGE_SUFFIX}", self.version)
        } else {
            self.package.clone()
        }
    }
}

/// 插件目录中的一个插件及其全部版本。
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct RegistryPlugin {
    /// 插件 ID。
    pub id: String,
    /// 展示名。
    #[serde(default)]
    pub name: String,
    /// 简介。
    #[serde(default)]
    pub description: String,
    /// 作者。
    #[serde(default)]
    pub author: String,
    /// 该插件全部（历史 + 当前）版本。
    #[serde(default)]
    pub versions: Vec<RegistryVersion>,
}

impl RegistryPlugin {
    /// 返回该插件所有与 `host_api` 兼容的版本（原顺序）。
    #[must_use]
    pub fn compatible_versions(&self, host_api: &str) -> Vec<&RegistryVersion> {
        self.versions
            .iter()
            .filter(|v| {
                api_compatible(
                    host_api,
                    v.min_api_version.as_deref(),
                    v.max_api_version.as_deref(),
                )
            })
            .collect()
    }

    /// 推荐当前宿主可用的最高版本（`semver` 最大者）。
    #[must_use]
    pub fn recommend(&self, host_api: &str) -> Option<&RegistryVersion> {
        self.compatible_versions(host_api)
            .into_iter()
            .max_by(|a, b| compare_versions(&a.version, &b.version))
    }
}

/// 解析后的 `registry.json`。
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct RegistryIndex {
    /// 索引 schema 版本，当前仅支持 `1`。
    #[serde(default)]
    pub schema: u32,
    /// 全部插件。
    #[serde(default)]
    pub plugins: Vec<RegistryPlugin>,
}

/// 插件索引 schema 版本。
const SCHEMA: u32 = 1;

impl RegistryIndex {
    /// 解析并校验索引文本。
    pub fn parse(text: &str) -> PluginResult<Self> {
        let index: Self = serde_json::from_str(text)
            .map_err(|e| PluginError::State(format!("索引 JSON 无法解析：{e}")))?;
        if index.schema != SCHEMA {
            return Err(PluginError::State(format!(
                "不支持的索引 schema `{}`，当前仅支持 `{SCHEMA}`",
                index.schema
            )));
        }
        for plugin in &index.plugins {
            if plugin.id.trim().is_empty() {
                return Err(PluginError::State("索引包含空插件 ID".to_owned()));
            }
            for version in &plugin.versions {
                if version.version.trim().is_empty() {
                    return Err(PluginError::State(format!(
                        "插件 `{}` 包含空版本号",
                        plugin.id
                    )));
                }
                let sha = version.sha256.trim();
                if !(sha.len() == 64 && sha.bytes().all(|b| b.is_ascii_hexdigit())) {
                    return Err(PluginError::State(format!(
                        "插件 `{}@{}` 的 sha256 非法",
                        plugin.id, version.version
                    )));
                }
            }
        }
        Ok(index)
    }

    /// 查找指定 ID 的插件。
    #[must_use]
    pub fn plugin(&self, id: &str) -> Option<&RegistryPlugin> {
        self.plugins.iter().find(|p| p.id == id)
    }

    /// 返回该插件所有与 `host_api` 兼容的版本（原顺序）。
    #[must_use]
    pub fn compatible_versions<'a>(
        &'a self,
        id: &str,
        host_api: &str,
    ) -> Vec<&'a RegistryVersion> {
        self.plugin(id)
            .map_or_else(Vec::new, |plugin| plugin.compatible_versions(host_api))
    }

    /// 推荐当前宿主可用的最高版本（`semver` 最大者）。
    #[must_use]
    pub fn recommend<'a>(&'a self, id: &str, host_api: &str) -> Option<&'a RegistryVersion> {
        self.plugin(id).and_then(|plugin| plugin.recommend(host_api))
    }
}

/// 按 `semver` 比较两个版本号；非法版本按 `Ordering::Less` 处理，避免影响排序。
fn compare_versions(a: &str, b: &str) -> std::cmp::Ordering {
    match (a.parse::<semver::Version>(), b.parse::<semver::Version>()) {
        (Ok(x), Ok(y)) => x.cmp(&y),
        (Ok(_), Err(_)) => std::cmp::Ordering::Greater,
        (Err(_), Ok(_)) => std::cmp::Ordering::Less,
        (Err(_), Err(_)) => std::cmp::Ordering::Equal,
    }
}

/// 判断宿主 API 版本是否落在 `[min, max]` 区间内。
///
/// 版本串按主版本号对齐（`1`、`1.0`、`1.0.0` 视为同主版本）；`None` 表示无上下限。
fn api_compatible(host: &str, min: Option<&str>, max: Option<&str>) -> bool {
    let Some(host_major) = api_major(host) else {
        return false;
    };
    let above_min = min.and_then(api_major).is_none_or(|m| host_major >= m);
    let below_max = max.and_then(api_major).is_none_or(|m| host_major <= m);
    above_min && below_max
}

/// 解析版本号的主版本号（`"1"` / `"1.0"` 均得到 `1`）。
fn api_major(v: &str) -> Option<u64> {
    v.trim().split('.').next()?.parse().ok()
}

/// 一次索引拉取的结果：网络索引或离线缓存。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FetchedIndex {
    /// 解析后的索引。
    pub index: RegistryIndex,
    /// 是否来自离线缓存（网络失败后的回退）。
    pub from_cache: bool,
}

/// 插件仓库客户端：封装索引拉取、验签缓存、包下载与包验签。
pub struct RegistryClient {
    http: Arc<dyn HttpClient>,
    cache_dir: PathBuf,
}

impl RegistryClient {
    /// 以注入的 HTTP 后端与缓存根目录构造客户端。
    #[must_use]
    pub fn new(http: Arc<dyn HttpClient>, cache_dir: PathBuf) -> Self {
        Self { http, cache_dir }
    }

    /// 拉取并验签 `source` 的索引；网络失败时回退到本地缓存。
    pub fn fetch_index(&self, source: &Source) -> PluginResult<FetchedIndex> {
        let cache_path = self.cache_path(source);
        match self.fetch_and_verify_index(source, &cache_path) {
            Ok(index) => Ok(FetchedIndex {
                index,
                from_cache: false,
            }),
            Err(net @ PluginError::Network(_)) => match cached_index(&cache_path) {
                Ok(index) => Ok(FetchedIndex {
                    index,
                    from_cache: true,
                }),
                Err(_) => Err(net),
            },
            Err(e) => Err(e),
        }
    }

    /// 续传下载 `version` 的插件包到 `dest`（`dest` 为 `.part` 文件）。
    ///
    /// `progress(done, total)` 每块回调，返回 `false` 取消下载并保留已写部分。
    pub fn download_package(
        &self,
        source: &Source,
        id: &str,
        version: &RegistryVersion,
        dest: &Path,
        progress: &mut dyn FnMut(u64, Option<u64>) -> bool,
    ) -> PluginResult<()> {
        let filename = version.package_name(id);
        let url = source.package_url(id, &version.version, &filename);
        let mut file = OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(dest)?;
        let mut cancelled = false;
        let result = self
            .http
            .download_resumed(&url, &mut file, &mut |done, total| {
                if progress(done, total) {
                    true
                } else {
                    cancelled = true;
                    false
                }
            });
        if cancelled {
            return Err(PluginError::Cancelled("下载已取消".to_owned()));
        }
        result
    }

    /// 校验已下载包体：minisign 签名 + SHA-256（摘要取自已验证的索引）。
    pub fn verify_package(
        &self,
        source: &Source,
        id: &str,
        version: &RegistryVersion,
        data: &[u8],
        signature: &str,
    ) -> PluginResult<()> {
        verify_package(
            data,
            signature,
            &version.package_name(id),
            id,
            &version.version,
            &source.public_keys,
        )?;
        verify_sha256(data, &version.sha256)
    }

    /// 拉取 `version` 的插件包签名文本（`.minisig`）。
    pub fn package_signature(
        &self,
        source: &Source,
        id: &str,
        version: &RegistryVersion,
    ) -> PluginResult<String> {
        let filename = version.package_name(id);
        let url = format!(
            "{}.minisig",
            source.package_url(id, &version.version, &filename)
        );
        self.http.get_text(&url)
    }

    /// 网络拉取 + 验签，并把已验证字节写入缓存。
    fn fetch_and_verify_index(
        &self,
        source: &Source,
        cache_path: &Path,
    ) -> PluginResult<RegistryIndex> {
        let registry_text = self.http.get_text(&source.registry_url())?;
        let signature = self.http.get_text(&source.signature_url())?;
        verify_index(registry_text.as_bytes(), &signature, &source.public_keys)?;
        let index = RegistryIndex::parse(&registry_text)?;
        if let Some(parent) = cache_path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        atomic_replace(cache_path, registry_text.as_bytes()).map_err(PluginError::Io)?;
        Ok(index)
    }

    /// 计算源的缓存路径：官方源用固定名，第三方源按地址摘要命名。
    fn cache_path(&self, source: &Source) -> PathBuf {
        let key = if source.source == PluginSource::Official {
            "official".to_owned()
        } else {
            util::sha256_hex(source.base_url.as_bytes())
        };
        self.cache_dir.join("registries").join(format!("{key}.json"))
    }
}

/// 读取索引缓存并解析（缓存字节在写入时已验签）。
fn cached_index(cache_path: &Path) -> PluginResult<RegistryIndex> {
    let bytes = std::fs::read(cache_path).map_err(PluginError::Io)?;
    let text = std::str::from_utf8(&bytes)
        .map_err(|e| PluginError::State(format!("索引缓存非 UTF-8：{e}")))?;
    RegistryIndex::parse(text)
}

/// 用公钥集合验签索引字节，并核对 trusted_comment 绑定。
pub fn verify_index(data: &[u8], signature: &str, keys: &[String]) -> PluginResult<()> {
    let signature = verify_signature(data, signature, keys)?;
    let file = trusted_field(&signature, "file:");
    let schema = trusted_field(&signature, "schema:");
    if file.is_some_and(|f| f.eq_ignore_ascii_case(INDEX_FILE)) && schema == Some("1") {
        Ok(())
    } else {
        Err(PluginError::Signature(
            "索引签名绑定的文件或 schema 不匹配".to_owned(),
        ))
    }
}

/// 用公钥集合验签包体字节，并核对 trusted_comment 绑定的文件名、ID 与版本。
pub fn verify_package(
    data: &[u8],
    signature: &str,
    filename: &str,
    id: &str,
    version: &str,
    keys: &[String],
) -> PluginResult<()> {
    let signature = verify_signature(data, signature, keys)?;
    let same_file = trusted_field(&signature, "file:").is_some_and(|f| f == filename);
    let same_id = trusted_field(&signature, "id:") == Some(id);
    let same_version = trusted_field(&signature, "version:") == Some(version);
    if same_file && same_id && same_version {
        Ok(())
    } else {
        Err(PluginError::Signature(
            "插件包签名绑定的文件名、ID 或版本不匹配".to_owned(),
        ))
    }
}

/// 用任一可信公钥验签字节；失败返回语义化错误。
fn verify_signature(data: &[u8], signature: &str, keys: &[String]) -> PluginResult<Signature> {
    let signature = Signature::decode(signature)
        .map_err(|e| PluginError::Signature(format!("签名无法解析：{e}")))?;
    let signed = keys
        .iter()
        .filter_map(|key| PublicKey::from_base64(key).ok())
        .any(|key| key.verify(data, &signature, false).is_ok());
    if signed {
        Ok(signature)
    } else {
        Err(PluginError::Signature(
            "签名不属于任何可信公钥".to_owned(),
        ))
    }
}

/// 读取签名 trusted_comment 中 `name` 字段的值。
fn trusted_field<'a>(signature: &'a Signature, name: &str) -> Option<&'a str> {
    signature
        .trusted_comment()
        .split_whitespace()
        .find_map(|part| part.strip_prefix(name))
}

/// 校验字节序列的 SHA-256（期望值为小写十六进制）。
fn verify_sha256(data: &[u8], expected: &str) -> PluginResult<()> {
    let actual = util::sha256_hex(data);
    if actual.eq_ignore_ascii_case(expected.trim()) {
        Ok(())
    } else {
        Err(PluginError::Hash(format!(
            "SHA-256 不匹配（期望 {expected}，实际 {actual}）"
        )))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 测试密钥：生成密钥对、输出公钥与签名。
    struct TestKey {
        pk: String,
        sk: minisign::SecretKey,
    }

    impl TestKey {
        fn new() -> Result<Self, minisign::PError> {
            let pair = minisign::KeyPair::generate_unencrypted_keypair()?;
            Ok(Self {
                pk: pair.pk.to_base64(),
                sk: pair.sk,
            })
        }

        fn sign(&self, data: &[u8], comment: &str) -> Result<String, minisign::PError> {
            Ok(minisign::sign(None, &self.sk, data, Some(comment), None)?.to_string())
        }
    }

    fn key_error(e: minisign::PError) -> PluginError {
        PluginError::Engine(e.to_string())
    }

    fn index_json() -> String {
        r#"{
  "schema": 1,
  "plugins": [
    {
      "id": "com.arke.sample",
      "name": "Sample",
      "description": "demo",
      "author": "arke",
      "versions": [
        {"version": "0.9.0", "min_api_version": "1", "max_api_version": "1",
         "package": "com.arke.sample-0.9.0.xarke-plugin",
         "sha256": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"},
        {"version": "1.0.0", "min_api_version": "1", "max_api_version": "1",
         "package": "com.arke.sample-1.0.0.xarke-plugin",
         "sha256": "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb"}
      ]
    }
  ]
}"#
        .to_owned()
    }

    #[test]
    fn parses_and_recommends_latest_compatible() -> PluginResult<()> {
        let index = RegistryIndex::parse(&index_json())?;
        assert_eq!(index.schema, 1);
        assert!(index.plugin("com.arke.sample").is_some());
        let rec = index.recommend("com.arke.sample", "1");
        assert_eq!(rec.map(|v| v.version.as_str()), Some("1.0.0"));
        assert!(index.compatible_versions("missing", "1").is_empty());
        Ok(())
    }

    #[test]
    fn filters_versions_outside_api_range() -> PluginResult<()> {
        let sha = "a".repeat(64);
        let json = format!(
            r#"{{"schema":1,"plugins":[{{"id":"a.b.c","versions":[
            {{"version":"1.0.0","min_api_version":"2","sha256":"{sha}"}},
            {{"version":"2.0.0","max_api_version":"0","sha256":"{sha}"}},
            {{"version":"3.0.0","sha256":"{sha}"}}
        ]}}]}}"#
        );
        let index = RegistryIndex::parse(&json)?;
        let versions = index.compatible_versions("a.b.c", "1");
        assert_eq!(versions.len(), 1);
        assert_eq!(versions[0].version, "3.0.0");
        Ok(())
    }

    #[test]
    fn rejects_unknown_schema() {
        let json = r#"{"schema":9,"plugins":[]}"#;
        assert!(matches!(
            RegistryIndex::parse(json),
            Err(PluginError::State(_))
        ));
    }

    #[test]
    fn verifies_index_signature_binding() -> PluginResult<()> {
        let key = TestKey::new().map_err(key_error)?;
        let data = index_json().into_bytes();
        let good = key.sign(&data, "file:registry.json schema:1").map_err(key_error)?;
        assert!(verify_index(&data, &good, std::slice::from_ref(&key.pk)).is_ok());

        // 绑定到其他文件或 schema 的签名必须被拒。
        let other = key.sign(&data, "file:other.json schema:1").map_err(key_error)?;
        assert!(matches!(
            verify_index(&data, &other, std::slice::from_ref(&key.pk)),
            Err(PluginError::Signature(_))
        ));
        let schema2 = key
            .sign(&data, "file:registry.json schema:2")
            .map_err(key_error)?;
        assert!(matches!(
            verify_index(&data, &schema2, std::slice::from_ref(&key.pk)),
            Err(PluginError::Signature(_))
        ));
        // 篡改一个字节。
        let mut bad = data;
        bad[0] ^= 1;
        assert!(matches!(
            verify_index(&bad, &good, std::slice::from_ref(&key.pk)),
            Err(PluginError::Signature(_))
        ));
        Ok(())
    }

    #[test]
    fn verifies_package_signature_binding() -> PluginResult<()> {
        let key = TestKey::new().map_err(key_error)?;
        let data = b"wasm bytes".to_vec();
        let good = key
            .sign(
                &data,
                "file:com.arke.sample-1.0.0.xarke-plugin id:com.arke.sample version:1.0.0",
            )
            .map_err(key_error)?;
        assert!(verify_package(
            &data,
            &good,
            "com.arke.sample-1.0.0.xarke-plugin",
            "com.arke.sample",
            "1.0.0",
            std::slice::from_ref(&key.pk)
        )
        .is_ok());
        // 旧版本重放：签名绑定的版本与请求版本不同。
        assert!(matches!(
            verify_package(
                &data,
                &good,
                "com.arke.sample-1.0.0.xarke-plugin",
                "com.arke.sample",
                "0.9.0",
                std::slice::from_ref(&key.pk)
            ),
            Err(PluginError::Signature(_))
        ));
        // 他包重放。
        assert!(matches!(
            verify_package(
                &data,
                &good,
                "com.other-1.0.0.xarke-plugin",
                "com.arke.sample",
                "1.0.0",
                std::slice::from_ref(&key.pk)
            ),
            Err(PluginError::Signature(_))
        ));
        Ok(())
    }

    #[test]
    fn sha256_mismatch_is_refused() -> PluginResult<()> {
        let key = TestKey::new().map_err(key_error)?;
        let data = b"bytes".to_vec();
        let version = RegistryVersion {
            version: "1.0.0".to_owned(),
            min_api_version: None,
            max_api_version: None,
            package: String::new(),
            sha256: "c".repeat(64),
            size: 0,
        };
        let signature = key
            .sign(
                &data,
                "file:com.arke.sample-1.0.0.xarke-plugin id:com.arke.sample version:1.0.0",
            )
            .map_err(key_error)?;
        let client = RegistryClient::new(Arc::new(NoopHttp), PathBuf::from("unused"));
        let source = Source::official(&[key.pk]);
        assert!(matches!(
            client.verify_package(&source, "com.arke.sample", &version, &data, &signature),
            Err(PluginError::Hash(_))
        ));
        Ok(())
    }

    /// 测试用 HTTP 后端（本测试不会触发网络）。
    struct NoopHttp;

    impl HttpClient for NoopHttp {
        fn get_text(&self, _url: &str) -> PluginResult<String> {
            Err(PluginError::Network("noop".to_owned()))
        }

        fn download_resumed(
            &self,
            _url: &str,
            _file: &mut std::fs::File,
            _progress: &mut dyn FnMut(u64, Option<u64>) -> bool,
        ) -> PluginResult<()> {
            Err(PluginError::Network("noop".to_owned()))
        }
    }

    #[test]
    fn offline_fetch_falls_back_to_verified_cache() -> PluginResult<()> {
        let key = TestKey::new().map_err(key_error)?;
        let tmp = tempfile::tempdir()?;
        let source = Source::official(std::slice::from_ref(&key.pk));
        let client = RegistryClient::new(Arc::new(NoopHttp), tmp.path().to_path_buf());

        // 没有缓存且网络不可用：原样返回网络错误。
        assert!(matches!(
            client.fetch_index(&source),
            Err(PluginError::Network(_))
        ));

        // 模拟上次验签通过后写入的索引缓存：离线时回退并标记 from_cache。
        let cache_dir = tmp.path().join("registries");
        std::fs::create_dir_all(&cache_dir)?;
        std::fs::write(cache_dir.join("official.json"), index_json())?;
        let fetched = client.fetch_index(&source)?;
        assert!(fetched.from_cache);
        assert!(fetched.index.plugin("com.arke.sample").is_some());
        Ok(())
    }
}
