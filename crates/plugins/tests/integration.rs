//! 插件运行时端到端集成测试。
//!
//! 所有 `.wasm` 组件 fixture 都在测试内通过 `wat::parse_str` 从 Component Model
//! WAT 文本生成，不依赖 `wasm32-wasip2` 交叉编译或全局工具。

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use arke_plugins::manifest::Manifest;
use arke_plugins::{
    CallRecord, FileRef, HOOK_CALL_TIMEOUT, HotWatcher, InitOutcome, LoadedPlugin,
    LocalPluginLoader, PluginEngine, PluginError, PluginResult, RuntimeConfig, ScopedCap,
};

/// 测试用运行时配置：1ms epoch 心跳、500ms 默认超时、1 页内存上限、3 次失败熔断。
const fn test_config() -> RuntimeConfig {
    RuntimeConfig {
        epoch_interval: Duration::from_millis(1),
        default_timeout: Duration::from_millis(500),
        default_memory_limit: 64 * 1024,
        high_memory_limit: 64 * 1024,
        circuit_threshold: 3,
        circuit_retry_after: Duration::from_secs(60),
    }
}

/// 构造测试引擎。
fn engine(config: &RuntimeConfig) -> PluginResult<Arc<PluginEngine>> {
    PluginEngine::new(config).map(Arc::new)
}

/// 用 WAT 文本生成真实 Component Model `.wasm` 字节。
fn parse_component(wat: &str) -> PluginResult<Vec<u8>> {
    wat::parse_str(wat).map_err(|e| PluginError::InvalidComponent(format!("WAT 解析失败：{e}")))
}

/// 生成一段合法清单 TOML。
fn manifest_toml(id: &str) -> String {
    format!(
        r#"[plugin]
id = "{id}"
name = "Sample"
version = "0.1.0"
api_version = "1"

[permissions]
storage = true
"#
    )
}

/// 由 WAT 与清单 ID 直接构造已加载插件，同时返回保活用的临时目录。
fn load_plugin(
    engine: &Arc<PluginEngine>,
    wat: &str,
    id: &str,
) -> PluginResult<(LoadedPlugin, tempfile::TempDir)> {
    let bytes = parse_component(wat)?;
    let component = engine.compile(&bytes)?;
    let manifest = Manifest::from_toml_str(&manifest_toml(id))?;
    let dir = tempfile::tempdir()?;
    let data_dir = dir.path().join("data");
    std::fs::create_dir_all(&data_dir)?;
    let wasm_path = dir.path().join("plugin.wasm");
    let plugin = LoadedPlugin::new(
        manifest,
        component,
        data_dir,
        wasm_path,
        Arc::clone(engine),
        engine.config().circuit_threshold,
        engine.config().circuit_retry_after,
    );
    Ok((plugin, dir))
}

/// 生成导出 `init` 并返回 `ok(name, version)` 的组件（无宿主导入）。
fn init_ok_wat(name: &str, version: &str) -> String {
    let name_off = 16usize;
    let version_off = name_off + name.len();
    let ret = 4096usize;
    format!(
        r#"(component
  (core module $m
    (memory (export "memory") 1)
    (data (i32.const {name_off}) "{name}")
    (data (i32.const {version_off}) "{version}")
    (func (export "init") (result i32)
      (i32.store (i32.const {ret}) (i32.const 0))
      (i32.store (i32.const {r4}) (i32.const {name_off}))
      (i32.store (i32.const {r8}) (i32.const {name_len}))
      (i32.store (i32.const {r12}) (i32.const {version_off}))
      (i32.store (i32.const {r16}) (i32.const {version_len}))
      (i32.const {ret})
    )
    (func (export "cabi_post_init") (param i32))
  )
  (core instance $i (instantiate $m))
  (alias core export $i "memory" (core memory $memory))
  (type $init-result (record (field "name" string) (field "version" string)))
  (export $init-result-ty "init-result" (type $init-result))
  (type $init-return (result $init-result-ty (error string)))
  (type $init-func (func (result $init-return)))
  (alias core export $i "init" (core func $core-init))
  (alias core export $i "cabi_post_init" (core func $post))
  (func $init (type $init-func) (canon lift (core func $core-init) (memory $memory) string-encoding=utf8 (post-return $post)))
  (export "init" (func $init))
)"#,
        name_off = name_off,
        version_off = version_off,
        name = name,
        version = version,
        ret = ret,
        r4 = ret + 4,
        r8 = ret + 8,
        r12 = ret + 12,
        r16 = ret + 16,
        name_len = name.len(),
        version_len = version.len(),
    )
}

/// 死循环组件：`init` 永不返回，用于 epoch 超时。
const fn init_loop_wat() -> &'static str {
    r#"(component
  (core module $m
    (memory (export "memory") 1)
    (func (export "init") (result i32)
      (loop $l (br $l))
      (i32.const 0)
    )
    (func (export "cabi_post_init") (param i32))
  )
  (core instance $i (instantiate $m))
  (alias core export $i "memory" (core memory $memory))
  (type $init-result (record (field "name" string) (field "version" string)))
  (export $init-result-ty "init-result" (type $init-result))
  (type $init-return (result $init-result-ty (error string)))
  (type $init-func (func (result $init-return)))
  (alias core export $i "init" (core func $core-init))
  (alias core export $i "cabi_post_init" (core func $post))
  (func $init (type $init-func) (canon lift (core func $core-init) (memory $memory) string-encoding=utf8 (post-return $post)))
  (export "init" (func $init))
)"#
}

/// 内存增长组件：`init` 持续 `memory.grow`，用于 OOM 限额。
const fn init_oom_wat() -> &'static str {
    r#"(component
  (core module $m
    (memory (export "memory") 1)
    (func (export "init") (result i32)
      (loop $l
        (drop (memory.grow (i32.const 1)))
        (br $l)
      )
      (i32.const 0)
    )
    (func (export "cabi_post_init") (param i32))
  )
  (core instance $i (instantiate $m))
  (alias core export $i "memory" (core memory $memory))
  (type $init-result (record (field "name" string) (field "version" string)))
  (export $init-result-ty "init-result" (type $init-result))
  (type $init-return (result $init-result-ty (error string)))
  (type $init-func (func (result $init-return)))
  (alias core export $i "init" (core func $core-init))
  (alias core export $i "cabi_post_init" (core func $post))
  (func $init (type $init-func) (canon lift (core func $core-init) (memory $memory) string-encoding=utf8 (post-return $post)))
  (export "init" (func $init))
)"#
}

/// 组件返回业务错误 `err("boom")`，用于熔断测试。
const fn init_guest_err_wat() -> &'static str {
    r#"(component
  (core module $m
    (memory (export "memory") 1)
    (data (i32.const 32) "boom")
    (func (export "init") (result i32)
      (i32.store (i32.const 4096) (i32.const 1))
      (i32.store (i32.const 4100) (i32.const 32))
      (i32.store (i32.const 4104) (i32.const 4))
      (i32.const 4096)
    )
    (func (export "cabi_post_init") (param i32))
  )
  (core instance $i (instantiate $m))
  (alias core export $i "memory" (core memory $memory))
  (type $init-result (record (field "name" string) (field "version" string)))
  (export $init-result-ty "init-result" (type $init-result))
  (type $init-return (result $init-result-ty (error string)))
  (type $init-func (func (result $init-return)))
  (alias core export $i "init" (core func $core-init))
  (alias core export $i "cabi_post_init" (core func $post))
  (func $init (type $init-func) (canon lift (core func $core-init) (memory $memory) string-encoding=utf8 (post-return $post)))
  (export "init" (func $init))
)"#
}

