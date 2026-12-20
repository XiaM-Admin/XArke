//! 分发链路集成测试：零外网 loopback mock HTTP 服务 + 验签 + 续传 + 安装/回滚/卸载。
//!
//! 覆盖验收中的主链路：拉取签名索引 → 断点续传下载 → 权限确认（差异计算）→
//! 安装启用 → 检测新版本更新 → 回滚旧版本 → 卸载。

use std::collections::HashMap;
use std::fmt::Write as _;
use std::io::{Read as _, Seek as _, Write as _};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use arke_plugins::{
    HttpClient, PluginResult, PluginSource, PluginStore, RegistryClient, RegistryVersion, Source,
};
use parking_lot::RwLock;
use sha2::{Digest, Sha256};

/// 签名后的插件包元信息，便于测试共享。
struct SignedPackage {
    bytes: Vec<u8>,
    sha256: String,
    filename: String,
}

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

fn manifest_toml(version: &str) -> String {
    format!(
        r#"
[plugin]
id = "com.arke.sample"
name = "Sample"
version = "{version}"
api_version = "1"

[permissions]
storage = true
"#
    )
}

fn build_package(version: &str) -> Result<Vec<u8>, Box<dyn std::error::Error>> {
    let mut zip = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    let opts = zip::write::SimpleFileOptions::default()
        .compression_method(zip::CompressionMethod::Deflated);
    zip.start_file("plugin.toml", opts)?;
    zip.write_all(manifest_toml(version).as_bytes())?;
    zip.start_file("plugin.wasm", opts)?;
    zip.write_all(b"\0asm dummy")?;
    Ok(zip.finish()?.into_inner())
}

fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(64);
    for byte in digest {
        use std::fmt::Write as _;
        let _ = write!(out, "{byte:02x}");
    }
    out
}

/// 生成 `registry.json`（含给定版本）。
fn registry_json(versions: &[&SignedPackage]) -> String {
    let mut list = String::new();
    for (i, p) in versions.iter().enumerate() {
        if i > 0 {
            list.push(',');
        }
        let _ = write!(
            list,
            r#"{{"version":"{}","min_api_version":"1","max_api_version":"1","package":"{}","sha256":"{}"}}"#,
            package_version(p),
            p.filename,
            p.sha256
        );
    }
    format!(
        r#"{{"schema":1,"plugins":[{{"id":"com.arke.sample","name":"Sample","versions":[{list}]}}]}}"#
    )
}

fn package_version(pkg: &SignedPackage) -> String {
    // 文件名 `com.arke.sample-<ver>.xarke-plugin`，取出中间版本段。
    pkg.filename
        .trim_start_matches("com.arke.sample-")
        .trim_end_matches(".xarke-plugin")
        .to_owned()
}

/// 极简 HTTP 服务：按请求路径返回共享表中的字节，支持 `Range: bytes=N-` 续传。
struct Server {
    addr: String,
    shutdown: Arc<AtomicBool>,
    handle: Option<std::thread::JoinHandle<()>>,
}

impl Server {
    fn start(routes: Arc<RwLock<HashMap<String, Vec<u8>>>>) -> Result<Self, Box<dyn std::error::Error>> {
        let listener = TcpListener::bind("127.0.0.1:0")?;
        listener.set_nonblocking(true)?;
        let addr = listener.local_addr()?;
        let shutdown = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&shutdown);
        let handle = std::thread::spawn(move || {
            while !flag.load(Ordering::Relaxed) {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        // Windows 上 accept 出的 socket 可能继承监听者的非阻塞模式，
                        // 显式恢复阻塞以免读请求时偶发 WouldBlock。
                        let _ = stream.set_nonblocking(false);
                        let _ = handle_connection(&mut stream, &routes);
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        std::thread::sleep(std::time::Duration::from_millis(2));
                    }
                    Err(_) => break,
                }
            }
        });
        Ok(Self {
            addr: format!("http://{addr}"),
            shutdown,
            handle: Some(handle),
        })
    }

    fn stop(&mut self) {
        self.shutdown.store(true, Ordering::Relaxed);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.stop();
    }
}

