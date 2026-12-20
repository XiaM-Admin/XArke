//! GPUI tests for the last plugin extension points (task 8):
//! - lifecycle hooks: on_startup / on_dir_changed / on_selection_changed / file op events,
//!   100ms trailing throttle, non-blocking slow hooks with timeout + circuit breaker, permission
//!   and subscription gating;
//! - pure-data plugins: theme pack + icon pack installed from a local `.xarke-plugin` zip
//!   (no `plugin.wasm`), live theme switch in Settings › Appearance, icon override in the file
//!   list, and safe fallback after uninstall.

use super::*;
use crate::plugin_hooks::HookDelivery;
use crate::plugins::{InstalledOrigin, PluginService, origin_of};
use crate::settings::{SettingsStore, ThemeMode};
use arke_plugins::PluginError;
use gpui::px;
use std::io::Write as _;
use std::time::Duration;

/// 立即返回的 `on-event` 钩子 WAT 组件。
const HOOKS_OK_WAT: &str = r#"(component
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
)"#;

/// 死循环 `on-event` 钩子组件（模拟慢 / 阻塞钩子）。
const HOOKS_LOOP_WAT: &str = r#"(component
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
)"#;

/// 全部七种钩子事件的清单。
const ALL_HOOKS: [&str; 7] = [
    "on_startup",
    "on_dir_changed",
    "on_selection_changed",
    "on_files_created",
    "on_files_renamed",
    "on_files_deleted",
    "on_files_copied",
];

fn hooks_manifest(id: &str, events: &[&str]) -> String {
    let list = events
        .iter()
        .map(|event| format!("\"{event}\""))
        .collect::<Vec<_>>()
        .join(", ");
    format!(
        r#"[plugin]
id = "{id}"
name = "Hook Demo"
version = "1.0.0"
api_version = "1"

[permissions]
hooks = true

[contributions]
hooks = [{list}]
"#
    )
}

fn zip_bytes(entries: &[(&str, &[u8])]) -> Vec<u8> {
    let mut zip = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    let opts = zip::write::SimpleFileOptions::default()
        .compression_method(zip::CompressionMethod::Deflated);
    for (name, data) in entries {
        zip.start_file(*name, opts).unwrap();
        zip.write_all(data).unwrap();
    }
    zip.finish().unwrap().into_inner()
}

fn init_service(cx: &mut VisualTestContext) -> (tempfile::TempDir, PluginService) {
    let tmp = tempfile::tempdir().unwrap();
    cx.update(|_, cx| {
        PluginService::init(Some(tmp.path().to_path_buf()), cx);
    });
    let service = cx
        .update(|_, cx| PluginService::global(cx))
        .expect("plugin service");
    (tmp, service)
}

/// 直接经存储安装一个 `.xarke-plugin` 字节包。
fn install_bytes(service: &PluginService, id: &str, bytes: &[u8]) {
    let staged = service.store().stage_package(bytes).expect("stage");
    service
        .store()
        .with_install_lock(id, || {
            service
                .store()
                .install(staged, arke_plugins::PluginSource::Local, "")
        })
        .expect("install");
    service.bump_revision();
}

fn install_wat_plugin(service: &PluginService, id: &str, manifest: &str, wat_text: &str) {
    let wasm = wat::parse_str(wat_text).expect("wat");
    let bytes = zip_bytes(&[
        ("plugin.toml", manifest.as_bytes()),
        ("plugin.wasm", &wasm),
    ]);
    install_bytes(service, id, &bytes);
}

/// 模拟 UI 的本地侧载安装：写 `.xarke-plugin` 文件 → `prepare_local_zip_blocking` → `finish_install`。
fn install_local_zip(
    service: &PluginService,
    id: &str,
    entries: &[(&str, &[u8])],
) -> arke_plugins::InstalledPlugin {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(format!("{id}.xarke-plugin"));
    std::fs::write(&path, zip_bytes(entries)).unwrap();
    let prepared = service.prepare_local_zip_blocking(&path).expect("prepare local zip");
    assert!(prepared.new_permissions.is_empty(), "data-only packs ask no permissions");
    service.finish_install(prepared).expect("finish install")
}

fn redraw(view: &Entity<Explorer>, cx: &mut VisualTestContext) {
    view.update(cx, |_, cx| cx.notify());
    cx.update(|window, _| window.refresh());
    cx.run_until_parked();
}