/// 组件导入 `host.notify` 并调用，验证宿主桥端到端可用。
const fn host_notify_wat() -> &'static str {
    r#"(component
  (type $host-type (instance
    (type (func (param "title" string) (param "body" string)))
    (export "notify" (func (type 0)))
  ))
  (import "arke:plugin/host@1.0.0" (instance $host (type $host-type)))
  (core module $shim (memory (export "$memory") 1))
  (core instance $shim-i (instantiate $shim))
  (alias core export $shim-i "$memory" (core memory $memory))
  (core instance $env (export "memory" (memory $memory)))
  (alias export $host "notify" (func $host-notify))
  (core func $notify-lowered (canon lower (func $host-notify) (memory $memory) string-encoding=utf8))
  (core instance $host-imports (export "notify" (func $notify-lowered)))
  (core module $m
    (type (func (param i32 i32 i32 i32)))
    (import "host" "notify" (func $notify (type 0)))
    (import "env" "memory" (memory 1))
    (data (i32.const 16) "Hi")
    (data (i32.const 32) "Body")
    (data (i32.const 48) "Sample")
    (data (i32.const 64) "0.1.0")
    (func (export "init") (result i32)
      (call $notify (i32.const 16) (i32.const 2) (i32.const 32) (i32.const 4))
      (i32.store (i32.const 4096) (i32.const 0))
      (i32.store (i32.const 4100) (i32.const 48))
      (i32.store (i32.const 4104) (i32.const 6))
      (i32.store (i32.const 4108) (i32.const 64))
      (i32.store (i32.const 4112) (i32.const 5))
      (i32.const 4096)
    )
    (func (export "cabi_post_init") (param i32))
  )
  (core instance $m-i (instantiate $m (with "env" (instance $env)) (with "host" (instance $host-imports))))
  (type $init-result (record (field "name" string) (field "version" string)))
  (export $init-result-ty "init-result" (type $init-result))
  (type $init-return (result $init-result-ty (error string)))
  (type $init-func (func (result $init-return)))
  (alias core export $m-i "init" (core func $core-init))
  (alias core export $m-i "cabi_post_init" (core func $post))
  (func $init (type $init-func) (canon lift (core func $core-init) (memory $memory) string-encoding=utf8 (post-return $post)))
  (export "init" (func $init))
)"#
}

/// 生成一个导入 `host.{import_name}`（签名 `string -> result<list<u8>, string>`）并
/// 在 `init` 内调用、把宿主返回的 `err` 原样透传为 `init` 错误的组件。
fn deny_wat(import_name: &str, arg: &str) -> String {
    let arg_len = arg.len();
    let arg = arg.replace('\\', "\\\\");
    format!(
        r#"(component
  (type $host-type (instance
    (type (list u8))
    (type (result 0 (error string)))
    (type (func (param "arg" string) (result 1)))
    (export "{import_name}" (func (type 2)))
  ))
  (import "arke:plugin/host@1.0.0" (instance $host (type $host-type)))
  (core module $shim
    (type (func (param i32 i32 i32 i32) (result i32)))
    (table 1 1 funcref)
    (memory 1)
    (export "0" (func $realloc-tramp))
    (export "$imports" (table 0))
    (export "$memory" (memory 0))
    (func $realloc-tramp (type 0) (param i32 i32 i32 i32) (result i32)
      local.get 0
      local.get 1
      local.get 2
      local.get 3
      i32.const 0
      call_indirect (type 0)
    )
  )
  (core instance $shim-i (instantiate $shim))
  (alias core export $shim-i "$memory" (core memory $memory))
  (core instance $env (export "memory" (memory $memory)))
  (alias export $host "{import_name}" (func $host-fn))
  (alias core export $shim-i "0" (core func $realloc-tramp))
  (core func $fn-lowered (canon lower (func $host-fn) (memory $memory) (realloc $realloc-tramp) string-encoding=utf8))
  (core instance $host-imports (export "{import_name}" (func $fn-lowered)))
  (core module $m
    (type (func (param i32 i32 i32)))
    (import "host" "{import_name}" (func $host-call (type 0)))
    (import "env" "memory" (memory 1))
    (export "cabi_realloc" (func $realloc))
    (export "init" (func $init))
    (export "cabi_post_init" (func $post-init))
    (data (i32.const 16) "{arg}")
    (global $heap (mut i32) (i32.const 16384))
    (func $realloc (param i32 i32 i32 i32) (result i32)
      (local $p i32)
      global.get $heap
      i32.const 7
      i32.add
      i32.const -8
      i32.and
      local.set $p
      local.get $p
      local.get 3
      i32.add
      global.set $heap
      local.get $p
    )
    (func $init (result i32)
      (call $host-call (i32.const 16) (i32.const {arg_len}) (i32.const 8192))
      (i32.store (i32.const 4096) (i32.const 1))
      (i32.store (i32.const 4100) (i32.load (i32.const 8196)))
      (i32.store (i32.const 4104) (i32.load (i32.const 8200)))
      (i32.const 4096)
    )
    (func $post-init (param i32))
  )
  (core instance $m-i (instantiate $m (with "env" (instance $env)) (with "host" (instance $host-imports))))
  (core module $fixup
    (type (func (param i32 i32 i32 i32) (result i32)))
    (import "actual" "0" (func $0 (type 0)))
    (import "shim" "$imports" (table 1 1 funcref))
    (elem (i32.const 0) func $0)
  )
  (alias core export $m-i "cabi_realloc" (core func $realloc-real))
  (core instance $actual (export "0" (func $realloc-real)))
  (core instance $fixup-i (instantiate $fixup (with "actual" (instance $actual)) (with "shim" (instance $shim-i))))
  (type $init-result (record (field "name" string) (field "version" string)))
  (export $init-result-ty "init-result" (type $init-result))
  (type $init-return (result $init-result-ty (error string)))
  (type $init-func (func (result $init-return)))
  (alias core export $m-i "init" (core func $core-init))
  (alias core export $m-i "cabi_post_init" (core func $post))
  (func $init (type $init-func) (canon lift (core func $core-init) (memory $memory) string-encoding=utf8 (post-return $post)))
  (export "init" (func $init))
)"#,
        import_name = import_name,
        arg = arg,
        arg_len = arg_len,
    )
}

/// 探测组件：调用 WASI `preopens.get-directories` 统计预打开目录数。
///
/// 返回 `init-result.name`：
/// * `"blocked"` — 目录数为 0（`storage=false`，未预打开 `/data`）；
/// * `"exposed"` — 目录数为 1（`storage=true`，已预打开 `/data`）。
const fn storage_probe_wat() -> &'static str {
    r#"(component
  (type $types-ty (instance
    (export "descriptor" (type (sub resource)))
  ))
  (import "wasi:filesystem/types@0.2.12" (instance $types (type $types-ty)))
  (alias export $types "descriptor" (type $descriptor))
  (type $descriptor-own (own $descriptor))
  (type $dir-entry (tuple $descriptor-own string))
  (type $getdir (func (result (list $dir-entry))))
  (type $preopens-ty (instance
    (export "get-directories" (func (type $getdir)))
  ))
  (import "wasi:filesystem/preopens@0.2.12" (instance $preopens (type $preopens-ty)))
  (alias export $preopens "get-directories" (func $get-directories))
  (core module $shim
    (type (func (param i32 i32 i32 i32) (result i32)))
    (table 1 1 funcref)
    (memory 1)
    (export "0" (func $realloc-tramp))
    (export "$imports" (table 0))
    (export "$memory" (memory 0))
    (func $realloc-tramp (type 0) (param i32 i32 i32 i32) (result i32)
      local.get 0
      local.get 1
      local.get 2
      local.get 3
      i32.const 0
      call_indirect (type 0)
    )
  )
  (core instance $shim-i (instantiate $shim))
  (alias core export $shim-i "$memory" (core memory $memory))
  (core instance $env (export "memory" (memory $memory)))
  (alias core export $shim-i "0" (core func $realloc-tramp))
  (core func $getdir-lowered (canon lower (func $get-directories) (memory $memory) (realloc $realloc-tramp) string-encoding=utf8))
  (core instance $preopens-imports (export "get-directories" (func $getdir-lowered)))
  (core module $m
    (type (func (param i32)))
    (import "wasi" "get-directories" (func $getdir (type 0)))
    (import "env" "memory" (memory 1))
    (export "cabi_realloc" (func $realloc))
    (export "init" (func $init))
    (export "cabi_post_init" (func $post-init))
    (data (i32.const 16) "blocked")
    (data (i32.const 32) "exposed")
    (data (i32.const 48) "0.1.0")
    (global $heap (mut i32) (i32.const 16384))
    (func $realloc (param i32 i32 i32 i32) (result i32)
      (local $p i32)
      global.get $heap
      i32.const 7
      i32.add
      i32.const -8
      i32.and
      local.set $p
      local.get $p
      local.get 3
      i32.add
      global.set $heap
      local.get $p
    )
    (func $init (result i32)
      (local $name-ptr i32)
      (call $getdir (i32.const 8192))
      (i32.load (i32.const 8196))
      (i32.eqz)
      (if (result i32)
        (then (i32.const 16))
        (else (i32.const 32))
      )
      (local.set $name-ptr)
      (i32.store (i32.const 4096) (i32.const 0))
      (i32.store (i32.const 4100) (local.get $name-ptr))
      (i32.store (i32.const 4104) (i32.const 7))
      (i32.store (i32.const 4108) (i32.const 48))
      (i32.store (i32.const 4112) (i32.const 5))
      (i32.const 4096)
    )
    (func $post-init (param i32))
  )
  (core instance $m-i (instantiate $m (with "env" (instance $env)) (with "wasi" (instance $preopens-imports))))
  (core module $fixup
    (type (func (param i32 i32 i32 i32) (result i32)))
    (import "actual" "0" (func $0 (type 0)))
    (import "shim" "$imports" (table 1 1 funcref))
    (elem (i32.const 0) func $0)
  )
  (alias core export $m-i "cabi_realloc" (core func $realloc-real))
  (core instance $actual (export "0" (func $realloc-real)))
  (core instance $fixup-i (instantiate $fixup (with "actual" (instance $actual)) (with "shim" (instance $shim-i))))
  (type $init-result (record (field "name" string) (field "version" string)))
  (export $init-result-ty "init-result" (type $init-result))
  (type $init-return (result $init-result-ty (error string)))
  (type $init-func (func (result $init-return)))
  (alias core export $m-i "init" (core func $core-init))
  (alias core export $m-i "cabi_post_init" (core func $post))
  (func $init (type $init-func) (canon lift (core func $core-init) (memory $memory) string-encoding=utf8 (post-return $post)))
  (export "init" (func $init))
)"#
}