fn handle_connection(
    stream: &mut TcpStream,
    routes: &Arc<RwLock<HashMap<String, Vec<u8>>>>,
) -> std::io::Result<()> {
    let mut buf = [0_u8; 4096];
    let mut read = 0;
    loop {
        let n = stream.read(&mut buf[read..])?;
        if n == 0 {
            return Ok(());
        }
        read += n;
        if read >= 4 && &buf[read - 4..read] == b"\r\n\r\n" {
            break;
        }
    }
    let head = std::str::from_utf8(&buf[..read]).unwrap_or_default();
    let mut lines = head.split("\r\n");
    let request_line = lines.next().unwrap_or_default();
    let path = request_line
        .split_whitespace()
        .nth(1)
        .unwrap_or("/")
        .to_owned();
    let range_start = head
        .lines()
        .find_map(|l| l.strip_prefix("Range: bytes="))
        .and_then(|v| v.split('-').next())
        .and_then(|v| v.parse::<u64>().ok());

    let body = routes.read().get(&path).cloned();
    let Some(full) = body else {
        let _ = stream.write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
        return Ok(());
    };
    match range_start {
        Some(start) if start < full.len() as u64 => {
            let chunk = &full[start as usize..];
            let end = full.len() as u64 - 1;
            let header = format!(
                "HTTP/1.1 206 Partial Content\r\nContent-Range: bytes {start}-{end}/{}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                full.len(),
                chunk.len()
            );
            stream.write_all(header.as_bytes())?;
            stream.write_all(chunk)?;
        }
        _ => {
            let header = format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                full.len()
            );
            stream.write_all(header.as_bytes())?;
            stream.write_all(&full)?;
        }
    }
    Ok(())
}

/// 基于 `TcpStream` 的 mock HTTP 后端。
struct MockHttp {
    addr: String,
}

impl MockHttp {
    fn path(&self, url: &str) -> String {
        url.trim_start_matches(&self.addr).to_owned()
    }

    fn request(&self, path: &str, start: Option<u64>) -> std::io::Result<(u16, u64, Vec<u8>)> {
        let mut stream = TcpStream::connect(self.addr.trim_start_matches("http://"))?;
        let range = match start {
            Some(s) => format!("Range: bytes={s}-\r\n"),
            None => String::new(),
        };
        let req = format!("GET {path} HTTP/1.1\r\nHost: mock\r\n{range}Connection: close\r\n\r\n");
        stream.write_all(req.as_bytes())?;

        let mut response = Vec::new();
        let mut buf = [0_u8; 8192];
        loop {
            let n = stream.read(&mut buf)?;
            if n == 0 {
                break;
            }
            response.extend_from_slice(&buf[..n]);
        }
        let split = response
            .windows(4)
            .position(|w| w == b"\r\n\r\n")
            .map_or(0, |i| i + 4);
        let head = std::str::from_utf8(&response[..split]).unwrap_or_default();
        let status: u16 = head
            .split_whitespace()
            .nth(1)
            .and_then(|s| s.parse().ok())
            .unwrap_or(0);
        let total: u64 = head
            .lines()
            .find_map(|l| l.strip_prefix("Content-Range: bytes "))
            .and_then(|l| l.split('/').nth(1))
            .and_then(|v| v.parse().ok())
            .or_else(|| {
                head.lines()
                    .find_map(|l| l.strip_prefix("Content-Length: "))
                    .and_then(|v| v.parse().ok())
            })
            .unwrap_or(0);
        Ok((status, total, response[split..].to_vec()))
    }
}

impl HttpClient for MockHttp {
    fn get_text(&self, url: &str) -> PluginResult<String> {
        let path = self.path(url);
        let (status, _total, body) = self
            .request(&path, None)
            .map_err(|e| arke_plugins::PluginError::Network(e.to_string()))?;
        if status != 200 {
            return Err(arke_plugins::PluginError::Network(format!(
                "HTTP {status}"
            )));
        }
        String::from_utf8(body).map_err(|e| arke_plugins::PluginError::Network(e.to_string()))
    }

    fn download_resumed(
        &self,
        url: &str,
        file: &mut std::fs::File,
        progress: &mut dyn FnMut(u64, Option<u64>) -> bool,
    ) -> PluginResult<()> {
        let path = self.path(url);
        let mut current = file
            .metadata()
            .map_err(arke_plugins::PluginError::Io)?
            .len();
        let (status, total, body) = self
            .request(&path, Some(current))
            .map_err(|e| arke_plugins::PluginError::Network(e.to_string()))?;
        if status == 200 {
            // 服务端未按 Range 返回（重置续传进度）。
            file.set_len(0).map_err(arke_plugins::PluginError::Io)?;
            file.seek(std::io::SeekFrom::Start(0))
                .map_err(arke_plugins::PluginError::Io)?;
            current = 0;
        } else {
            file.seek(std::io::SeekFrom::End(0))
                .map_err(arke_plugins::PluginError::Io)?;
        }
        for chunk in body.chunks(8) {
            file.write_all(chunk).map_err(arke_plugins::PluginError::Io)?;
            current += chunk.len() as u64;
            if !progress(current, Some(total)) {
                return Err(arke_plugins::PluginError::Cancelled(
                    "测试取消".to_owned(),
                ));
            }
        }
        Ok(())
    }
}

