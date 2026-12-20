//! GPUI tests for plugin extension point C: search providers, directory filters, text extractors,
//! dynamic command palette entries and shortcut overrides (`plugin_search.rs`,
//! `explorer_filters.rs`, `commands.rs`, `workspace_shortcuts.rs`).

use super::*;
use crate::explorer::scope::Scope;
use crate::palette::LocationPalette;
use crate::settings::SettingsStore;
use gpui::px;

/// 扩展点测试插件清单：两个搜索提供者、两个命令、一个目录过滤器、一个文本抽取器。
fn ext_manifest() -> &'static str {
    r#"[plugin]
id = "com.arke.ext"
name = "Ext Demo"
version = "1.0.0"
api_version = "1"

[[contributions.search.providers]]
id = "demo"
label = "Demo"
prefix = "demo:"
global = true
extensions = ["txt"]

[[contributions.search.providers]]
id = "act"
label = "Action"
prefix = "act:"
global = false

[[contributions.search.commands]]
id = "hello"
label = "Hello Plugin"
description = "Runs hello"
changes_files = false

[[contributions.search.commands]]
id = "surf"
label = "Surf Plugin"
changes_files = true

[[contributions.filters]]
id = "big"
label = "Big Files"
extensions = ["log"]
target = "files"

[[contributions.text_extractors]]
id = "magic"
label = "Magic Extractor"
extensions = ["dwg"]
"#
}