#[test]
fn init_ok_returns_structured_result() -> PluginResult<()> {
    let engine = engine(&test_config())?;
    let (plugin, _dir) = load_plugin(&engine, &init_ok_wat("Sample", "0.1.0"), "com.arke.sample")?;
    let outcome = plugin.init(&ScopedCap::default(), Duration::from_millis(500))?;
    assert_eq!(outcome.name, "Sample");
    assert_eq!(outcome.version, "0.1.0");
    assert!(outcome.records.is_empty());
    Ok(())
}

#[test]
fn init_loop_hits_epoch_timeout() -> PluginResult<()> {
    let engine = engine(&test_config())?;
    let (plugin, _dir) = load_plugin(&engine, init_loop_wat(), "com.arke.loop")?;
    let result = plugin.init(&ScopedCap::default(), Duration::from_millis(200));
    assert!(matches!(result, Err(PluginError::Timeout(_))));
    Ok(())
}

#[test]
fn init_oom_reports_resource_limit() -> PluginResult<()> {
    let engine = engine(&test_config())?;
    let (plugin, _dir) = load_plugin(&engine, init_oom_wat(), "com.arke.oom")?;
    let result = plugin.init(&ScopedCap::default(), Duration::from_secs(2));
    assert!(matches!(result, Err(PluginError::ResourceLimit(_))));
    Ok(())
}

#[test]
fn circuit_breaker_opens_after_repeated_guest_errors() -> PluginResult<()> {
    let engine = engine(&test_config())?;
    let (plugin, _dir) = load_plugin(&engine, init_guest_err_wat(), "com.arke.breaker")?;
    for _ in 0..3 {
        assert!(matches!(
            plugin.init(&ScopedCap::default(), Duration::from_millis(500)),
            Err(PluginError::Guest(_))
        ));
    }
    assert!(matches!(
        plugin.init(&ScopedCap::default(), Duration::from_millis(500)),
        Err(PluginError::CircuitOpen(_))
    ));
    Ok(())
}

#[test]
fn host_notify_is_recorded() -> PluginResult<()> {
    let engine = engine(&test_config())?;
    let (plugin, _dir) = load_plugin(&engine, host_notify_wat(), "com.arke.notify")?;
    let cap = ScopedCap {
        notify: true,
        ..ScopedCap::default()
    };
    let outcome = plugin.init(&cap, Duration::from_millis(500))?;
    assert!(matches!(
        outcome.records.as_slice(),
        [CallRecord::Notify { title, body }] if title == "Hi" && body == "Body"
    ));
    Ok(())
}

#[test]
fn unauthorized_read_file_is_denied_end_to_end() -> PluginResult<()> {
    let secret_dir = tempfile::tempdir()?;
    let secret = secret_dir.path().join("secret.txt");
    std::fs::write(&secret, b"top-secret")?;
    let path = secret.to_string_lossy().replace('\\', "/");

    let engine = engine(&test_config())?;
    let wat = deny_wat("read-file", &path);
    let (plugin, _dir) = load_plugin(&engine, &wat, "com.arke.read")?;
    // deny-by-default：未授权任何可读路径。
    let result = plugin.init(&ScopedCap::default(), Duration::from_millis(500));
    match result {
        Err(PluginError::Guest(msg)) => assert!(msg.contains("权限拒绝"), "unexpected: {msg}"),
        other => assert!(
            matches!(other, Err(PluginError::Guest(_))),
            "expected Guest(权限拒绝), got {other:?}"
        ),
    }
    Ok(())
}

#[test]
fn unauthorized_http_fetch_is_denied_end_to_end() -> PluginResult<()> {
    let engine = engine(&test_config())?;
    let wat = deny_wat("http-fetch", "https://evil.example.com/x");
    let (plugin, _dir) = load_plugin(&engine, &wat, "com.arke.http")?;
    // deny-by-default：域名白名单为空。
    let result = plugin.init(&ScopedCap::default(), Duration::from_millis(500));
    match result {
        Err(PluginError::Guest(msg)) => assert!(msg.contains("不在白名单"), "unexpected: {msg}"),
        other => assert!(
            matches!(other, Err(PluginError::Guest(_))),
            "expected Guest(不在白名单), got {other:?}"
        ),
    }
    Ok(())
}

#[test]
fn storage_disabled_blocks_wasi_data_access() -> PluginResult<()> {
    let engine = engine(&test_config())?;
    let (plugin, _dir) = load_plugin(&engine, storage_probe_wat(), "com.arke.storage")?;

    // storage=false：不预打开 `/data`，WASI `preopens.get-directories` 应为空。
    let blocked = plugin.init(&ScopedCap::default(), Duration::from_millis(500))?;
    assert_eq!(blocked.name, "blocked");

    // storage=true：预打开 `/data`，WASI 应能看到 1 个目录。
    let cap = ScopedCap {
        storage: true,
        ..ScopedCap::default()
    };
    let exposed = plugin.init(&cap, Duration::from_millis(500))?;
    assert_eq!(exposed.name, "exposed");
    Ok(())
}

#[test]
fn external_cancel_interrupts_loop() -> PluginResult<()> {
    let engine = engine(&test_config())?;
    let (plugin, _dir) = load_plugin(&engine, init_loop_wat(), "com.arke.cancel")?;

    let cancel = Arc::new(AtomicBool::new(false));
    let cancel_handle = Arc::clone(&cancel);
    let handle = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(50));
        cancel_handle.store(true, Ordering::SeqCst);
    });

    let result = plugin.init_cancellable(&ScopedCap::default(), Duration::from_secs(30), &cancel);
    let _ = handle.join();
    assert!(matches!(result, Err(PluginError::Cancelled(_))));
    Ok(())
}

#[test]
fn load_all_isolated_skips_broken_plugins() -> PluginResult<()> {
    let engine = engine(&test_config())?;
    let root = tempfile::tempdir()?;
    let loader = LocalPluginLoader::new(
        Arc::clone(&engine),
        root.path().join("data"),
        3,
        Duration::from_secs(60),
    );

    let good = root.path().join("com.arke.good");
    std::fs::create_dir_all(&good)?;
    std::fs::write(good.join("plugin.toml"), manifest_toml("com.arke.good"))?;
    std::fs::write(
        good.join("plugin.wasm"),
        parse_component(&init_ok_wat("good", "0.1.0"))?,
    )?;

    // 损坏插件：缺少 plugin.wasm。
    let bad = root.path().join("com.arke.bad");
    std::fs::create_dir_all(&bad)?;
    std::fs::write(bad.join("plugin.toml"), manifest_toml("com.arke.bad"))?;

    let (plugins, failures) = loader.load_all_isolated(root.path());
    assert_eq!(plugins.len(), 1);
    assert_eq!(plugins[0].manifest().plugin.id, "com.arke.good");
    assert_eq!(failures.len(), 1);
    assert_eq!(failures[0].0, bad);
    assert!(matches!(failures[0].1, PluginError::InvalidComponent(_)));
    Ok(())
}

#[test]
fn local_loader_reload_reflects_changed_wasm() -> PluginResult<()> {
    let engine = engine(&test_config())?;
    let root = tempfile::tempdir()?;
    let loader = LocalPluginLoader::new(
        Arc::clone(&engine),
        root.path().join("data"),
        3,
        Duration::from_secs(60),
    );
    let plugin_dir = root.path().join("com.arke.reload");
    std::fs::create_dir_all(&plugin_dir)?;
    std::fs::write(
        plugin_dir.join("plugin.toml"),
        manifest_toml("com.arke.reload"),
    )?;
    std::fs::write(
        plugin_dir.join("plugin.wasm"),
        parse_component(&init_ok_wat("v1", "0.1.0"))?,
    )?;

    let first = loader.load_plugin_dir(&plugin_dir)?;
    let first_outcome = first.init(&ScopedCap::default(), Duration::from_millis(500))?;
    assert_eq!(first_outcome.name, "v1");

    // 热重载：替换 plugin.wasm 后重新加载。
    std::fs::write(
        plugin_dir.join("plugin.wasm"),
        parse_component(&init_ok_wat("v2", "0.2.0"))?,
    )?;
    let second = loader.load_plugin_dir(&plugin_dir)?;
    let second_outcome = second.init(&ScopedCap::default(), Duration::from_millis(500))?;
    assert_eq!(second_outcome.name, "v2");
    Ok(())
}