fn redraw_ws(ws: &Entity<Workspace>, cx: &mut VisualTestContext) {
    ws.update(cx, |_, cx| cx.notify());
    cx.update(|window, _| window.refresh());
    cx.run_until_parked();
}

fn deliveries_for(service: &PluginService, plugin_id: &str) -> Vec<HookDelivery> {
    service
        .hook_deliveries()
        .into_iter()
        .filter(|d| d.plugin_id == plugin_id)
        .collect()
}

/// 轮询等待某个插件收到指定事件（`ok` 决定成功或失败投递）。
fn wait_delivery(service: &PluginService, plugin_id: &str, event: &str, ok: bool, what: &str) {
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        if service
            .hook_deliveries()
            .iter()
            .any(|d| d.plugin_id == plugin_id && d.event == event && d.ok == ok)
        {
            return;
        }
        assert!(Instant::now() < deadline, "timed out waiting for hook: {what}");
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn count_event(service: &PluginService, plugin_id: &str, event: &str) -> usize {
    service
        .hook_deliveries()
        .iter()
        .filter(|d| d.plugin_id == plugin_id && d.event == event)
        .count()
}

/// 启动事件、选区变化、目录切换都异步投递；高频选区事件在 100ms 窗口内合并（远少于入队数）。
#[gpui::test]
fn plugin_hooks_deliver_startup_navigation_selection_and_throttle(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\a", vec![file("a.txt", 1), file("b.txt", 1)]);
    fs.insert_dir(r"C:\b", vec![file("c.txt", 1)]);
    let (view, cx) = setup(cx, fs, Arc::new(FakeShell::default()), r"C:\a");
    cx.simulate_resize(gpui::size(px(1200.), px(800.)));
    wait_until(cx, &view, "load", loaded(r"C:\a"));
    let (_tmp, service) = init_service(cx);
    install_wat_plugin(
        &service,
        "com.arke.hook",
        &hooks_manifest("com.arke.hook", &ALL_HOOKS),
        HOOKS_OK_WAT,
    );
    // 建立目录 / 选区基线（首次渲染只记录不投递）。
    redraw(&view, cx);

    // on_startup：显式投递一次（应用启动时在服务初始化处触发）。
    service.emit_hook("on_startup", serde_json::json!({}));
    wait_delivery(&service, "com.arke.hook", "on_startup", true, "on_startup");

    // 选区变化：选中第一行后重绘触发 on_selection_changed。
    cx.simulate_keystrokes("down");
    redraw(&view, cx);
    wait_delivery(
        &service,
        "com.arke.hook",
        "on_selection_changed",
        true,
        "selection changed",
    );

    // 目录变化：跳到另一目录后重绘触发 on_dir_changed。
    view.update(cx, |v, cx| {
        v.navigate(PathBuf::from(r"C:\b"), arke_core::NavKind::New, cx);
    });
    wait_until(cx, &view, "load b", loaded(r"C:\b"));
    redraw(&view, cx);
    wait_delivery(&service, "com.arke.hook", "on_dir_changed", true, "dir changed");

    // 节流：短时间内 50 次选区事件只产生首投 + 尾合并一次（最多 3 次投递）。
    std::thread::sleep(Duration::from_millis(150));
    let before = count_event(&service, "com.arke.hook", "on_selection_changed");
    for _ in 0..50 {
        service.emit_hook("on_selection_changed", serde_json::json!({"dir": r"C:\b"}));
    }
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        assert!(Instant::now() < deadline, "timed out waiting for throttled delivery");
        let delivered = count_event(&service, "com.arke.hook", "on_selection_changed");
        if delivered > before && service.hook_queue_len() == 0 {
            let delta = delivered - before;
            assert!(delta <= 3, "50 rapid events must coalesce, got {delta} deliveries");
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// 文件操作（复制 / 新建 / 重命名 / 删除）完成后均异步投递对应钩子事件。
#[gpui::test]
fn plugin_hooks_deliver_file_operation_events(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\a", vec![file("a.txt", 1), file("b.txt", 1)]);
    fs.insert_dir(r"C:\b", vec![]);
    let shell = Arc::new(FakeShell::default());
    apply_to_fake_fs(&fs, &shell);
    let (view, cx) = setup(cx, fs, Arc::clone(&shell), r"C:\a");
    cx.simulate_resize(gpui::size(px(1200.), px(800.)));
    wait_until(cx, &view, "load", loaded(r"C:\a"));
    let (_tmp, service) = init_service(cx);
    install_wat_plugin(
        &service,
        "com.arke.hook",
        &hooks_manifest("com.arke.hook", &ALL_HOOKS),
        HOOKS_OK_WAT,
    );

    // 复制：选中 a.txt → Ctrl+C → 到 C:\b → Ctrl+V。
    cx.simulate_keystrokes("down ctrl-c");
    wait_shell_in(cx, "put on clipboard", || shell.clipboard().is_some());
    view.update(cx, |v, cx| {
        v.navigate(PathBuf::from(r"C:\b"), arke_core::NavKind::New, cx);
    });
    wait_until(cx, &view, "load b", loaded(r"C:\b"));
    cx.simulate_keystrokes("ctrl-v");
    wait_until(cx, &view, "copy done", |v| {
        v.ops_running == 0 && shell.ops().len() == 1
    });
    wait_delivery(&service, "com.arke.hook", "on_files_copied", true, "copied");

    // 新建文件夹（op.new_folder → on_files_created）。
    cx.simulate_keystrokes("alt-left");
    wait_until(cx, &view, "back to a", loaded(r"C:\a"));
    right_click(&view, cx, None);
    run_command(&view, cx, MenuCommand::NewFolder);
    wait_until(cx, &view, "new folder done", |v| {
        v.ops_running == 0 && shell.ops().len() == 2
    });
    wait_delivery(&service, "com.arke.hook", "on_files_created", true, "created");
    // 等新文件夹出现在列表并处于选中状态，再重命名。
    wait_until(cx, &view, "new folder listed", |v| view_names(v).len() == 3);
    wait_until(cx, &view, "new folder selected", |v| v.selection.len() == 1);

    // 重命名新建的文件夹（F2 → 输入 → Enter）。
    cx.simulate_keystrokes("f2");
    cx.simulate_input("x");
    cx.simulate_keystrokes("enter");
    wait_until(cx, &view, "rename done", |v| {
        v.ops_running == 0 && shell.ops().len() == 3
    });
    wait_delivery(&service, "com.arke.hook", "on_files_renamed", true, "renamed");
    wait_until(cx, &view, "renamed listed", |v| {
        view_names(v).iter().any(|n| n == "x")
    });

    // 选中重命名后的文件夹并删除。
    view.update(cx, |v, _| {
        v.selection
            .select_names(["x"].into_iter().map(Arc::<str>::from));
    });
    cx.dispatch_action(DeleteFiles);
    wait_until(cx, &view, "delete done", |v| {
        v.ops_running == 0 && shell.ops().len() == 4
    });
    wait_delivery(&service, "com.arke.hook", "on_files_deleted", true, "deleted");
}

/// 慢钩子（死循环）不阻塞 UI 线程与文件操作；单次调用 1s 超时记失败，连续失败后熔断。
#[gpui::test]
fn slow_hook_does_not_block_and_opens_the_breaker(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\a", vec![file("a.txt", 1)]);
    let shell = Arc::new(FakeShell::default());
    let (view, cx) = setup(cx, fs, Arc::clone(&shell), r"C:\a");
    cx.simulate_resize(gpui::size(px(1200.), px(800.)));
    wait_until(cx, &view, "load", loaded(r"C:\a"));
    let (_tmp, service) = init_service(cx);
    install_wat_plugin(
        &service,
        "com.arke.slowhook",
        &hooks_manifest("com.arke.slowhook", &["on_startup"]),
        HOOKS_LOOP_WAT,
    );

    // 入队必须立即返回（非阻塞）。
    let enqueue = Instant::now();
    for _ in 0..6 {
        service.emit_hook("on_startup", serde_json::json!({}));
    }
    assert!(
        enqueue.elapsed() < Duration::from_millis(100),
        "hook enqueue blocked the UI thread: {:?}",
        enqueue.elapsed()
    );

    // 慢钩子在后台超时的同时，主路径的文件操作不受影响（远小于单次钩子 1s 超时）。
    let op_start = Instant::now();
    right_click(&view, cx, None);
    run_command(&view, cx, MenuCommand::NewFolder);
    wait_until(cx, &view, "new folder done", |v| {
        v.ops_running == 0 && shell.ops().len() == 1
    });
    assert!(
        op_start.elapsed() < Duration::from_secs(1),
        "file operation waited for the slow hook: {:?}",
        op_start.elapsed()
    );

    // 6 次调用：前 5 次各自超时并累计失败触发熔断，第 6 次直接以 CircuitOpen 失败。
    let deadline = Instant::now() + Duration::from_secs(25);
    loop {
        let delivered = deliveries_for(&service, "com.arke.slowhook");
        if delivered.len() == 6 {
            assert!(delivered.iter().all(|d| !d.ok), "slow hook never succeeds");
            break;
        }
        assert!(Instant::now() < deadline, "timed out waiting for slow hook failures");
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// 未声明 `hooks` 权限的清单被拒绝；订阅之外的事件不投递，订阅内的事件正常投递。
#[gpui::test]
fn hooks_require_permission_and_subscription(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\a", vec![file("a.txt", 1)]);
    let (view, cx) = setup(cx, fs, Arc::new(FakeShell::default()), r"C:\a");
    wait_until(cx, &view, "load", loaded(r"C:\a"));
    let (_tmp, service) = init_service(cx);

    // 无 hooks 权限却声明钩子贡献点：清单校验拒绝（连暂存都过不了）。
    let no_perm = r#"[plugin]
id = "com.arke.noperm"
name = "No Perm"
version = "1.0.0"
api_version = "1"

[contributions]
hooks = ["on_startup"]
"#;
    let wasm = wat::parse_str(HOOKS_OK_WAT).expect("wat");
    let bytes = zip_bytes(&[
        ("plugin.toml", no_perm.as_bytes()),
        ("plugin.wasm", &wasm),
    ]);
    assert!(
        matches!(service.store().stage_package(&bytes), Err(PluginError::Manifest(_))),
        "hooks contribution without permissions.hooks must be rejected"
    );

    // 仅订阅 on_files_copied：其他事件不投递。
    install_wat_plugin(
        &service,
        "com.arke.sub",
        &hooks_manifest("com.arke.sub", &["on_files_copied"]),
        HOOKS_OK_WAT,
    );
    service.emit_hook("on_startup", serde_json::json!({}));
    service.emit_hook("on_selection_changed", serde_json::json!({}));
    service.emit_hook("on_files_created", serde_json::json!({}));
    service.emit_hook("on_files_copied", serde_json::json!({}));
    wait_delivery(&service, "com.arke.sub", "on_files_copied", true, "copied");
    let all = deliveries_for(&service, "com.arke.sub");
    assert_eq!(all.len(), 1, "only subscribed events are delivered: {all:?}");
    assert_eq!(all[0].event, "on_files_copied");
    assert!(all[0].ok);
}

/// 测试主题包：浅色与深色分节的合法配色。
fn theme_json() -> &'static str {
    r##"{
  "name": "Ocean",
  "light": {
    "surface": "#fbfcfe",
    "ink": "#16202c",
    "signal": "#0b5fd0",
    "on_signal": "#ffffff",
    "ground": "#eef2f7"
  },
  "dark": {
    "surface": "#141b24",
    "ink": "#e6edf5",
    "signal": "#6cb6ff",
    "on_signal": "#0c1520",
    "ground": "#0d1219"
  }
}"##
}

fn theme_manifest(id: &str, name: &str) -> String {
    format!(
        r#"[plugin]
id = "{id}"
name = "{name}"
version = "1.0.0"
api_version = "1"
kind = "theme"
"#
    )
}

/// 纯数据主题包：本地 zip 安装（无 wasm）→ 设置 › 外观出现并可选 → 实时生效 →
/// 卸载后自动回退默认主题并清空选择。
#[gpui::test]
fn theme_pack_installs_selects_applies_and_falls_back_on_uninstall(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\s", vec![file("a.txt", 1)]);
    let (ws, cx) = setup_workspace(cx, fs, r"C:\s");
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &view, "load", loaded(r"C:\s"));
    cx.simulate_resize(gpui::size(px(1200.), px(800.)));
    // 固定浅色主题，信号色取自浅色调色板，便于断言插件覆盖生效。
    cx.update(|_, cx| {
        SettingsStore::global(cx).update(cx, |s, cx| {
            s.update(
                |st| {
                    st.theme = ThemeMode::Light;
                    st.accent = crate::settings::Accent::Arke;
                },
                cx,
            );
        });
    });
    cx.run_until_parked();
    cx.update(crate::workspace::apply_theme);
    cx.run_until_parked();
    let base_signal = cx.update(|_, _| crate::theme::signal());
    assert!(!cx.update(|_, _| crate::theme::plugin_palette_active()));

    let (_tmp, service) = init_service(cx);
    let manifest = theme_manifest("com.arke.ocean", "Ocean Theme");
    let installed = install_local_zip(
        &service,
        "com.arke.ocean",
        &[
            ("plugin.toml", manifest.as_bytes()),
            ("assets/theme.json", theme_json().as_bytes()),
        ],
    );
    assert_eq!(installed.id, "com.arke.ocean");
    assert!(installed.enabled);
    assert_eq!(origin_of(installed.source), InstalledOrigin::Local);
    // 纯数据插件被当作可执行插件调用时给出清晰错误，而不是崩溃。
    let err = service
        .load_for_call("com.arke.ocean")
        .expect_err("data-only plugin has no component");
    assert!(matches!(err, PluginError::InvalidComponent(_)), "{err}");
    assert!(err.to_string().contains("\u{7eaf}\u{6570}\u{636e}"), "{err}");

    cx.update(|_, cx| crate::plugin_theme::sync(cx));
    cx.run_until_parked();
    let choices = cx.update(|_, cx| crate::plugin_theme::theme_choices(cx));
    assert!(
        choices.iter().any(|c| c.plugin_id == "com.arke.ocean" && c.name == "Ocean Theme"),
        "theme pack should be listed: {choices:?}"
    );

    // 设置 › 外观：出现插件主题卡片与选项（默认 + Ocean Theme）。
    cx.dispatch_action(crate::workspace::OpenSettings);
    cx.run_until_parked();
    ws.update(cx, |ws, cx| {
        ws.settings_category_for_test(&t!("settings.appearance"), cx);
    });
    cx.run_until_parked();
    redraw_ws(&ws, cx);
    assert!(
        cx.debug_bounds("plugin-theme-0").is_some(),
        "default theme option drawn"
    );
    let bounds = cx
        .debug_bounds("plugin-theme-1")
        .expect("plugin theme option drawn");
    cx.simulate_click(bounds.center(), gpui::Modifiers::none());
    cx.run_until_parked();
    redraw_ws(&ws, cx);

    // 选中后实时生效：设置记住 id，调色板覆盖激活，信号色变为主题包的浅色 signal。
    let chosen = cx.update(|_, cx| {
        SettingsStore::global(cx)
            .read(cx)
            .settings
            .plugin_theme
            .clone()
    });
    assert_eq!(chosen.as_deref(), Some("com.arke.ocean"));
    assert!(cx.update(|_, _| crate::theme::plugin_palette_active()));
    let signal = cx.update(|_, _| crate::theme::signal());
    let expected = f32::from(0x0bu8) / 255.;
    assert!(
        (signal.r - expected).abs() < 0.003 && (signal.r - base_signal.r).abs() > 0.01,
        "plugin palette signal not applied: {signal:?} (base {base_signal:?})"
    );

    // 卸载：自动回退默认主题并清空选择。
    service.uninstall_blocking("com.arke.ocean", false).expect("uninstall");
    cx.update(|_, cx| crate::plugin_theme::sync(cx));
    cx.run_until_parked();
    assert!(!cx.update(|_, _| crate::theme::plugin_palette_active()));
    let cleared = cx.update(|_, cx| {
        SettingsStore::global(cx)
            .read(cx)
            .settings
            .plugin_theme
            .clone()
    });
    assert!(cleared.is_none(), "uninstalled theme must clear the setting");
    let back = cx.update(|_, _| crate::theme::signal());
    assert!(
        (back.r - base_signal.r).abs() < 0.003 && (back.g - base_signal.g).abs() < 0.003,
        "default theme not restored: {back:?}"
    );
    assert!(cx.update(|_, cx| crate::plugin_theme::theme_choices(cx)).is_empty());
    cx.update(|_, _| crate::plugin_theme::clear_for_test());
}

const ICON_SVG: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16"><path d="M2 2h10v10H2z" fill="#0b5fd0"/></svg>"##;

fn icon_manifest(id: &str, name: &str) -> String {
    format!(
        r#"[plugin]
id = "{id}"
name = "{name}"
version = "1.0.0"
api_version = "1"
kind = "icon-pack"
"#
    )
}

/// 纯数据图标包：本地 zip 安装后按扩展名 / 文件名覆盖列表图标（恶意与缺失条目忽略），
/// 卸载后回退 Arke 默认图标；本地开发目录挂载同样无需 wasm。
#[gpui::test]
fn icon_pack_overrides_icons_and_falls_back_on_uninstall(cx: &mut TestAppContext) {
    use gpui::AssetSource as _;

    let fs = FakeFs::new();
    fs.insert_dir(
        r"C:\s",
        vec![file("main.rs", 10), file("notes.txt", 10), file("Makefile", 10)],
    );
    let (ws, cx) = setup_workspace(cx, fs, r"C:\s");
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &view, "load", loaded(r"C:\s"));
    cx.simulate_resize(gpui::size(px(1200.), px(800.)));
    let (_tmp, service) = init_service(cx);

    let icons_json = r#"{
  "extensions": {
    "rs": "icons/rust.svg",
    "evil": "icons/evil.svg",
    "miss": "icons/missing.svg"
  },
  "names": { "Makefile": "icons/rust.svg" }
}"#;
    let evil_svg =
        r#"<svg xmlns="http://www.w3.org/2000/svg"><script>alert(1)</script></svg>"#;
    let manifest = icon_manifest("com.arke.icons", "Rust Icons");
    let installed = install_local_zip(
        &service,
        "com.arke.icons",
        &[
            ("plugin.toml", manifest.as_bytes()),
            ("assets/icons.json", icons_json.as_bytes()),
            ("assets/icons/rust.svg", ICON_SVG.as_bytes()),
            ("assets/icons/evil.svg", evil_svg.as_bytes()),
        ],
    );
    assert_eq!(installed.id, "com.arke.icons");
    cx.update(|_, cx| crate::plugin_theme::sync(cx));
    cx.run_until_parked();

    // 扩展名与精确文件名命中；恶意 / 缺失 / 未映射条目回退默认（None）。
    let rs = crate::plugin_theme::icon_for_entry(&file("main.rs", 10)).expect("rs override");
    assert!(rs.starts_with("pluginicon/"), "{rs}");
    assert!(crate::plugin_theme::icon_for_entry(&file("LIB.RS", 1)).is_some());
    assert!(crate::plugin_theme::icon_for_entry(&file("Makefile", 1)).is_some());
    assert!(crate::plugin_theme::icon_for_entry(&file("notes.txt", 1)).is_none());
    assert!(crate::plugin_theme::icon_for_entry(&file("x.evil", 1)).is_none());
    assert!(crate::plugin_theme::icon_for_entry(&file("x.miss", 1)).is_none());
    // 资源源按路径返回清洗后的 SVG 字节（GPUI 的 resvg 渲染路径）。
    let bytes = crate::assets::Assets
        .load(&rs)
        .expect("asset load")
        .expect("svg bytes");
    let text = String::from_utf8_lossy(&bytes);
    assert!(text.contains("#0b5fd0"), "{text}");

    // 列表重绘正常（覆盖图标进入 plain_visual）。
    redraw_ws(&ws, cx);
    let rows = view.update(cx, |v, _| {
        v.model
            .as_ref()
            .map_or(0, |m| m.entries.len())
    });
    assert_eq!(rows, 3);

    // 卸载：覆盖消失，回退默认图标。
    service.uninstall_blocking("com.arke.icons", false).expect("uninstall");
    cx.update(|_, cx| crate::plugin_theme::sync(cx));
    cx.run_until_parked();
    assert!(crate::plugin_theme::icon_for_entry(&file("main.rs", 10)).is_none());
    assert!(crate::plugin_theme::icon_for_entry(&file("Makefile", 1)).is_none());

    // 本地开发目录挂载：纯数据插件无需 plugin.wasm。
    let dev = tempfile::tempdir().unwrap();
    let assets = dev.path().join("assets").join("icons");
    std::fs::create_dir_all(&assets).unwrap();
    std::fs::write(dev.path().join("plugin.toml"), manifest.as_bytes()).unwrap();
    std::fs::write(dev.path().join("assets").join("icons.json"), icons_json).unwrap();
    std::fs::write(assets.join("rust.svg"), ICON_SVG).unwrap();
    std::fs::write(assets.join("evil.svg"), evil_svg).unwrap();
    let mounted = service
        .register_dev_dir_blocking(dev.path())
        .expect("data-only dev dir mounts without wasm");
    assert_eq!(mounted.id, "com.arke.icons");
    cx.update(|_, cx| crate::plugin_theme::sync(cx));
    cx.run_until_parked();
    assert!(crate::plugin_theme::icon_for_entry(&file("main.rs", 10)).is_some());
    service.uninstall_blocking("com.arke.icons", false).expect("uninstall dev");
    cx.update(|_, cx| crate::plugin_theme::sync(cx));
    cx.update(|_, _| crate::plugin_theme::clear_for_test());
}