/// 正常工作的搜索接口 WAT 组件。
///
/// - `query-hits`：`scope` 以 `a` 开头（act 提供者）返回 action 命中（action-id `surf`）；
///   否则返回 path 命中，标题为输入文本本身，路径 `C:\c\a.txt`。输入以 `a` 开头时忙等，
///   用于制造旧请求晚完成的窗口。
/// - `run-command-context`：命令 ID 以 `s` 开头返回 `surface`，否则返回 `dir`。
/// - `match-filter`：size > 15 为真。
/// - `extract-text`：返回 `MAGIC_TOKEN`。
#[allow(
    clippy::too_many_lines,
    reason = "inline WAT component fixture read top to bottom"
)]
fn ext_wat() -> String {
    r#"(component
  (core module $m
    (memory (export "memory") 1)
    (data (i32.const 16) "C:\\c\\a.txt")
    (data (i32.const 32) "star")
    (data (i32.const 40) "path")
    (data (i32.const 48) "action")
    (data (i32.const 56) "surf")
    (data (i32.const 64) "Act Hit")
    (data (i32.const 72) "sub")
    (data (i32.const 80) "p")
    (data (i32.const 96) "MAGIC_TOKEN")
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
      (local $spin i32)
      ;; rest 文本以 a 开头时忙等，模拟慢查询。
      (if (i32.gt_u (local.get 1) (i32.const 0))
        (then
          (if (i32.eq (i32.load8_u (local.get 0)) (i32.const 97))
            (then
              (local.set $spin (i32.const 30000000))
              (block $spin_done
                (loop $spin_loop
                  (br_if $spin_done (i32.eqz (local.get $spin)))
                  (local.set $spin (i32.sub (local.get $spin) (i32.const 1)))
                  (br $spin_loop)))))))
      (i32.store (i32.const 4096) (i32.const 0))
      (i32.store (i32.const 4100) (i32.const 4200))
      (i32.store (i32.const 4104) (i32.const 1))
      (if
        (i32.and
          (i32.ne (local.get 2) (i32.const 0))
          (i32.eq (i32.load8_u (local.get 3)) (i32.const 97)))
        (then
          (i32.store (i32.const 4200) (i32.const 64))
          (i32.store (i32.const 4204) (i32.const 7))
          (i32.store (i32.const 4208) (i32.const 72))
          (i32.store (i32.const 4212) (i32.const 3))
          (i32.store (i32.const 4216) (i32.const 32))
          (i32.store (i32.const 4220) (i32.const 4))
          (i32.store (i32.const 4224) (i32.const 48))
          (i32.store (i32.const 4228) (i32.const 6))
          (i32.store8 (i32.const 4232) (i32.const 0))
          (i32.store8 (i32.const 4244) (i32.const 1))
          (i32.store (i32.const 4248) (i32.const 56))
          (i32.store (i32.const 4252) (i32.const 4))
          (i32.store8 (i32.const 4256) (i32.const 1))
          (i32.store (i32.const 4260) (i32.const 80))
          (i32.store (i32.const 4264) (i32.const 1)))
        (else
          (i32.store (i32.const 4200) (local.get 0))
          (i32.store (i32.const 4204) (local.get 1))
          (i32.store (i32.const 4208) (i32.const 0))
          (i32.store (i32.const 4212) (i32.const 0))
          (i32.store (i32.const 4216) (i32.const 32))
          (i32.store (i32.const 4220) (i32.const 4))
          (i32.store (i32.const 4224) (i32.const 40))
          (i32.store (i32.const 4228) (i32.const 4))
          (i32.store8 (i32.const 4232) (i32.const 1))
          (i32.store (i32.const 4236) (i32.const 16))
          (i32.store (i32.const 4240) (i32.const 10))
          (i32.store8 (i32.const 4244) (i32.const 0))
          (i32.store8 (i32.const 4256) (i32.const 0))))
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
      (if (i32.eq (i32.load8_u (local.get 0)) (i32.const 115))
        (then
          (i32.store (i32.const 4100) (local.get 6))
          (i32.store (i32.const 4104) (local.get 7)))
        (else
          (i32.store (i32.const 4100) (local.get 2))
          (i32.store (i32.const 4104) (local.get 3))))
      (i32.const 4096)
    )
    (func (export "cabi_post_run-command-context") (param i32))
    (func (export "match-filter") (param i32 i32 i32 i32 i64 i64 i32) (result i32)
      (i64.gt_u (local.get 4) (i64.const 15))
    )
    (func (export "extract-text") (param i32 i32 i32 i32 i64 i64 i32) (result i32)
      (i32.store (i32.const 4096) (i32.const 0))
      (i32.store (i32.const 4100) (i32.const 96))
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
    .to_owned()
}

/// 故障插件清单：搜索提供者、过滤器、抽取器与命令都声明。
fn broken_manifest() -> &'static str {
    r#"[plugin]
id = "com.arke.broken"
name = "Broken"
version = "1.0.0"
api_version = "1"

[[contributions.search.providers]]
id = "bad"
label = "Bad"
prefix = "bad:"
global = true

[[contributions.search.commands]]
id = "boom"
label = "Boom"

[[contributions.filters]]
id = "badf"
label = "Broken Filter"
extensions = ["txt"]
target = "files"

[[contributions.text_extractors]]
id = "badx"
label = "Broken Extractor"
extensions = ["dwg"]
"#
}