#[test]
fn hot_watcher_detects_file_change() -> PluginResult<()> {
    let dir = tempfile::tempdir()?;
    let watcher = HotWatcher::watch(dir.path())?;
    std::fs::write(dir.path().join("changed.txt"), b"x")?;
    assert!(watcher.wait(Duration::from_secs(10))?);
    Ok(())
}

#[test]
fn manifest_accepts_valid_and_rejects_invalid() -> PluginResult<()> {
    let valid = Manifest::from_toml_str(&manifest_toml("com.arke.ok"))?;
    assert_eq!(valid.plugin.id, "com.arke.ok");

    let invalid = manifest_toml("com.arke.ok").replace("com.arke.ok", "../evil");
    assert!(matches!(
        Manifest::from_toml_str(&invalid),
        Err(PluginError::InvalidId(_))
    ));
    Ok(())
}

#[test]
fn path_traversal_is_blocked() -> PluginResult<()> {
    let root = tempfile::tempdir()?;
    let base = root.path().join("base");
    std::fs::create_dir_all(&base)?;
    let result = arke_plugins::sandbox::resolve_within(&base, Path::new("../escape.txt"));
    assert!(matches!(result, Err(PluginError::PermissionDenied(_))));
    Ok(())
}

/// 验证 [`InitOutcome`] 对外导出且结构符合预期（防止门面遗漏）。
#[test]
fn init_outcome_type_is_exported() {
    let outcome = InitOutcome {
        name: "n".to_owned(),
        version: "v".to_owned(),
        records: Vec::new(),
    };
    assert_eq!(outcome.name, "n");
    assert_eq!(outcome.version, "v");
    assert!(outcome.records.is_empty());
}

/// 验证测试 fixture 使用的路径语义（供跨平台运行时保持一致）。
#[test]
fn temp_path_conversion_keeps_forward_slashes() -> PluginResult<()> {
    let dir = tempfile::tempdir()?;
    let path: PathBuf = dir.path().join("a.txt");
    let normalized = path.to_string_lossy().replace('\\', "/");
    assert!(!normalized.contains('\\'));
    Ok(())
}

/// 动作组件：导出 `arke:plugin/actions@1.0.0` 的 `run-action`，恒返回 ok("done")。
const fn action_ok_wat() -> &'static str {
    r#"(component
  (core module $m
    (memory (export "memory") 1)
    (data (i32.const 16) "done")
    (global $heap (mut i32) (i32.const 32768))
    (func (export "cabi_realloc") (param i32 i32 i32 i32) (result i32)
      (local $p i32)
      global.get $heap
      i32.const 7
      i32.add
      i32.const -8
      i32.and
      local.set $p
      local.get $p
      local.get 3
      i32.add
      global.set $heap
      local.get $p
    )
    (func (export "run-action") (param i32 i32 i32 i32 i32 i32) (result i32)
      (i32.store (i32.const 4096) (i32.const 0))
      (i32.store (i32.const 4100) (i32.const 16))
      (i32.store (i32.const 4104) (i32.const 4))
      (i32.const 4096)
    )
    (func (export "cabi_post_run-action") (param i32))
  )
  (core instance $i (instantiate $m))
  (alias core export $i "memory" (core memory $memory))
  (alias core export $i "cabi_realloc" (core func $realloc))
  (type $file-ref (record (field "path" string) (field "name" string) (field "size" u64) (field "mtime" u64) (field "is-dir" bool)))
  (type $pair (tuple string string))
  (type $run-return (result string (error string)))
  (type $run-func (func (param "action-id" string) (param "files" (list $file-ref)) (param "form-values" (list $pair)) (result $run-return)))
  (alias core export $i "run-action" (core func $core-run))
  (alias core export $i "cabi_post_run-action" (core func $post))
  (func $run (type $run-func) (canon lift (core func $core-run) (memory $memory) (realloc $realloc) string-encoding=utf8 (post-return $post)))
  (instance $iface
    (export "file-ref" (type $file-ref))
    (export "run-action" (func $run))
  )
  (export "arke:plugin/actions@1.0.0" (instance $iface))
)"#
}

/// 预览组件：导出 `arke:plugin/preview@1.0.0` 的 `render-preview`，返回文本预览。
const fn preview_text_wat() -> &'static str {
    r#"(component
  (core module $m
    (memory (export "memory") 1)
    (data (i32.const 16) "text")
    (data (i32.const 32) "T")
    (data (i32.const 48) "hi")
    (global $heap (mut i32) (i32.const 32768))
    (func (export "cabi_realloc") (param i32 i32 i32 i32) (result i32)
      (local $p i32)
      global.get $heap
      i32.const 7
      i32.add
      i32.const -8
      i32.and
      local.set $p
      local.get $p
      local.get 3
      i32.add
      global.set $heap
      local.get $p
    )
    (func (export "render-preview") (param i32 i32 i32 i32 i64 i64 i32 i32 i32) (result i32)
      ;; 外层 result 判别位：0 = ok；payload（preview-output）从偏移 4 开始
      (i32.store (i32.const 4096) (i32.const 0))
      ;; kind = "text"
      (i32.store (i32.const 4100) (i32.const 16))
      (i32.store (i32.const 4104) (i32.const 4))
      ;; title = "T"
      (i32.store (i32.const 4108) (i32.const 32))
      (i32.store (i32.const 4112) (i32.const 1))
      ;; text = Some("hi")
      (i32.store8 (i32.const 4116) (i32.const 1))
      (i32.store (i32.const 4120) (i32.const 48))
      (i32.store (i32.const 4124) (i32.const 2))
      ;; svg = None
      (i32.store8 (i32.const 4128) (i32.const 0))
      ;; png = None
      (i32.store8 (i32.const 4140) (i32.const 0))
      (i32.const 4096)
    )
    (func (export "cabi_post_render-preview") (param i32))
  )
  (core instance $i (instantiate $m))
  (alias core export $i "memory" (core memory $memory))
  (alias core export $i "cabi_realloc" (core func $realloc))
  (type $file-ref (record (field "path" string) (field "name" string) (field "size" u64) (field "mtime" u64) (field "is-dir" bool)))
  (type $preview-output (record (field "kind" string) (field "title" string) (field "text" (option string)) (field "svg" (option string)) (field "png" (option (list u8)))))
  (type $preview-return (result $preview-output (error string)))
  (type $preview-func (func (param "file" $file-ref) (param "width" u32) (param "height" u32) (result $preview-return)))
  (alias core export $i "render-preview" (core func $core-preview))
  (alias core export $i "cabi_post_render-preview" (core func $post))
  (func $preview (type $preview-func) (canon lift (core func $core-preview) (memory $memory) (realloc $realloc) string-encoding=utf8 (post-return $post)))
  (instance $iface
    (export "file-ref" (type $file-ref))
    (export "preview-output" (type $preview-output))
    (export "render-preview" (func $preview))
  )
  (export "arke:plugin/preview@1.0.0" (instance $iface))
)"#
}