/// 生成签名包元信息。
fn signed_package(version: &str, bytes: Vec<u8>) -> SignedPackage {
    SignedPackage {
        sha256: sha256_hex(&bytes),
        filename: format!("com.arke.sample-{version}.xarke-plugin"),
        bytes,
    }
}

/// 将一组分发资源写入 mock 路由表。
fn put_routes(
    routes: &Arc<RwLock<HashMap<String, Vec<u8>>>>,
    version: &str,
    package: Vec<u8>,
    package_sig: String,
    registry: Vec<u8>,
    registry_sig: String,
) {
    let id = "com.arke.sample";
    let mut map = routes.write();
    map.insert("/plugins/v1/registry.json".to_owned(), registry);
    map.insert(
        "/plugins/v1/registry.json.minisig".to_owned(),
        registry_sig.into_bytes(),
    );
    map.insert(
        format!("/plugins/v1/packages/{id}/{version}/{id}-{version}.xarke-plugin"),
        package,
    );
    map.insert(
        format!("/plugins/v1/packages/{id}/{version}/{id}-{version}.xarke-plugin.minisig"),
        package_sig.into_bytes(),
    );
    drop(map);
}

/// 下载、验签并返回插件包字节。
fn download_verify(
    client: &RegistryClient,
    source: &Source,
    version: &RegistryVersion,
    part: &std::path::Path,
) -> Result<Vec<u8>, Box<dyn std::error::Error>> {
    client.download_package(source, "com.arke.sample", version, part, &mut |_d, _t| true)?;
    let data = std::fs::read(part)?;
    let sig = client.package_signature(source, "com.arke.sample", version)?;
    client.verify_package(source, "com.arke.sample", version, &data, &sig)?;
    Ok(data)
}

/// 拉取索引并返回推荐版本。
fn fetch_recommend(
    client: &RegistryClient,
    source: &Source,
    api: &str,
) -> Result<RegistryVersion, Box<dyn std::error::Error>> {
    let fetched = client.fetch_index(source)?;
    let version = fetched
        .index
        .recommend("com.arke.sample", api)
        .ok_or("no version")?;
    Ok(version.clone())
}

/// 首次安装：校验权限差异并断言启用。
fn install_first(
    store: &PluginStore,
    source: &Source,
    data: Vec<u8>,
) -> Result<(), Box<dyn std::error::Error>> {
    let staged = store.stage_package(&data)?;
    let delta = store.permission_delta("com.arke.sample", &staged.manifest);
    assert!(delta.contains(&"storage".to_owned()));
    store.with_install_lock("com.arke.sample", || {
        store.install(staged, PluginSource::Official, &source.base_url)
    })?;
    assert!(
        store
            .installed("com.arke.sample")?
            .is_some_and(|p| p.enabled && p.version == "1.0.0")
    );
    Ok(())
}

/// 更新安装并断言版本。
fn install_version(
    store: &PluginStore,
    source: &Source,
    data: Vec<u8>,
    expected: &str,
) -> Result<(), Box<dyn std::error::Error>> {
    let staged = store.stage_package(&data)?;
    store.with_install_lock("com.arke.sample", || {
        store.install(staged, PluginSource::Official, &source.base_url)
    })?;
    assert_eq!(
        store.installed("com.arke.sample")?.map(|p| p.version),
        Some(expected.to_owned())
    );
    Ok(())
}