/// 故障 WAT：`query-hits` / `extract-text` / `run-command*` 返回错误，`match-filter` 死循环触发超时。
#[allow(
    clippy::too_many_lines,
    reason = "inline WAT component fixture read top to bottom"
)]
fn broken_wat() -> String {
    r#"(component
  (core module $m
    (memory (export "memory") 1)
    (data (i32.const 16) "boom")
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
      (i32.store (i32.const 4096) (i32.const 1))
      (i32.store (i32.const 4100) (i32.const 16))
      (i32.store (i32.const 4104) (i32.const 4))
      (i32.const 4096)
    )
    (func (export "cabi_post_query-hits") (param i32))
    (func (export "run-command") (param i32 i32) (result i32)
      (i32.store (i32.const 4096) (i32.const 1))
      (i32.store (i32.const 4100) (i32.const 16))
      (i32.store (i32.const 4104) (i32.const 4))
      (i32.const 4096)
    )
    (func (export "cabi_post_run-command") (param i32))
    (func (export "run-command-context") (param i32 i32 i32 i32 i32 i32 i32 i32) (result i32)
      (i32.store (i32.const 4096) (i32.const 1))
      (i32.store (i32.const 4100) (i32.const 16))
      (i32.store (i32.const 4104) (i32.const 4))
      (i32.const 4096)
    )
    (func (export "cabi_post_run-command-context") (param i32))
    (func (export "match-filter") (param i32 i32 i32 i32 i64 i64 i32) (result i32)
      (loop $l (br $l))
      (i32.const 0)
    )
    (func (export "extract-text") (param i32 i32 i32 i32 i64 i64 i32) (result i32)
      (i32.store (i32.const 4096) (i32.const 1))
      (i32.store (i32.const 4100) (i32.const 16))
      (i32.store (i32.const 4104) (i32.const 4))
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
    .to_owned()
}

fn init_service(cx: &mut VisualTestContext) -> (tempfile::TempDir, crate::plugins::PluginService) {
    let tmp = tempfile::tempdir().unwrap();
    cx.update(|_, cx| {
        crate::plugins::PluginService::init(Some(tmp.path().to_path_buf()), cx);
    });
    let service = cx
        .update(|_, cx| crate::plugins::PluginService::global(cx))
        .expect("plugin service");
    (tmp, service)
}

fn install_plugin(
    service: &crate::plugins::PluginService,
    id: &str,
    manifest: &str,
    wasm: &[u8],
) {
    use std::io::Write as _;
    let mut zip = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    let opts = zip::write::SimpleFileOptions::default()
        .compression_method(zip::CompressionMethod::Deflated);
    zip.start_file("plugin.toml", opts).unwrap();
    zip.write_all(manifest.as_bytes()).unwrap();
    zip.start_file("plugin.wasm", opts).unwrap();
    zip.write_all(wasm).unwrap();
    let bytes = zip.finish().unwrap().into_inner();
    let staged = service.store().stage_package(&bytes).expect("stage");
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

fn refresh(view: &Entity<Explorer>, cx: &mut VisualTestContext) {
    cx.update(|_, cx| crate::commands::refresh(cx));
    view.update(cx, |_, cx| cx.notify());
    cx.run_until_parked();
}

fn view_names(v: &Explorer) -> Vec<String> {
    v.view()
        .map_or_default(|list| list.iter().map(|e| e.name.to_string()).collect())
}

fn search_computer(cx: &mut VisualTestContext, view: &Entity<Explorer>) {
    cx.dispatch_action(FocusFilter);
    cx.update(|window, cx| {
        view.update(cx, |v, cx| {
            v.set_scope(Scope::Computer, cx);
            v.keep_filter_focus(window, cx);
        });
    });
    cx.run_until_parked();
}

fn open_panel(cx: &mut VisualTestContext, view: &Entity<Explorer>) {
    cx.dispatch_action(FocusFilter);
    cx.simulate_keystrokes("alt-down");
    cx.run_until_parked();
    view.update(cx, |_, cx| cx.notify());
    cx.run_until_parked();
}

fn palette(ws: &Entity<Workspace>, cx: &mut VisualTestContext) -> Entity<LocationPalette> {
    ws.update(cx, |ws, _| ws.palette.as_ref().map(|(p, _)| p.clone()))
        .expect("palette open")
}

fn palette_labels(ws: &Entity<Workspace>, cx: &mut VisualTestContext) -> Vec<String> {
    let p = palette(ws, cx);
    p.update(cx, |p, _| p.row_labels())
}

fn click_selector(cx: &mut VisualTestContext, selector: &str) {
    let selector: &'static str = Box::leak(selector.to_owned().into_boxed_str());
    let bounds = cx
        .debug_bounds(selector)
        .unwrap_or_else(|| panic!("{selector} should be drawn"));
    cx.simulate_click(bounds.center(), gpui::Modifiers::none());
    cx.run_until_parked();
}

/// 前缀触发返回 path 命中，Enter 定位到目标文件；action 命中 Enter 以 `search` 上下文执行命令。
#[gpui::test]
fn plugin_search_prefix_enter_navigates_and_runs_action(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\start", vec![]);
    fs.insert_dir(r"C:\c", vec![file("a.txt", 10)]);
    let (view, cx) = setup(cx, fs, Arc::new(FakeShell::default()), r"C:\start");
    cx.simulate_resize(gpui::size(px(1200.), px(800.)));
    wait_until(cx, &view, "load", loaded(r"C:\start"));
    let (_tmp, service) = init_service(cx);
    let wasm = wat::parse_str(ext_wat()).expect("ext wat");
    install_plugin(&service, "com.arke.ext", ext_manifest(), &wasm);
    refresh(&view, cx);

    search_computer(cx, &view);
    cx.simulate_input("demo: xyz");
    wait_until(cx, &view, "plugin path hit", |v| {
        v.plugin_search_hits.len() == 1
            && v.plugin_search_hits[0].title == "xyz"
            && v.plugin_search_prefix
    });
    cx.simulate_keystrokes("enter");
    wait_until(cx, &view, "navigated to plugin hit", |v| {
        v.current_path() == Some(Path::new(r"C:\c"))
            && v.selection.names().any(|n| n.as_ref() == "a.txt")
    });

    // action 命中：前缀 `act:` 路由到 Action 提供者，Enter 调 run-command-context，
    // WAT 回显 surface，因此提示文字应为 "search"。
    search_computer(cx, &view);
    cx.simulate_input("act: run");
    wait_until(cx, &view, "plugin action hit", |v| {
        v.plugin_search_hits.len() == 1
            && v.plugin_search_hits[0].title == "Act Hit"
            && v.plugin_search_prefix
    });
    cx.simulate_keystrokes("enter");
    wait_until(cx, &view, "action notice", |v| {
        v.notice.as_deref() == Some("search")
    });
}

/// 快速连续输入：旧查询（慢）的结果被取消/按串行号丢弃，不覆盖新查询的结果。
#[gpui::test]
fn plugin_search_rapid_typing_drops_stale_results(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\start", vec![]);
    fs.insert_dir(r"C:\c", vec![file("a.txt", 10)]);
    let (view, cx) = setup(cx, fs, Arc::new(FakeShell::default()), r"C:\start");
    wait_until(cx, &view, "load", loaded(r"C:\start"));
    let (_tmp, service) = init_service(cx);
    let wasm = wat::parse_str(ext_wat()).expect("ext wat");
    install_plugin(&service, "com.arke.ext", ext_manifest(), &wasm);
    refresh(&view, cx);

    search_computer(cx, &view);
    cx.simulate_input("demo: alpha");
    cx.simulate_keystrokes("backspace backspace backspace backspace backspace");
    cx.simulate_input("beta");
    wait_until(cx, &view, "latest hit", |v| {
        v.plugin_search_hits.len() == 1 && v.plugin_search_hits[0].title == "beta"
    });
    // 多轮调度后仍是最新结果，旧请求没有把 alpha 写回来。
    for _ in 0..20 {
        cx.run_until_parked();
        std::thread::sleep(Duration::from_millis(5));
        let titles: Vec<String> = view.update(cx, |v, _| {
            v.plugin_search_hits
                .iter()
                .map(|h| h.title.clone())
                .collect()
        });
        assert_eq!(titles, ["beta"]);
    }
}

/// 命令面板搜索并执行插件命令（带当前目录上下文）；快捷键设置页改键持久化；
/// 禁用插件后命令从面板与生效键位移除，但 `Settings::shortcuts` 配置保留。
#[allow(clippy::too_many_lines, reason = "single end-to-end test covers palette, shortcut, disable and kept overrides")]
#[gpui::test]
fn plugin_command_palette_shortcuts_and_disable(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\a\sub", vec![file("one.txt", 10)]);
    let (ws, cx) = setup_workspace(cx, fs, r"C:\a\sub");
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &view, "load", loaded(r"C:\a\sub"));
    let (_tmp, service) = init_service(cx);
    let wasm = wat::parse_str(ext_wat()).expect("ext wat");
    install_plugin(&service, "com.arke.ext", ext_manifest(), &wasm);
    refresh(&view, cx);

    // 命令面板模糊搜索插件命令并回车执行：WAT 回显当前目录。
    cx.simulate_keystrokes("ctrl-shift-p");
    cx.run_until_parked();
    cx.simulate_input("hello plugin");
    cx.run_until_parked();
    assert_eq!(
        palette_labels(&ws, cx).first().map(String::as_str),
        Some("Hello Plugin")
    );
    cx.simulate_keystrokes("enter");
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        cx.run_until_parked();
        if view.update(cx, |v, _| v.notice.as_deref() == Some(r"C:\a\sub")) {
            break;
        }
        assert!(Instant::now() < deadline, "plugin command notice");
        std::thread::sleep(Duration::from_millis(5));
    }

    // 直接派发带参数 Action：surface 上下文为 workspace / file-list。
    cx.dispatch_action(crate::workspace::RunPluginCommand {
        plugin_id: "com.arke.ext".to_owned(),
        command_id: "surf".to_owned(),
    });
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        cx.run_until_parked();
        let notice = view.update(cx, |v, _| v.notice.clone());
        if matches!(notice.as_deref(), Some("workspace" | "file-list")) {
            break;
        }
        assert!(Instant::now() < deadline, "plugin action surface notice");
        std::thread::sleep(Duration::from_millis(5));
    }

    // 键盘快捷键页出现插件命令，并可为它改键。
    cx.dispatch_action(crate::workspace::OpenSettings);
    cx.run_until_parked();
    ws.update(cx, |ws, cx| {
        ws.settings_category_for_test(&t!("settings.shortcuts"), cx);
    });
    cx.run_until_parked();
    let search = ws
        .update(cx, |ws, _| ws.shortcuts_search_for_test())
        .expect("shortcuts search box");
    let focus = search.update(cx, |s, cx| gpui::Focusable::focus_handle(s, cx));
    cx.update(|window, cx| window.focus(&focus, cx));
    cx.simulate_input("hello plugin");
    cx.run_until_parked();
    click_selector(cx, "shortcut-key-plugin:com.arke.ext:hello");
    assert_eq!(
        ws.update(cx, |ws, _| ws.shortcut_recording_for_test()
            .map(|(id, _)| id.to_owned())),
        Some("plugin:com.arke.ext:hello".to_owned())
    );
    cx.simulate_keystrokes("ctrl-shift-h");
    cx.run_until_parked();
    assert_eq!(
        ws.update(cx, |ws, _| ws.shortcut_recording_for_test()),
        None
    );
    let stored = cx.update(|_, cx| {
        SettingsStore::global(cx)
            .read(cx)
            .settings
            .shortcuts
            .clone()
    });
    assert_eq!(
        stored.get("plugin:com.arke.ext:hello").map(Vec::as_slice),
        Some(["ctrl-shift-h".to_owned()].as_slice())
    );

    // 禁用插件：命令从动态源与键位移除，但覆盖配置保留。
    service.set_enabled("com.arke.ext", false).expect("disable");
    refresh(&view, cx);
    // 回到主界面（关闭设置页）：命令已从动态命令源移除，快捷键不再生效。
    ws.update_in(cx, Workspace::close_settings_for_test);
    cx.run_until_parked();
    assert!(
        cx.update(|_, cx| crate::commands::plugin_commands(cx).is_empty()),
        "disabled plugin command leaves the dynamic command source"
    );
    view.update(cx, |v, cx| {
        v.notice = None;
        cx.notify();
    });
    cx.simulate_keystrokes("ctrl-shift-h");
    cx.run_until_parked();
    assert_eq!(view.update(cx, |v, _| v.notice.clone()), None);
    let stored = cx.update(|_, cx| {
        SettingsStore::global(cx)
            .read(cx)
            .settings
            .shortcuts
            .clone()
    });
    assert_eq!(
        stored.get("plugin:com.arke.ext:hello").map(Vec::as_slice),
        Some(["ctrl-shift-h".to_owned()].as_slice()),
        "shortcut overrides survive disabling the plugin"
    );
    cx.simulate_keystrokes("ctrl-shift-p");
    cx.run_until_parked();
    cx.simulate_input("hello plugin");
    cx.run_until_parked();
    assert!(
        !palette_labels(&ws, cx).iter().any(|l| l == "Hello Plugin"),
        "disabled plugin command leaves the palette"
    );
}