/// 列组件：导出 `arke:plugin/columns@1.0.0` 的 `evaluate-cells` 与 `get-properties`。
///
/// `evaluate-cells` 恒返回单个文件的单行：display="12 KB"、sort="12"、
/// badge=Some("OK", "success", "checked")；`get-properties` 返回两项键值对。
const fn columns_wat() -> &'static str {
    r#"(component
  (core module $m
    (memory (export "memory") 1)
    (data (i32.const 16) "12 KB")
    (data (i32.const 32) "12")
    (data (i32.const 48) "OK")
    (data (i32.const 64) "success")
    (data (i32.const 80) "checked")
    (data (i32.const 96) "Layer")
    (data (i32.const 112) "TOP")
    (data (i32.const 128) "Checked")
    (data (i32.const 144) "Yes")
    (global $heap (mut i32) (i32.const 32768))
    (func (export "cabi_realloc") (param i32 i32 i32 i32) (result i32)
      (local $p i32)
      global.get $heap
      i32.const 7
      i32.add
      i32.const -8
      i32.and
      local.set $p
      local.get $p
      local.get 3
      i32.add
      global.set $heap
      local.get $p
    )
    (func (export "evaluate-cells") (param i32 i32 i32 i32) (result i32)
      ;; result 判别位 0 = ok，payload 从 4100 开始
      (i32.store (i32.const 4096) (i32.const 0))
      ;; 外层 list<list<cell-value>>：ptr=4200, len=1
      (i32.store (i32.const 4100) (i32.const 4200))
      (i32.store (i32.const 4104) (i32.const 1))
      ;; 行 0：list<cell-value> ptr=4212（4 字节对齐）, len=1
      (i32.store (i32.const 4200) (i32.const 4212))
      (i32.store (i32.const 4204) (i32.const 1))
      ;; cell-value: display
      (i32.store (i32.const 4212) (i32.const 16))
      (i32.store (i32.const 4216) (i32.const 5))
      ;; cell-value: sort
      (i32.store (i32.const 4220) (i32.const 32))
      (i32.store (i32.const 4224) (i32.const 2))
      ;; badge: option 判别位 1（Some），payload 对齐到 4232
      (i32.store8 (i32.const 4228) (i32.const 1))
      ;; badge.text = "OK"
      (i32.store (i32.const 4232) (i32.const 48))
      (i32.store (i32.const 4236) (i32.const 2))
      ;; badge.tone = "success"
      (i32.store (i32.const 4240) (i32.const 64))
      (i32.store (i32.const 4244) (i32.const 7))
      ;; badge.tooltip = "checked"
      (i32.store (i32.const 4248) (i32.const 80))
      (i32.store (i32.const 4252) (i32.const 7))
      (i32.const 4096)
    )
    (func (export "cabi_post_evaluate-cells") (param i32))
    (func (export "get-properties") (param i32 i32 i32 i32 i64 i64 i32) (result i32)
      (i32.store (i32.const 4096) (i32.const 0))
      ;; list<tuple<string,string>>：ptr=4300, len=2
      (i32.store (i32.const 4100) (i32.const 4300))
      (i32.store (i32.const 4104) (i32.const 2))
      ;; ("Layer", "TOP")
      (i32.store (i32.const 4300) (i32.const 96))
      (i32.store (i32.const 4304) (i32.const 5))
      (i32.store (i32.const 4308) (i32.const 112))
      (i32.store (i32.const 4312) (i32.const 3))
      ;; ("Checked", "Yes")
      (i32.store (i32.const 4316) (i32.const 128))
      (i32.store (i32.const 4320) (i32.const 7))
      (i32.store (i32.const 4324) (i32.const 144))
      (i32.store (i32.const 4328) (i32.const 3))
      (i32.const 4096)
    )
    (func (export "cabi_post_get-properties") (param i32))
  )
  (core instance $i (instantiate $m))
  (alias core export $i "memory" (core memory $memory))
  (alias core export $i "cabi_realloc" (core func $realloc))
  (type $file-ref (record (field "path" string) (field "name" string) (field "size" u64) (field "mtime" u64) (field "is-dir" bool)))
  (type $badge (record (field "text" string) (field "tone" string) (field "tooltip" string)))
  (type $cell-value (record (field "display" string) (field "sort" string) (field "badge" (option $badge))))
  (type $cells-return (result (list (list $cell-value)) (error string)))
  (type $cells-func (func (param "files" (list $file-ref)) (param "col-ids" (list string)) (result $cells-return)))
  (type $props-return (result (list (tuple string string)) (error string)))
  (type $props-func (func (param "file" $file-ref) (result $props-return)))
  (alias core export $i "evaluate-cells" (core func $core-cells))
  (alias core export $i "cabi_post_evaluate-cells" (core func $post-cells))
  (func $cells (type $cells-func) (canon lift (core func $core-cells) (memory $memory) (realloc $realloc) string-encoding=utf8 (post-return $post-cells)))
  (alias core export $i "get-properties" (core func $core-props))
  (alias core export $i "cabi_post_get-properties" (core func $post-props))
  (func $props (type $props-func) (canon lift (core func $core-props) (memory $memory) (realloc $realloc) string-encoding=utf8 (post-return $post-props)))
  (instance $iface
    (export "file-ref" (type $file-ref))
    (export "badge" (type $badge))
    (export "cell-value" (type $cell-value))
    (export "evaluate-cells" (func $cells))
    (export "get-properties" (func $props))
  )
  (export "arke:plugin/columns@1.0.0" (instance $iface))
)"#
}

fn sample_file() -> FileRef {
    FileRef {
        path: "C:/docs/a.xlsx".to_owned(),
        name: "a.xlsx".to_owned(),
        size: 3,
        mtime: 1,
        is_dir: false,
    }
}

#[test]
fn run_action_returns_guest_result() -> PluginResult<()> {
    let engine = engine(&test_config())?;
    let (plugin, _dir) = load_plugin(&engine, action_ok_wat(), "com.arke.act")?;
    let cap = ScopedCap {
        fs_create_sibling: true,
        ..ScopedCap::default()
    };
    let files = vec![sample_file()];
    let form = vec![("level".to_owned(), "max".to_owned())];
    let out = plugin.run_action(
        "optimize",
        &files,
        &form,
        &cap,
        Duration::from_millis(500),
        None,
    )?;
    assert_eq!(out, "done");
    Ok(())
}

#[test]
fn run_action_missing_export_is_reported() -> PluginResult<()> {
    let engine = engine(&test_config())?;
    let (plugin, _dir) = load_plugin(&engine, &init_ok_wat("Plain", "0.1.0"), "com.arke.noact")?;
    let result = plugin.run_action(
        "x",
        &[sample_file()],
        &[],
        &ScopedCap::default(),
        Duration::from_millis(500),
        None,
    );
    assert!(matches!(result, Err(PluginError::MissingExport(_))));
    Ok(())
}

#[test]
fn render_preview_decodes_text_output() -> PluginResult<()> {
    let engine = engine(&test_config())?;
    let (plugin, _dir) = load_plugin(&engine, preview_text_wat(), "com.arke.preview")?;
    let output = plugin.render_preview(
        &sample_file(),
        320,
        200,
        &ScopedCap::default(),
        Duration::from_millis(500),
        None,
    )?;
    assert_eq!(output.kind, "text");
    assert_eq!(output.title, "T");
    assert_eq!(output.text.as_deref(), Some("hi"));
    assert_eq!(output.svg, None);
    assert_eq!(output.png, None);
    Ok(())
}

#[test]
fn render_preview_missing_export_is_reported() -> PluginResult<()> {
    let engine = engine(&test_config())?;
    let (plugin, _dir) = load_plugin(&engine, &init_ok_wat("Plain", "0.1.0"), "com.arke.noprev")?;
    let result = plugin.render_preview(
        &sample_file(),
        10,
        10,
        &ScopedCap::default(),
        Duration::from_millis(500),
        None,
    );
    assert!(matches!(result, Err(PluginError::MissingExport(_))));
    Ok(())
}

#[test]
fn evaluate_cells_returns_display_sort_and_badge() -> PluginResult<()> {
    let engine = engine(&test_config())?;
    let (plugin, _dir) = load_plugin(&engine, columns_wat(), "com.arke.cols")?;
    let rows = plugin.evaluate_cells(
        &[sample_file()],
        &["size_kb".to_owned()],
        &ScopedCap::default(),
        Duration::from_millis(500),
        None,
    )?;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].len(), 1);
    let cell = &rows[0][0];
    assert_eq!(cell.display, "12 KB");
    assert_eq!(cell.sort, "12");
    let badge = cell.badge.as_ref();
    assert!(badge.is_some_and(|b| b.text == "OK" && b.tone == "success" && b.tooltip == "checked"));
    Ok(())
}

#[test]
fn get_properties_returns_key_value_pairs() -> PluginResult<()> {
    let engine = engine(&test_config())?;
    let (plugin, _dir) = load_plugin(&engine, columns_wat(), "com.arke.props")?;
    let props = plugin.get_properties(
        &sample_file(),
        &ScopedCap::default(),
        Duration::from_millis(500),
        None,
    )?;
    assert_eq!(
        props,
        vec![
            ("Layer".to_owned(), "TOP".to_owned()),
            ("Checked".to_owned(), "Yes".to_owned()),
        ]
    );
    Ok(())
}

#[test]
fn columns_missing_export_is_reported() -> PluginResult<()> {
    let engine = engine(&test_config())?;
    let (plugin, _dir) = load_plugin(&engine, &init_ok_wat("Plain", "0.1.0"), "com.arke.nocols")?;
    let cells = plugin.evaluate_cells(
        &[sample_file()],
        &["col".to_owned()],
        &ScopedCap::default(),
        Duration::from_millis(500),
        None,
    );
    assert!(matches!(cells, Err(PluginError::MissingExport(_))));
    let props = plugin.get_properties(
        &sample_file(),
        &ScopedCap::default(),
        Duration::from_millis(500),
        None,
    );
    assert!(matches!(props, Err(PluginError::MissingExport(_))));
    Ok(())
}