#[test]
fn full_distribution_flow() -> Result<(), Box<dyn std::error::Error>> {
    let key = TestKey::new()?;
    let v1 = signed_package("1.0.0", build_package("1.0.0")?);
    let v2 = signed_package("2.0.0", build_package("2.0.0")?);

    let registry_v1 = registry_json(&[&v1]);
    let registry_sig_v1 = key.sign(registry_v1.as_bytes(), "file:registry.json schema:1")?;
    assert!(
        arke_plugins::registry::verify_index(
            registry_v1.as_bytes(),
            &registry_sig_v1,
            std::slice::from_ref(&key.pk)
        )
        .is_ok(),
        "签名后立即校验应通过"
    );
    let pkg_sig_v1 = key.sign(
        &v1.bytes,
        &format!("file:{} id:com.arke.sample version:1.0.0", v1.filename),
    )?;

    let routes = Arc::new(RwLock::new(HashMap::new()));
    put_routes(
        &routes,
        "1.0.0",
        v1.bytes.clone(),
        pkg_sig_v1,
        registry_v1.into_bytes(),
        registry_sig_v1,
    );
    let mut server = Server::start(Arc::clone(&routes))?;
    // 官方源地址固定，测试改用等价信任（绑定公钥）的第三方源指向 mock 地址。
    let source = Source::third_party(
        String::new(),
        format!("{}/plugins/v1", server.addr),
        vec![key.pk.clone()],
    );

    let tmp = tempfile::tempdir()?;
    let cache_dir = tmp.path().join("cache");
    let http = Arc::new(MockHttp {
        addr: server.addr.clone(),
    });
    let client = RegistryClient::new(http, cache_dir);
    let store = PluginStore::open(tmp.path().join("plugins"), None)?;

    // 1) 拉取签名索引。
    let fetched = client.fetch_index(&source)?;
    assert!(!fetched.from_cache);
    let version = fetch_recommend(&client, &source, "1")?;
    assert_eq!(version.version, "1.0.0");

    // 2) 断点续传下载（第一次立即取消，第二次续传完成）。
    let part = tmp.path().join("pkg.part");
    let cancelled = client.download_package(
        &source,
        "com.arke.sample",
        &version,
        &part,
        &mut |_d, _t| false,
    );
    assert!(matches!(
        cancelled,
        Err(arke_plugins::PluginError::Cancelled(_))
    ));
    let downloaded = download_verify(&client, &source, &version, &part)?;

    // 3) 权限确认（差异计算）+ 4) 安装启用。
    install_first(&store, &source, downloaded)?;

    // 5) 检测更新：更新索引为双版本，推荐 2.0.0。
    let registry_v2 = registry_json(&[&v1, &v2]);
    let registry_sig_v2 = key.sign(registry_v2.as_bytes(), "file:registry.json schema:1")?;
    let pkg_sig_v2 = key.sign(
        &v2.bytes,
        &format!("file:{} id:com.arke.sample version:2.0.0", v2.filename),
    )?;
    put_routes(
        &routes,
        "2.0.0",
        v2.bytes,
        pkg_sig_v2,
        registry_v2.into_bytes(),
        registry_sig_v2,
    );
    let fetched2 = client.fetch_index(&source)?;
    assert!(!fetched2.from_cache);
    let latest = fetch_recommend(&client, &source, "1")?;
    assert_eq!(latest.version, "2.0.0");

    // 6) 更新到 2.0.0 → 回滚 → 卸载。
    let part2 = tmp.path().join("pkg2.part");
    let downloaded2 = download_verify(&client, &source, &latest, &part2)?;
    install_version(&store, &source, downloaded2, "2.0.0")?;

    store.rollback("com.arke.sample")?;
    assert_eq!(
        store.installed("com.arke.sample")?.map(|p| p.version),
        Some("1.0.0".to_owned())
    );

    store.uninstall("com.arke.sample", false)?;
    assert!(store.installed("com.arke.sample")?.is_none());

    server.stop();
    Ok(())
}

#[test]
fn tampered_package_is_refused_without_polluting_the_store(
) -> Result<(), Box<dyn std::error::Error>> {
    let key = TestKey::new()?;
    let good = signed_package("1.0.0", build_package("1.0.0")?);
    let registry = registry_json(&[&good]);
    let registry_sig = key.sign(registry.as_bytes(), "file:registry.json schema:1")?;
    let pkg_sig = key.sign(
        &good.bytes,
        &format!("file:{} id:com.arke.sample version:1.0.0", good.filename),
    )?;

    // 篡改包体的最后一个字节（签名仍对应原包）。
    let mut tampered = good.bytes;
    let last = tampered.len() - 1;
    tampered[last] ^= 0xff;

    let routes = Arc::new(RwLock::new(HashMap::new()));
    put_routes(
        &routes,
        "1.0.0",
        tampered,
        pkg_sig,
        registry.into_bytes(),
        registry_sig,
    );
    let mut server = Server::start(Arc::clone(&routes))?;
    let source = Source::third_party(
        String::new(),
        format!("{}/plugins/v1", server.addr),
        vec![key.pk],
    );
    let tmp = tempfile::tempdir()?;
    let http = Arc::new(MockHttp {
        addr: server.addr.clone(),
    });
    let client = RegistryClient::new(http, tmp.path().join("cache"));
    let store = PluginStore::open(tmp.path().join("plugins"), None)?;

    let version = fetch_recommend(&client, &source, "1")?;
    let part = tmp.path().join("tampered.part");
    client.download_package(&source, "com.arke.sample", &version, &part, &mut |_, _| true)?;
    let data = std::fs::read(&part)?;
    let sig = client.package_signature(&source, "com.arke.sample", &version)?;
    assert!(matches!(
        client.verify_package(&source, "com.arke.sample", &version, &data, &sig),
        Err(arke_plugins::PluginError::Signature(_))
    ));
    // 未通过验签的字节不会进入 installed/，本地目录零污染。
    assert!(store.installed("com.arke.sample")?.is_none());
    assert!(store.installed_all()?.is_empty());

    server.stop();
    Ok(())
}