/// 目录过滤器芯片：勾选后后台批量求值，仅保留匹配的 .log，不适用条目（目录/.txt）通过；
/// 与名称过滤正交叠加。
#[gpui::test]
fn plugin_filter_chip_filters_directory(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(
        r"C:\c",
        vec![
            dir("sub"),
            file("big.log", 100),
            file("small.log", 5),
            file("note.txt", 50),
        ],
    );
    let (view, cx) = setup(cx, fs, Arc::new(FakeShell::default()), r"C:\c");
    cx.simulate_resize(gpui::size(px(1200.), px(800.)));
    wait_until(cx, &view, "load", loaded(r"C:\c"));
    let (_tmp, service) = init_service(cx);
    let wasm = wat::parse_str(ext_wat()).expect("ext wat");
    install_plugin(&service, "com.arke.ext", ext_manifest(), &wasm);
    refresh(&view, cx);

    open_panel(cx, &view);
    wait_until(cx, &view, "plugin filter chip defs", |v| {
        v.plugin_filter_keys_for_test() == ["plugin:com.arke.ext:big"]
    });
    click_selector(cx, "plugin-filter-plugin:com.arke.ext:big");
    wait_until(cx, &view, "plugin filtered list", |v| {
        v.plugin_filter_done_for_test()
            && view_names(v) == ["sub", "big.log", "note.txt"]
    });

    // 名称过滤与插件过滤器正交叠加。
    cx.dispatch_action(FocusFilter);
    cx.simulate_input("note");
    wait_until(cx, &view, "combined filters", |v| {
        view_names(v) == ["note.txt"] && v.plugin_filter_done_for_test()
    });

    // 取消勾选并清空查询恢复全部。
    view.update(cx, |v, cx| {
        v.toggle_plugin_filter("plugin:com.arke.ext:big", cx);
        v.reset_filter(cx);
        cx.notify();
    });
    cx.run_until_parked();
    for _ in 0..20 {
        std::thread::sleep(Duration::from_millis(5));
        cx.run_until_parked();
    }
    assert_eq!(
        view.update(cx, |v, _| view_names(v)),
        ["sub", "big.log", "note.txt", "small.log"]
    );
}