/// 搜索组件：导出 `arke:plugin/search@1.0.0` 的 `query-hits`、`run-command`、
/// `run-command-context`、`match-filter` 与 `extract-text`。
#[allow(
    clippy::too_many_lines,
    reason = "完整 WAT 组件夹具需在一处展示内存与导出实现"
)]
const fn search_wat() -> &'static str {
    r#"(component
  (core module $m
    (memory (export "memory") 1)
    (data (i32.const 16) "Hit")
    (data (i32.const 32) "sub")
    (data (i32.const 48) "star")
    (data (i32.const 64) "action")
    (data (i32.const 80) "demo-cmd")
    (data (i32.const 96) "p")
    (data (i32.const 112) "ran")
    (data (i32.const 128) "MAGIC_TOKEN")
    (global $heap (mut i32) (i32.const 32768))
    (func (export "cabi_realloc") (param i32 i32 i32 i32) (result i32)
      (local $p i32)
      global.get $heap
      i32.const 7
      i32.add
      i32.const -8
      i32.and
      local.set $p
      local.get $p
      local.get 3
      i32.add
      global.set $heap
      local.get $p
    )
    (func (export "query-hits") (param i32 i32 i32 i32 i32) (result i32)
      ;; result 判别位 0 = ok，payload list 从 4100 开始
      (i32.store (i32.const 4096) (i32.const 0))
      (i32.store (i32.const 4100) (i32.const 4200))
      (i32.store (i32.const 4104) (i32.const 1))
      ;; search-hit 0（每条 68 字节）
      (i32.store (i32.const 4200) (i32.const 16))
      (i32.store (i32.const 4204) (i32.const 3))
      (i32.store (i32.const 4208) (i32.const 32))
      (i32.store (i32.const 4212) (i32.const 3))
      (i32.store (i32.const 4216) (i32.const 48))
      (i32.store (i32.const 4220) (i32.const 4))
      (i32.store (i32.const 4224) (i32.const 64))
      (i32.store (i32.const 4228) (i32.const 6))
      ;; path = None
      (i32.store8 (i32.const 4232) (i32.const 0))
      ;; action-id = Some("demo-cmd")
      (i32.store8 (i32.const 4244) (i32.const 1))
      (i32.store (i32.const 4248) (i32.const 80))
      (i32.store (i32.const 4252) (i32.const 8))
      ;; payload = Some("p")
      (i32.store8 (i32.const 4256) (i32.const 1))
      (i32.store (i32.const 4260) (i32.const 96))
      (i32.store (i32.const 4264) (i32.const 1))
      (i32.const 4096)
    )
    (func (export "cabi_post_query-hits") (param i32))
    (func (export "run-command") (param i32 i32) (result i32)
      (i32.store (i32.const 4096) (i32.const 0))
      (i32.const 4096)
    )
    (func (export "cabi_post_run-command") (param i32))
    (func (export "run-command-context") (param i32 i32 i32 i32 i32 i32 i32 i32) (result i32)
      (i32.store (i32.const 4096) (i32.const 0))
      (i32.store (i32.const 4100) (i32.const 112))
      (i32.store (i32.const 4104) (i32.const 3))
      (i32.const 4096)
    )
    (func (export "cabi_post_run-command-context") (param i32))
    (func (export "match-filter") (param i32 i32 i32 i32 i64 i64 i32) (result i32)
      (i64.gt_u (local.get 4) (i64.const 15))
    )
    (func (export "extract-text") (param i32 i32 i32 i32 i64 i64 i32) (result i32)
      (i32.store (i32.const 4096) (i32.const 0))
      (i32.store (i32.const 4100) (i32.const 128))
      (i32.store (i32.const 4104) (i32.const 11))
      (i32.const 4096)
    )
    (func (export "cabi_post_extract-text") (param i32))
  )
  (core instance $i (instantiate $m))
  (alias core export $i "memory" (core memory $memory))
  (alias core export $i "cabi_realloc" (core func $realloc))
  (type $file-ref (record (field "path" string) (field "name" string) (field "size" u64) (field "mtime" u64) (field "is-dir" bool)))
  (type $search-hit (record (field "title" string) (field "subtitle" string) (field "icon" string) (field "kind" string) (field "path" (option string)) (field "action-id" (option string)) (field "payload" (option string))))
  (type $hits-return (result (list $search-hit) (error string)))
  (type $hits-func (func (param "text" string) (param "scope" (option string)) (result $hits-return)))
  (type $cmd-return (result (error string)))
  (type $cmd-func (func (param "cmd-id" string) (result $cmd-return)))
  (type $ctx-return (result string (error string)))
  (type $ctx-func (func (param "cmd-id" string) (param "dir" string) (param "selected" (list string)) (param "surface" string) (result $ctx-return)))
  (type $filter-func (func (param "file" $file-ref) (result bool)))
  (type $extract-func (func (param "file" $file-ref) (result $ctx-return)))
  (alias core export $i "query-hits" (core func $core-hits))
  (alias core export $i "cabi_post_query-hits" (core func $post-hits))
  (func $hits (type $hits-func) (canon lift (core func $core-hits) (memory $memory) (realloc $realloc) string-encoding=utf8 (post-return $post-hits)))
  (alias core export $i "run-command" (core func $core-cmd))
  (alias core export $i "cabi_post_run-command" (core func $post-cmd))
  (func $cmd (type $cmd-func) (canon lift (core func $core-cmd) (memory $memory) (realloc $realloc) string-encoding=utf8 (post-return $post-cmd)))
  (alias core export $i "run-command-context" (core func $core-ctx))
  (alias core export $i "cabi_post_run-command-context" (core func $post-ctx))
  (func $ctx (type $ctx-func) (canon lift (core func $core-ctx) (memory $memory) (realloc $realloc) string-encoding=utf8 (post-return $post-ctx)))
  (alias core export $i "match-filter" (core func $core-filter))
  (func $filter (type $filter-func) (canon lift (core func $core-filter) (memory $memory) (realloc $realloc) string-encoding=utf8))
  (alias core export $i "extract-text" (core func $core-extract))
  (alias core export $i "cabi_post_extract-text" (core func $post-extract))
  (func $extract (type $extract-func) (canon lift (core func $core-extract) (memory $memory) (realloc $realloc) string-encoding=utf8 (post-return $post-extract)))
  (instance $iface
    (export "file-ref" (type $file-ref))
    (export "search-hit" (type $search-hit))
    (export "query-hits" (func $hits))
    (export "run-command" (func $cmd))
    (export "run-command-context" (func $ctx))
    (export "match-filter" (func $filter))
    (export "extract-text" (func $extract))
  )
  (export "arke:plugin/search@1.0.0" (instance $iface))
)"#
}

#[test]
fn search_interface_roundtrips_dynamic_vals() -> PluginResult<()> {
    let engine = engine(&test_config())?;
    let (plugin, _dir) = load_plugin(&engine, search_wat(), "com.arke.search")?;
    let cap = ScopedCap::default();

    // query-hits：结构化命中项解码。
    let hits = plugin.query_hits(
        "hi",
        Some("demo"),
        &cap,
        Duration::from_millis(500),
        None,
    )?;
    assert_eq!(hits.len(), 1);
    let hit = &hits[0];
    assert_eq!(hit.title, "Hit");
    assert_eq!(hit.subtitle, "sub");
    assert_eq!(hit.icon, "star");
    assert_eq!(hit.kind, "action");
    assert_eq!(hit.path, None);
    assert_eq!(hit.action_id.as_deref(), Some("demo-cmd"));
    assert_eq!(hit.payload.as_deref(), Some("p"));

    // run-command / run-command-context。
    plugin.run_command("demo-cmd", &cap, Duration::from_millis(500), None)?;
    let out = plugin.run_command_context(
        "demo-cmd",
        "C:/dir",
        &["C:/dir/a.txt".to_owned()],
        "search",
        &cap,
        Duration::from_millis(500),
        None,
    )?;
    assert_eq!(out, "ran");

    // match-filter：size 大于 15 命中，按批量化调用。
    let small = FileRef {
        size: 3,
        ..sample_file()
    };
    let big = FileRef {
        size: 42,
        ..sample_file()
    };
    let flags = plugin.match_filter_batch(
        &[small, big.clone()],
        &cap,
        Duration::from_millis(500),
        None,
    )?;
    assert_eq!(flags, vec![false, true]);

    // extract-text：返回文本并受输出上限检查。
    let text = plugin.extract_text(&big, &cap, Duration::from_millis(500), None)?;
    assert_eq!(text, "MAGIC_TOKEN");
    Ok(())
}

#[test]
fn search_missing_export_is_reported() -> PluginResult<()> {
    let engine = engine(&test_config())?;
    let (plugin, _dir) = load_plugin(&engine, &init_ok_wat("Plain", "0.1.0"), "com.arke.nosearch")?;
    let result = plugin.query_hits(
        "hi",
        None,
        &ScopedCap::default(),
        Duration::from_millis(500),
        None,
    );
    assert!(matches!(result, Err(PluginError::MissingExport(_))));
    Ok(())
}

/// 死循环动作组件：`run-action` 永不返回，用于取消/超时中断测试。
const fn action_loop_wat() -> &'static str {
    r#"(component
  (core module $m
    (memory (export "memory") 1)
    (global $heap (mut i32) (i32.const 32768))
    (func (export "cabi_realloc") (param i32 i32 i32 i32) (result i32)
      (local $p i32)
      global.get $heap
      i32.const 7
      i32.add
      i32.const -8
      i32.and
      local.set $p
      local.get $p
      local.get 3
      i32.add
      global.set $heap
      local.get $p
    )
    (func (export "run-action") (param i32 i32 i32 i32 i32 i32) (result i32)
      (loop $l (br $l))
      (i32.const 0)
    )
    (func (export "cabi_post_run-action") (param i32))
  )
  (core instance $i (instantiate $m))
  (alias core export $i "memory" (core memory $memory))
  (alias core export $i "cabi_realloc" (core func $realloc))
  (type $file-ref (record (field "path" string) (field "name" string) (field "size" u64) (field "mtime" u64) (field "is-dir" bool)))
  (type $pair (tuple string string))
  (type $run-return (result string (error string)))
  (type $run-func (func (param "action-id" string) (param "files" (list $file-ref)) (param "form-values" (list $pair)) (result $run-return)))
  (alias core export $i "run-action" (core func $core-run))
  (alias core export $i "cabi_post_run-action" (core func $post))
  (func $run (type $run-func) (canon lift (core func $core-run) (memory $memory) (realloc $realloc) string-encoding=utf8 (post-return $post)))
  (instance $iface
    (export "file-ref" (type $file-ref))
    (export "run-action" (func $run))
  )
  (export "arke:plugin/actions@1.0.0" (instance $iface))
)"#
}

#[test]
fn pre_cancelled_action_reports_cancelled_not_invalid_component() -> PluginResult<()> {
    // epoch 心跳可能在实例化/入口处就命中已置位的取消令牌：必须返回 Cancelled，而非 InvalidComponent。
    let engine = engine(&test_config())?;
    let (plugin, _dir) = load_plugin(&engine, action_loop_wat(), "com.arke.precancel")?;
    let cancel = Arc::new(AtomicBool::new(true));
    let result = plugin.run_action(
        "optimize",
        &[sample_file()],
        &[],
        &ScopedCap::default(),
        Duration::from_secs(5),
        Some(&cancel),
    );
    assert!(matches!(result, Err(PluginError::Cancelled(_))));
    Ok(())
}

#[test]
fn pre_cancelled_init_reports_cancelled_not_invalid_component() -> PluginResult<()> {
    let engine = engine(&test_config())?;
    let (plugin, _dir) = load_plugin(&engine, init_loop_wat(), "com.arke.precancelinit")?;
    let cancel = Arc::new(AtomicBool::new(true));
    let result = plugin.init_cancellable(&ScopedCap::default(), Duration::from_secs(5), &cancel);
    assert!(matches!(result, Err(PluginError::Cancelled(_))));
    Ok(())
}

/// 生成导出 `arke:plugin/ui@1.0.0` 的 WAT 组件：`render-panel` 返回固定 UI 树，
/// `handle-event` 返回更新后的树与宿主意图（`notify` + `copy_text`）。
fn ui_wat() -> String {
    let render_json = r#"{"version":1,"roots":[0],"nodes":[{"type":"column","children":[1,2],"gap":"sm"},{"type":"text","text":"hello ui"},{"type":"button","id":"refresh","label":"Refresh"}]}"#;
    let event_json = r#"{"tree":{"version":1,"roots":[0],"nodes":[{"type":"text","text":"clicked"}]},"intents":[{"type":"notify","message":"done"},{"type":"copy_text","text":"copied"}]}"#;
    let render_data = render_json.replace('"', "\\\"");
    let event_data = event_json.replace('"', "\\\"");
    format!(
        r#"(component
  (core module $m
    (memory (export "memory") 1)
    (data (i32.const 16) "{render_data}")
    (data (i32.const 2048) "{event_data}")
    (func (export "cabi_realloc") (param i32 i32 i32 i32) (result i32)
      (i32.const 8192)
    )
    (func (export "render-panel") (param i32 i32 i32 i32) (result i32)
      (i32.store (i32.const 4096) (i32.const 0))
      (i32.store (i32.const 4100) (i32.const 16))
      (i32.store (i32.const 4104) (i32.const {render_len}))
      (i32.const 4096)
    )
    (func (export "cabi_post_render-panel") (param i32))
    (func (export "handle-event") (param i32 i32 i32 i32) (result i32)
      (i32.store (i32.const 4096) (i32.const 0))
      (i32.store (i32.const 4100) (i32.const 2048))
      (i32.store (i32.const 4104) (i32.const {event_len}))
      (i32.const 4096)
    )
    (func (export "cabi_post_handle-event") (param i32))
  )
  (core instance $i (instantiate $m))
  (alias core export $i "memory" (core memory $memory))
  (alias core export $i "cabi_realloc" (core func $realloc))
  (type $ui-return (result string (error string)))
  (type $ui-func (func (param "panel-id" string) (param "ctx" string) (result $ui-return)))
  (alias core export $i "render-panel" (core func $core-render))
  (alias core export $i "cabi_post_render-panel" (core func $post-render))
  (func $render (type $ui-func) (canon lift (core func $core-render) (memory $memory) (realloc $realloc) string-encoding=utf8 (post-return $post-render)))
  (alias core export $i "handle-event" (core func $core-event))
  (alias core export $i "cabi_post_handle-event" (core func $post-event))
  (func $event (type $ui-func) (canon lift (core func $core-event) (memory $memory) (realloc $realloc) string-encoding=utf8 (post-return $post-event)))
  (instance $iface
    (export "render-panel" (func $render))
    (export "handle-event" (func $event))
  )
  (export "arke:plugin/ui@1.0.0" (instance $iface))
)"#,
        render_len = render_json.len(),
        event_len = event_json.len(),
    )
}

/// 返回非法 UI 树的组件（未知组件）。
fn ui_bad_wat() -> String {
    let bad = r#"{"version":1,"roots":[0],"nodes":[{"type":"webview"}]}"#;
    let bad_data = bad.replace('"', "\\\"");
    format!(
        r#"(component
  (core module $m
    (memory (export "memory") 1)
    (data (i32.const 16) "{bad_data}")
    (func (export "cabi_realloc") (param i32 i32 i32 i32) (result i32)
      (i32.const 8192)
    )
    (func (export "render-panel") (param i32 i32 i32 i32) (result i32)
      (i32.store (i32.const 4096) (i32.const 0))
      (i32.store (i32.const 4100) (i32.const 16))
      (i32.store (i32.const 4104) (i32.const {len}))
      (i32.const 4096)
    )
    (func (export "cabi_post_render-panel") (param i32))
    (func (export "handle-event") (param i32 i32 i32 i32) (result i32)
      (i32.store (i32.const 4096) (i32.const 0))
      (i32.store (i32.const 4100) (i32.const 16))
      (i32.store (i32.const 4104) (i32.const {len}))
      (i32.const 4096)
    )
    (func (export "cabi_post_handle-event") (param i32))
  )
  (core instance $i (instantiate $m))
  (alias core export $i "memory" (core memory $memory))
  (alias core export $i "cabi_realloc" (core func $realloc))
  (type $ui-return (result string (error string)))
  (type $ui-func (func (param "panel-id" string) (param "ctx" string) (result $ui-return)))
  (alias core export $i "render-panel" (core func $core-render))
  (alias core export $i "cabi_post_render-panel" (core func $post-render))
  (func $render (type $ui-func) (canon lift (core func $core-render) (memory $memory) (realloc $realloc) string-encoding=utf8 (post-return $post-render)))
  (alias core export $i "handle-event" (core func $core-event))
  (alias core export $i "cabi_post_handle-event" (core func $post-event))
  (func $event (type $ui-func) (canon lift (core func $core-event) (memory $memory) (realloc $realloc) string-encoding=utf8 (post-return $post-event)))
  (instance $iface
    (export "render-panel" (func $render))
    (export "handle-event" (func $event))
  )
  (export "arke:plugin/ui@1.0.0" (instance $iface))
)"#,
        len = bad.len(),
    )
}