/// 内容搜索遇到内置不支持的扩展名（.dwg）时调用匹配的文本抽取器，抽取文本参与匹配。
#[gpui::test]
fn plugin_text_extractor_feeds_content_search(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(
        r"C:\c",
        vec![file("drawing.dwg", 32), file("notes.txt", 10)],
    );
    fs.set_content(r"C:\c\drawing.dwg", b"\x00\x01binary".to_vec());
    fs.set_content(r"C:\c\notes.txt", b"nothing here".to_vec());
    let (view, cx) = setup(cx, fs, Arc::new(FakeShell::default()), r"C:\c");
    wait_until(cx, &view, "load", loaded(r"C:\c"));
    let (_tmp, service) = init_service(cx);
    let wasm = wat::parse_str(ext_wat()).expect("ext wat");
    install_plugin(&service, "com.arke.ext", ext_manifest(), &wasm);
    refresh(&view, cx);

    cx.dispatch_action(FocusFilter);
    cx.simulate_input("MAGIC_TOKEN");
    cx.update(|window, cx| view.update(cx, |v, cx| v.toggle_contents(window, cx)));
    wait_until_ticking(cx, &view, "extracted content match", |v| {
        view_names(v) == ["drawing.dwg"] && !v.content_searching()
    });
}

/// 故障插件：过滤器超时、搜索提供者报错、抽取器报错都静默降级，不影响既有名称/内容搜索。
#[gpui::test]
fn broken_plugin_degrades_without_breaking_search_and_filters(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(
        r"C:\c",
        vec![
            file("note.txt", 32),
            file("other.txt", 32),
            file("plain.txt", 16),
            file("broken.dwg", 32),
        ],
    );
    fs.set_content(r"C:\c\plain.txt", b"MAGIC_TOKEN lives here\n".to_vec());
    fs.set_content(r"C:\c\broken.dwg", b"\x00binary".to_vec());
    let (view, cx) = setup(cx, fs, Arc::new(FakeShell::default()), r"C:\c");
    cx.simulate_resize(gpui::size(px(1200.), px(800.)));
    wait_until(cx, &view, "load", loaded(r"C:\c"));
    let (_tmp, service) = init_service(cx);
    let wasm = wat::parse_str(broken_wat()).expect("broken wat");
    install_plugin(&service, "com.arke.broken", broken_manifest(), &wasm);
    refresh(&view, cx);

    // 名称过滤先生效，再勾选故障过滤器（match-filter 死循环 → 500ms 超时），列表保持不变。
    cx.dispatch_action(FocusFilter);
    cx.simulate_input("note");
    view.update(cx, |_, cx| cx.notify());
    cx.run_until_parked();
    assert_eq!(view.update(cx, |v, _| view_names(v)), ["note.txt"]);
    open_panel(cx, &view);
    wait_until(cx, &view, "broken filter defs", |v| {
        v.plugin_filter_keys_for_test() == ["plugin:com.arke.broken:badf"]
    });
    view.update(cx, |v, cx| {
        v.toggle_plugin_filter("plugin:com.arke.broken:badf", cx);
    });
    wait_until(cx, &view, "filter degrades after timeout", |v| {
        v.plugin_filter_done_for_test() && view_names(v) == ["note.txt"]
    });

    // 故障搜索提供者：报错静默跳过，不产生命中也不影响其他搜索路径。
    view.update(cx, Explorer::reset_filter);
    cx.run_until_parked();
    search_computer(cx, &view);
    cx.simulate_input("bad: x");
    wait_until(cx, &view, "broken provider settles", |v| {
        v.plugin_search_hits.is_empty()
    });
    cx.run_until_parked();

    // 故障抽取器：返回错误被忽略，内置文本文件内容搜索仍命中。
    let fs2 = FakeFs::new();
    fs2.insert_dir(r"C:\c", vec![file("plain.txt", 16), file("broken.dwg", 32)]);
    fs2.set_content(r"C:\c\plain.txt", b"MAGIC_TOKEN lives here\n".to_vec());
    fs2.set_content(r"C:\c\broken.dwg", b"\x00binary".to_vec());
    let (view2, cx) = setup(cx, fs2, Arc::new(FakeShell::default()), r"C:\c");
    wait_until(cx, &view2, "load", loaded(r"C:\c"));
    refresh(&view2, cx);
    cx.dispatch_action(FocusFilter);
    cx.simulate_input("MAGIC_TOKEN");
    cx.update(|window, cx| view2.update(cx, |v, cx| v.toggle_contents(window, cx)));
    wait_until_ticking(cx, &view2, "built-in content search still works", |v| {
        view_names(v) == ["plain.txt"] && !v.content_searching()
    });
}