#[test]
fn ui_panel_round_trip_and_validation() -> PluginResult<()> {
    use arke_plugins::ui::{UiEvent, UiEventKind, UiIntent};
    let engine = engine(&test_config())?;
    let (plugin, _dir) = load_plugin(&engine, &ui_wat(), "com.arke.ui")?;

    let rendered = plugin.render_panel(
        "panel",
        r#"{"dir":"C:\\start","dark":false}"#,
        &ScopedCap::default(),
        Duration::from_secs(2),
        None,
    )?;
    let tree = rendered
        .tree
        .ok_or_else(|| PluginError::Guest("render-panel 未返回 UI 树".into()))?;
    assert_eq!(tree.nodes.len(), 3);

    let event = UiEvent::new("refresh", UiEventKind::Click, "");
    let handled = plugin.handle_event(
        "panel",
        &event.to_json()?,
        &ScopedCap::default(),
        Duration::from_secs(2),
        None,
    )?;
    let tree = handled
        .tree
        .ok_or_else(|| PluginError::Guest("handle-event 未返回 UI 树".into()))?;
    assert_eq!(tree.nodes.len(), 1);
    assert_eq!(handled.intents.len(), 2);
    assert!(matches!(&handled.intents[0], UiIntent::Notify { message } if message == "done"));
    assert!(matches!(&handled.intents[1], UiIntent::CopyText { text } if text == "copied"));

    // 非法 UI 树在运行时边界被拒绝。
    let (bad, _bad_dir) = load_plugin(&engine, &ui_bad_wat(), "com.arke.uibad")?;
    let result = bad.render_panel(
        "panel",
        "{}",
        &ScopedCap::default(),
        Duration::from_secs(2),
        None,
    );
    assert!(matches!(result, Err(PluginError::Guest(_))));
    Ok(())
}

#[test]
fn manifest_ui_contribution_validation_and_legacy_compat() -> PluginResult<()> {
    let base = manifest_toml("com.arke.ui");
    // 旧清单没有 ui 贡献：照常解析。
    assert!(Manifest::from_toml_str(&base)?.contributions.ui.is_empty());

    let good = format!(
        r#"{base}
[[contributions.ui]]
id = "board"
title = "Board"
icon = "list"
dock = "left"
order = -2

[[contributions.ui]]
id = "chat"
title = "Chat"
icon = "<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 16 16\"><path d=\"M1 1h14\"/></svg>"
"#
    );
    let manifest = Manifest::from_toml_str(&good)?;
    assert_eq!(manifest.contributions.ui.len(), 2);
    assert_eq!(manifest.contributions.ui[0].icon.as_deref(), Some("list"));
    assert_eq!(manifest.contributions.ui[0].dock, arke_plugins::ui::Dock::Left);
    assert_eq!(manifest.contributions.ui[0].order, -2);
    assert_eq!(
        manifest.contributions.ui[1].dock,
        arke_plugins::ui::Dock::Right
    );
    assert!(
        manifest.contributions.ui[1]
            .icon
            .as_deref()
            .is_some_and(|icon| arke_plugins::ui::sanitize_icon(icon).is_some())
    );

    // 不安全图标 / 重复 id / 空标题均被拒绝。
    for (icon, expected) in [
        ("<svg xmlns=\"http://www.w3.org/2000/svg\"><script>alert(1)</script></svg>", "icon"),
        ("<svg><path d=\"M0 0\" onclick=\"x\"/></svg>", "icon"),
        ("unknown-icon", "icon"),
    ] {
        let bad = format!("{base}\n[[contributions.ui]]\nid = \"p\"\ntitle = \"P\"\nicon = \"{}\"\n", icon.replace('"', "\\\""));
        assert!(Manifest::from_toml_str(&bad).is_err(), "应拒绝 {expected}: {icon}");
    }
    let dup = format!("{base}\n[[contributions.ui]]\nid = \"p\"\ntitle = \"P\"\n[[contributions.ui]]\nid = \"p\"\ntitle = \"Q\"\n");
    assert!(Manifest::from_toml_str(&dup).is_err());
    let empty = format!("{base}\n[[contributions.ui]]\nid = \"p\"\ntitle = \"  \"\n");
    assert!(Manifest::from_toml_str(&empty).is_err());
    let huge_icon = format!("<svg xmlns=\"http://www.w3.org/2000/svg\"><path d=\"{}\"/></svg>", "M0 0 ".repeat(4000));
    let huge = format!("{base}\n[[contributions.ui]]\nid = \"p\"\ntitle = \"P\"\nicon = \"{}\"\n", huge_icon);
    assert!(Manifest::from_toml_str(&huge).is_err());
    Ok(())
}

/// 导出 `hooks` 接口的最小组件：`on-event` 接收事件串后立即返回。
const fn hooks_ok_wat() -> &'static str {
    r#"(component
  (core module $m
    (memory (export "memory") 1)
    (func (export "cabi_realloc") (param i32 i32 i32 i32) (result i32)
      (i32.const 16)
    )
    (func (export "on-event") (param i32 i32))
  )
  (core instance $i (instantiate $m))
  (alias core export $i "memory" (core memory $memory))
  (alias core export $i "cabi_realloc" (core func $realloc))
  (type $event-func (func (param "event" string)))
  (alias core export $i "on-event" (core func $core-event))
  (func $event (type $event-func) (canon lift (core func $core-event) (memory $memory) (realloc $realloc) string-encoding=utf8))
  (instance $iface
    (export "on-event" (func $event))
  )
  (export "arke:plugin/hooks@1.0.0" (instance $iface))
)"#
}

/// 死循环钩子组件：`on-event` 永不返回，用于超时与熔断测试。
const fn hooks_loop_wat() -> &'static str {
    r#"(component
  (core module $m
    (memory (export "memory") 1)
    (func (export "cabi_realloc") (param i32 i32 i32 i32) (result i32)
      (i32.const 16)
    )
    (func (export "on-event") (param i32 i32)
      (loop $l (br $l))
    )
  )
  (core instance $i (instantiate $m))
  (alias core export $i "memory" (core memory $memory))
  (alias core export $i "cabi_realloc" (core func $realloc))
  (type $event-func (func (param "event" string)))
  (alias core export $i "on-event" (core func $core-event))
  (func $event (type $event-func) (canon lift (core func $core-event) (memory $memory) (realloc $realloc) string-encoding=utf8))
  (instance $iface
    (export "on-event" (func $event))
  )
  (export "arke:plugin/hooks@1.0.0" (instance $iface))
)"#
}

#[test]
fn hooks_on_event_dynamic_call_round_trip() -> PluginResult<()> {
    let engine = engine(&test_config())?;
    let (plugin, _dir) = load_plugin(&engine, hooks_ok_wat(), "com.arke.hooks")?;
    let cap = ScopedCap::default();
    plugin.on_event(
        r#"{"event":"on_startup","data":{}}"#,
        &cap,
        HOOK_CALL_TIMEOUT,
        None,
    )?;
    // 同一实例多次调用保持健康。
    plugin.on_event(r#"{"event":"on_files_copied"}"#, &cap, HOOK_CALL_TIMEOUT, None)?;

    // 未导出 hooks 接口的插件返回 MissingExport（不计入失败熔断外的语义错误）。
    let (plain, _dir2) = load_plugin(&engine, &init_ok_wat("Plain", "0.1.0"), "com.arke.nohooks")?;
    let result = plain.on_event("{}", &cap, HOOK_CALL_TIMEOUT, None);
    assert!(matches!(result, Err(PluginError::MissingExport(_))));
    Ok(())
}

#[test]
fn hooks_on_event_hits_timeout_and_opens_breaker() -> PluginResult<()> {
    let engine = engine(&test_config())?;
    let (plugin, _dir) = load_plugin(&engine, hooks_loop_wat(), "com.arke.hookloop")?;
    let cap = ScopedCap::default();
    for _ in 0..3 {
        let result = plugin.on_event("{}", &cap, Duration::from_millis(60), None);
        assert!(matches!(result, Err(PluginError::Timeout(_))), "{result:?}");
    }
    // 熔断器阈值（3）已触发：下一次直接拒绝。
    let result = plugin.on_event("{}", &cap, Duration::from_millis(60), None);
    assert!(matches!(result, Err(PluginError::CircuitOpen(_))), "{result:?}");
    Ok(())
}
