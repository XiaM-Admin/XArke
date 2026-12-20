//! GPUI tests for plugin extension point D: declarative side panels (`plugin_ui.rs`).
//!
//! 通过安装真实 WAT 测试插件验证：面板入口（完整侧边栏 + 折叠图标栏）、声明式组件渲染、
//! 点击 / 输入 / 开关 / 选择 / 列表 / 树事件回传并更新 UI 树、宿主意图（NavigateTo /
//! SelectFiles / Notify / CopyText）、设置持久化（展开状态与宽度）、惰性激活（未打开不渲染）、
//! 目录切换 100 ms 节流上下文刷新、坏树 / Trap / 超时错误恢复卡片与「重新加载」，
//! 以及无面板插件时侧边栏与图标栏保持原样。

use super::*;
use crate::plugins::PluginService;
use crate::settings::{Settings, SettingsStore};
use gpui::px;

/// 测试插件 manifest：单个右停靠面板，图标使用受限图标名。
fn panel_manifest(id: &str, name: &str) -> String {
    format!(
        r#"[plugin]
id = "{id}"
name = "{name}"
version = "1.0.0"
api_version = "1"

[[contributions.ui]]
id = "board"
title = "Board"
icon = "grid"
dock = "right"
order = 1
"#
    )
}

/// 构造带完整控件集的面板树，首节点文本为 `result_text`，根为第 19 号节点。
///
/// 节点索引：
/// 0 text / 1 badge / 2 icon / 3 key_value / 4 progress / 5 divider / 6 spacer /
/// 7 code_block / 8 empty_state / 9 text_input(q) / 10 toggle(tog) / 11 button(fm) /
/// 12 button(hh) / 13 button(zz) / 14 select(s1) / 15 list(l1) / 16 tree(t2) /
/// 17 section[11,12,13,9,10] / 18 row[1,2,3] / 19 column[0,18,4,5,6,17,14,15,16,7,8]。
fn widgets_tree(result_text: &str) -> String {
    let nodes = serde_json::json!([
        {"type":"text","text":result_text,"size":"title"},
        {"type":"badge","text":"beta","tone":"signal"},
        {"type":"icon","name":"grid","tone":"muted"},
        {"type":"key_value","key":"k","value":"v"},
        {"type":"progress","value":0.5,"label":"half"},
        {"type":"divider"},
        {"type":"spacer","size":8},
        {"type":"code_block","code":"fn main() {}","language":"rust"},
        {"type":"empty_state","title":"Nothing","description":"Empty"},
        {"type":"text_input","id":"q","value":"","placeholder":"Type"},
        {"type":"toggle","id":"tog","label":"Flag","checked":false},
        {"type":"button","id":"fm","label":"Go","style":"primary"},
        {"type":"button","id":"hh","label":"Pick"},
        {"type":"button","id":"zz","label":"Notify","style":"danger"},
        {"type":"select","id":"s1","label":"Pick","value":"bx","options":[{"value":"bx","label":"BX"},{"value":"bv","label":"BV"}]},
        {"type":"list","id":"l1","items":[{"id":"hb","title":"Item B"},{"id":"mj","title":"Item J","subtitle":"second"}]},
        {"type":"tree","id":"t2","items":[{"id":"mx","label":"Node X","has_children":true,"expanded":true},{"id":"hy","label":"Node Y","depth":1}]},
        {"type":"section","title":"Controls","children":[11,12,13,9,10]},
        {"type":"row","gap":"sm","children":[1,2,3]},
        {"type":"column","gap":"md","children":[0,18,4,5,6,17,14,15,16,7,8]}
    ]);
    serde_json::json!({"version":1,"roots":[19],"nodes":nodes}).to_string()
}

/// 事件响应：保留完整控件集并带可选意图。
fn event_response(result_text: &str, intents: serde_json::Value) -> String {
    let tree: serde_json::Value =
        serde_json::from_str(&widgets_tree(result_text)).expect("tree json");
    serde_json::json!({"tree": tree, "intents": intents}).to_string()
}

/// 把 JSON 文本转义为 WAT 字符串字面量内容。
fn wat_escape(json: &str) -> String {
    json.replace('\\', "\\\\").replace('"', "\\\"")
}

/// 生成导出 `arke:plugin/ui@1.0.0` 的面板测试组件。
///
/// - `render-panel`：上下文含 `z`（目录 `C:\zone`）或 `v`（`C:\vault`）时返回对应标记树，
///   否则返回含完整控件集的 `hello ui` 树，用于确定性验证上下文刷新。
/// - `handle-event`：扫描事件 JSON 的字符（键名与 kind 值均不含下列字母）分发响应：
///   `f` → NavigateTo C:\target；`h` → SelectFiles C:\target\file.txt；
///   `z` → Notify + CopyText；`q` → input；`x` → tree；`r` → toggle；`v` → select；`j` → list。
#[allow(
    clippy::too_many_lines,
    reason = "one generated WAT fixture covers every supported event branch"
)]
fn panel_wat() -> String {
    let render_first = widgets_tree("hello ui");
    // 每次调用都是新实例：`ctx` 含 `z`（目录 `C:\zone`）或 `v`（`C:\vault`）时返回不同树，
    // 用来确定性验证上下文刷新。
    let render_zone = widgets_tree("ctx z");
    let render_vault = widgets_tree("ctx v");
    let branch_f = event_response(
        "navigating",
        serde_json::json!([{"type":"navigate_to","path":r"C:\target"}]),
    );
    let branch_h = event_response(
        "selecting",
        serde_json::json!([{"type":"select_files","paths":[r"C:\target\file.txt"]}]),
    );
    let branch_z = event_response(
        "notified",
        serde_json::json!([
            {"type":"notify","message":"saved!"},
            {"type":"copy_text","text":"copied-token"}
        ]),
    );
    let branch_q = event_response("input ok", serde_json::json!([]));
    let branch_x = event_response("tree ok", serde_json::json!([]));
    let branch_r = event_response("toggle ok", serde_json::json!([]));
    let branch_v = event_response("select ok", serde_json::json!([]));
    let branch_j = event_response("list ok", serde_json::json!([]));
    let branch_default = event_response("noop", serde_json::json!([]));

    let mut segments: Vec<(usize, String)> = Vec::new();
    let mut cursor = 16usize;
    let mut place = |json: &str| -> (usize, usize) {
        let bytes = json.len();
        let addr = cursor;
        segments.push((addr, wat_escape(json)));
        cursor = (cursor + bytes + 8) & !7usize;
        (addr, bytes)
    };
    let (r1p, r1l) = place(&render_first);
    let (rzp, rzl) = place(&render_zone);
    let (rvp, rvl) = place(&render_vault);
    let (fp, fl) = place(&branch_f);
    let (hp, hl) = place(&branch_h);
    let (zp, zl) = place(&branch_z);
    let (qp, ql) = place(&branch_q);
    let (xp, xl) = place(&branch_x);
    let (rp, rl) = place(&branch_r);
    let (vp, vl) = place(&branch_v);
    let (jp, jl) = place(&branch_j);
    let (dp, dl) = place(&branch_default);
    assert!(cursor < 60000, "fixture data must fit below the return area");
    let mut data = String::new();
    for (addr, text) in &segments {
        use std::fmt::Write as _;
        let _ = writeln!(data, "    (data (i32.const {addr}) \"{text}\")");
    }

    format!(
        r#"(component
  (core module $m
    (memory (export "memory") 1)
{data}
    (func (export "cabi_realloc") (param i32 i32 i32 i32) (result i32)
      (i32.const 32768)
    )
    (func (export "render-panel") (param i32 i32 i32 i32) (result i32)
      (local $i i32) (local $end i32) (local $c i32) (local $has_z i32) (local $has_v i32)
      (local.set $i (local.get 2))
      (local.set $end (i32.add (local.get 2) (local.get 3)))
      (block $done
        (loop $scan
          (br_if $done (i32.ge_u (local.get $i) (local.get $end)))
          (local.set $c (i32.load8_u (local.get $i)))
          (if (i32.eq (local.get $c) (i32.const 122)) (then (local.set $has_z (i32.const 1))))
          (if (i32.eq (local.get $c) (i32.const 118)) (then (local.set $has_v (i32.const 1))))
          (local.set $i (i32.add (local.get $i) (i32.const 1)))
          (br $scan)))
      (i32.store (i32.const 60000) (i32.const 0))
      (if (local.get $has_z)
        (then
          (i32.store (i32.const 60004) (i32.const {rzp}))
          (i32.store (i32.const 60008) (i32.const {rzl})))
        (else
          (if (local.get $has_v)
            (then
              (i32.store (i32.const 60004) (i32.const {rvp}))
              (i32.store (i32.const 60008) (i32.const {rvl})))
            (else
              (i32.store (i32.const 60004) (i32.const {r1p}))
              (i32.store (i32.const 60008) (i32.const {r1l}))))))
      (i32.const 60000)
    )
    (func (export "cabi_post_render-panel") (param i32))
    (func (export "handle-event") (param i32 i32 i32 i32) (result i32)
      (local $i i32) (local $end i32) (local $c i32)
      (local $rf i32) (local $rh i32) (local $rz i32) (local $rq i32)
      (local $rx i32) (local $rr i32) (local $rv i32) (local $rj i32) (local $ptr i32) (local $len i32)
      (local.set $i (local.get 2))
      (local.set $end (i32.add (local.get 2) (local.get 3)))
      (block $done
        (loop $scan
          (br_if $done (i32.ge_u (local.get $i) (local.get $end)))
          (local.set $c (i32.load8_u (local.get $i)))
          (if (i32.eq (local.get $c) (i32.const 102)) (then (local.set $rf (i32.const 1))))
          (if (i32.eq (local.get $c) (i32.const 104)) (then (local.set $rh (i32.const 1))))
          (if (i32.eq (local.get $c) (i32.const 122)) (then (local.set $rz (i32.const 1))))
          (if (i32.eq (local.get $c) (i32.const 113)) (then (local.set $rq (i32.const 1))))
          (if (i32.eq (local.get $c) (i32.const 120)) (then (local.set $rx (i32.const 1))))
          (if (i32.eq (local.get $c) (i32.const 114)) (then (local.set $rr (i32.const 1))))
          (if (i32.eq (local.get $c) (i32.const 118)) (then (local.set $rv (i32.const 1))))
          (if (i32.eq (local.get $c) (i32.const 106)) (then (local.set $rj (i32.const 1))))
          (local.set $i (i32.add (local.get $i) (i32.const 1)))
          (br $scan)))
      (local.set $ptr (i32.const {dp}))
      (local.set $len (i32.const {dl}))
      (if (local.get $rj) (then (local.set $ptr (i32.const {jp})) (local.set $len (i32.const {jl}))))
      (if (local.get $rv) (then (local.set $ptr (i32.const {vp})) (local.set $len (i32.const {vl}))))
      (if (local.get $rr) (then (local.set $ptr (i32.const {rp})) (local.set $len (i32.const {rl}))))
      (if (local.get $rx) (then (local.set $ptr (i32.const {xp})) (local.set $len (i32.const {xl}))))
      (if (local.get $rq) (then (local.set $ptr (i32.const {qp})) (local.set $len (i32.const {ql}))))
      (if (local.get $rz) (then (local.set $ptr (i32.const {zp})) (local.set $len (i32.const {zl}))))
      (if (local.get $rh) (then (local.set $ptr (i32.const {hp})) (local.set $len (i32.const {hl}))))
      (if (local.get $rf) (then (local.set $ptr (i32.const {fp})) (local.set $len (i32.const {fl}))))
      (i32.store (i32.const 60000) (i32.const 0))
      (i32.store (i32.const 60004) (local.get $ptr))
      (i32.store (i32.const 60008) (local.get $len))
      (i32.const 60000)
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
)"#
    )
}

/// 返回非法 UI 树（未知组件 `webview`）的组件。
fn bad_tree_wat() -> String {
    let bad = r#"{"version":1,"roots":[0],"nodes":[{"type":"webview"}]}"#;
    simple_render_wat(&wat_escape(bad), bad.len())
}

/// `render-panel` 直接 Trap 的组件。
fn trap_wat() -> String {
    let good = r#"{"version":1,"roots":[0],"nodes":[{"type":"text","text":"never"}]}"#;
    let data = wat_escape(good);
    format!(
        r#"(component
  (core module $m
    (memory (export "memory") 1)
    (data (i32.const 16) "{data}")
    (func (export "cabi_realloc") (param i32 i32 i32 i32) (result i32)
      (i32.const 32768)
    )
    (func (export "render-panel") (param i32 i32 i32 i32) (result i32)
      unreachable
    )
    (func (export "cabi_post_render-panel") (param i32))
    (func (export "handle-event") (param i32 i32 i32 i32) (result i32)
      unreachable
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
)"#
    )
}

/// `render-panel` 死循环触发 2 s 超时的组件。
fn timeout_wat() -> String {
    let good = r#"{"version":1,"roots":[0],"nodes":[{"type":"text","text":"never"}]}"#;
    let data = wat_escape(good);
    format!(
        r#"(component
  (core module $m
    (memory (export "memory") 1)
    (data (i32.const 16) "{data}")
    (func (export "cabi_realloc") (param i32 i32 i32 i32) (result i32)
      (i32.const 32768)
    )
    (func (export "render-panel") (param i32 i32 i32 i32) (result i32)
      (loop $l (br $l))
      (i32.const 60000)
    )
    (func (export "cabi_post_render-panel") (param i32))
    (func (export "handle-event") (param i32 i32 i32 i32) (result i32)
      (loop $l (br $l))
      (i32.const 60000)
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
)"#
    )
}

/// 固定返回给定 JSON（已转义的 WAT 文本）的组件。
fn simple_render_wat(data: &str, len: usize) -> String {
    format!(
        r#"(component
  (core module $m
    (memory (export "memory") 1)
    (data (i32.const 16) "{data}")
    (func (export "cabi_realloc") (param i32 i32 i32 i32) (result i32)
      (i32.const 32768)
    )
    (func (export "render-panel") (param i32 i32 i32 i32) (result i32)
      (i32.store (i32.const 60000) (i32.const 0))
      (i32.store (i32.const 60004) (i32.const 16))
      (i32.store (i32.const 60008) (i32.const {len}))
      (i32.const 60000)
    )
    (func (export "cabi_post_render-panel") (param i32))
    (func (export "handle-event") (param i32 i32 i32 i32) (result i32)
      (i32.store (i32.const 60000) (i32.const 0))
      (i32.store (i32.const 60004) (i32.const 16))
      (i32.store (i32.const 60008) (i32.const {len}))
      (i32.const 60000)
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
)"#
    )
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

fn install_plugin(service: &PluginService, id: &str, manifest: &str, wasm: &[u8]) {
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

fn install_wat(service: &PluginService, id: &str, name: &str, wasm_text: String) {
    let wasm = wat::parse_str(&wasm_text).expect("panel wat");
    install_plugin(service, id, &panel_manifest(id, name), &wasm);
}

fn click_selector(cx: &mut VisualTestContext, selector: &str) {
    let selector: &'static str = Box::leak(selector.to_owned().into_boxed_str());
    let bounds = cx
        .debug_bounds(selector)
        .unwrap_or_else(|| panic!("{selector} should be drawn"));
    cx.simulate_click(bounds.center(), gpui::Modifiers::none());
    cx.run_until_parked();
}

fn redraw(ws: &Entity<Workspace>, cx: &mut VisualTestContext) {
    ws.update(cx, |_, cx| cx.notify());
    cx.update(|window, _| window.refresh());
    cx.run_until_parked();
}

fn wait_panel(
    cx: &mut VisualTestContext,
    ws: &Entity<Workspace>,
    what: &str,
    pred: impl Fn(&Workspace) -> bool,
) {
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        cx.run_until_parked();
        if ws.update(cx, |w, _| pred(w)) {
            return;
        }
        assert!(Instant::now() < deadline, "timed out waiting for: {what}");
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn tree_contains_text(ws: &Workspace, needle: &str) -> bool {
    ws.plugin_panel_tree().is_some_and(|tree| {
        tree.nodes.iter().any(|node| {
            matches!(node, arke_plugins::ui::UiElement::Text { text, .. } if text == needle)
        })
    })
}

fn panel_settings(cx: &mut VisualTestContext) -> (bool, Option<String>, f32) {
    cx.update(|_, cx| {
        let store = SettingsStore::global(cx);
        let store = store.read(cx);
        (
            store.settings.plugin_panel_open,
            store.settings.plugin_panel_active.clone(),
            store.settings.plugin_panel_width,
        )
    })
}

fn change_settings(cx: &mut VisualTestContext, f: impl FnOnce(&mut Settings) + 'static) {
    cx.update(|_, cx| {
        let store = SettingsStore::global(cx);
        store.update(cx, |s, cx| s.update(f, cx));
    });
    cx.update(|window, _| window.refresh());
    cx.run_until_parked();
}

/// 面板入口出现在完整侧边栏，点击展开面板并渲染全部受控组件；未打开前面板不触发插件渲染
/// （惰性激活），关闭后停止调用。
#[gpui::test]
fn plugin_panel_entry_opens_renders_components_and_stays_lazy(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\start", vec![file("a.txt", 10)]);
    let (ws, cx) = setup_workspace(cx, fs, r"C:\start");
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &view, "load", loaded(r"C:\start"));
    cx.simulate_resize(gpui::size(px(1200.), px(800.)));
    let (_tmp, service) = init_service(cx);
    install_wat(&service, "com.arke.panel", "Panel Demo", panel_wat());
    redraw(&ws, cx);

    // 未打开：入口在，但面板不渲染、也不调用插件。
    assert!(
        cx.debug_bounds("plugin-panel-entry:com.arke.panel:board").is_some(),
        "sidebar entry should be visible"
    );
    assert!(cx.debug_bounds("plugin-panel-dock").is_none());
    assert_eq!(ws.read_with(cx, |w, _| w.plugin_panel_render_calls()), 0);
    assert!(!ws.read_with(cx, |w, _| w.plugin_panel_is_open()));

    click_selector(cx, "plugin-panel-entry:com.arke.panel:board");
    wait_panel(cx, &ws, "first render", |w| {
        tree_contains_text(w, "hello ui")
    });
    redraw(&ws, cx);
    assert!(ws.read_with(cx, |w, _| w.plugin_panel_is_open()));
    assert_eq!(ws.read_with(cx, |w, _| w.plugin_panel_render_calls()), 1);
    assert!(cx.debug_bounds("plugin-panel-dock").is_some());
    assert!(cx.debug_bounds("plugin-panel:com.arke.panel:board").is_some());
    assert!(cx.debug_bounds("plugin-widget:com.arke.panel:board:fm").is_some());
    assert!(cx.debug_bounds("plugin-widget:com.arke.panel:board:q").is_some());
    assert!(cx.debug_bounds("plugin-widget:com.arke.panel:board:tog").is_some());
    assert!(cx.debug_bounds("plugin-widget:com.arke.panel:board:l1").is_some());
    assert!(cx.debug_bounds("plugin-widget:com.arke.panel:board:t2").is_some());
    let (open, active, _) = panel_settings(cx);
    assert!(open);
    assert_eq!(active.as_deref(), Some("com.arke.panel:board"));

    // 关闭后不再渲染。
    click_selector(cx, "plugin-panel-close:com.arke.panel:board");
    redraw(&ws, cx);
    assert!(!ws.read_with(cx, |w, _| w.plugin_panel_is_open()));
    assert!(cx.debug_bounds("plugin-panel-dock").is_none());
    let calls_after_close = ws.read_with(cx, |w, _| w.plugin_panel_render_calls());
    assert_eq!(calls_after_close, 1);
    let (open, active, _) = panel_settings(cx);
    assert!(!open);
    assert_eq!(active.as_deref(), Some("com.arke.panel:board"));
}

/// 输入（防抖）、开关、选择、列表、树与通知/复制意图的完整交互闭环。
#[allow(
    clippy::too_many_lines,
    reason = "single end-to-end interaction loop across every control kind"
)]
#[gpui::test]
fn plugin_panel_controls_send_events_and_apply_intents(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\start", vec![file("a.txt", 10)]);
    let (ws, cx) = setup_workspace(cx, fs, r"C:\start");
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &view, "load", loaded(r"C:\start"));
    cx.simulate_resize(gpui::size(px(1200.), px(800.)));
    let (_tmp, service) = init_service(cx);
    install_wat(&service, "com.arke.panel", "Panel Demo", panel_wat());
    redraw(&ws, cx);

    click_selector(cx, "plugin-panel-entry:com.arke.panel:board");
    wait_panel(cx, &ws, "first render", |w| {
        tree_contains_text(w, "hello ui")
    });
    redraw(&ws, cx);

    // 开关：false -> 发送 "true"。
    click_selector(cx, "plugin-widget:com.arke.panel:board:tog");
    wait_panel(cx, &ws, "toggle response", |w| {
        tree_contains_text(w, "toggle ok")
    });
    redraw(&ws, cx);

    // 选择：第二个选项值 bv。
    click_selector(cx, "plugin-widget:com.arke.panel:board:s1:option:bv");
    wait_panel(cx, &ws, "select response", |w| {
        tree_contains_text(w, "select ok")
    });
    redraw(&ws, cx);

    // 列表项点击（虚拟滚动行）。
    click_selector(cx, "plugin-widget:com.arke.panel:board:l1:item:mj");
    wait_panel(cx, &ws, "list response", |w| {
        tree_contains_text(w, "list ok")
    });
    redraw(&ws, cx);

    // 树节点点击。
    click_selector(cx, "plugin-widget:com.arke.panel:board:t2:node:mx");
    wait_panel(cx, &ws, "tree response", |w| {
        tree_contains_text(w, "tree ok")
    });
    redraw(&ws, cx);

    // 文本输入：先聚焦（真实输入发生在聚焦状态），防抖 200 ms 后发送。
    ws.update_in(cx, |w, window, cx| {
        w.plugin_panel_focus_input_for_test("q", window, cx);
    });
    cx.run_until_parked();
    ws.update(cx, |w, cx| {
        w.plugin_panel_set_input_for_test("q", "qj", cx);
    });
    assert_eq!(
        ws.read_with(cx, |w, cx| w.plugin_panel_input_text("q", cx)),
        Some("qj".to_owned())
    );
    cx.run_until_parked();
    cx.executor().advance_clock(Duration::from_millis(250));
    cx.run_until_parked();
    wait_panel(cx, &ws, "input response", |w| {
        tree_contains_text(w, "input ok")
    });
    redraw(&ws, cx);

    // 通知 + 复制文本意图。
    click_selector(cx, "plugin-widget:com.arke.panel:board:zz");
    wait_panel(cx, &ws, "notify response", |w| {
        tree_contains_text(w, "notified")
    });
    assert_eq!(
        view.read_with(cx, |v, _| v.notice.clone()),
        Some("saved!".to_owned())
    );
    let clipboard = cx.update(|_, cx| {
        cx.read_from_clipboard().and_then(|item| item.text())
    });
    assert_eq!(clipboard.as_deref(), Some("copied-token"));
}

/// NavigateTo 让当前标签页跳到目标目录；SelectFiles 选框目标目录并选中文件。
#[gpui::test]
fn plugin_panel_navigate_and_select_files_intents(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\start", vec![file("a.txt", 10)]);
    fs.insert_dir(r"C:\target", vec![file("file.txt", 10), file("other.txt", 20)]);
    let (ws, cx) = setup_workspace(cx, fs, r"C:\start");
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &view, "load", loaded(r"C:\start"));
    cx.simulate_resize(gpui::size(px(1200.), px(800.)));
    let (_tmp, service) = init_service(cx);
    install_wat(&service, "com.arke.panel", "Panel Demo", panel_wat());
    redraw(&ws, cx);

    click_selector(cx, "plugin-panel-entry:com.arke.panel:board");
    wait_panel(cx, &ws, "first render", |w| {
        tree_contains_text(w, "hello ui")
    });
    redraw(&ws, cx);

    // SelectFiles：切到目标目录并选中 file.txt。
    // 意图执行后目录变化会触发一次新的渲染，因此直接等待副作用，不断言过渡树。
    click_selector(cx, "plugin-widget:com.arke.panel:board:hh");
    wait_until(cx, &view, "selected file", |v| {
        v.current_path() == Some(Path::new(r"C:\target"))
            && v.selection.names().any(|n| n.as_ref() == "file.txt")
    });
    redraw(&ws, cx);

    // NavigateTo：跳转到目标目录。
    view.update(cx, |v, cx| {
        v.navigate(PathBuf::from(r"C:\start"), arke_core::NavKind::New, cx);
    });
    wait_until(cx, &view, "back to start", loaded(r"C:\start"));
    redraw(&ws, cx);
    cx.executor().advance_clock(Duration::from_millis(150));
    cx.run_until_parked();
    wait_panel(cx, &ws, "controls visible again", |w| {
        tree_contains_text(w, "hello ui")
    });
    redraw(&ws, cx);
    click_selector(cx, "plugin-widget:com.arke.panel:board:fm");
    wait_until(cx, &view, "navigated to target", loaded(r"C:\target"));
}

/// 宽度与展开状态写入设置；折叠图标栏同样有入口；设置往返后恢复同一面板。
#[gpui::test]
fn plugin_panel_width_and_open_state_persist_and_rail_entry_works(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\start", vec![file("a.txt", 10)]);
    let (ws, cx) = setup_workspace(cx, fs, r"C:\start");
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &view, "load", loaded(r"C:\start"));
    cx.simulate_resize(gpui::size(px(1200.), px(800.)));
    let (_tmp, service) = init_service(cx);
    install_wat(&service, "com.arke.panel", "Panel Demo", panel_wat());
    redraw(&ws, cx);

    click_selector(cx, "plugin-panel-entry:com.arke.panel:board");
    wait_panel(cx, &ws, "first render", |w| {
        tree_contains_text(w, "hello ui")
    });
    redraw(&ws, cx);

    // 拖动路径保存宽度到设置。
    ws.update(cx, |w, cx| {
        w.plugin_panel_set_width_for_test(360., cx);
    });
    redraw(&ws, cx);
    let (open, active, width) = panel_settings(cx);
    assert!(open);
    assert_eq!(active.as_deref(), Some("com.arke.panel:board"));
    assert!((width - 360.).abs() < 0.01, "width persisted: {width}");

    // 设置往返：PanelHost::from_settings 恢复展开与当前面板。
    let restored = cx.update(|_, cx| {
        let store = SettingsStore::global(cx);
        let store = store.read(cx);
        crate::plugin_ui::PanelHost::from_settings(&store.settings)
    });
    assert!(restored.open);
    assert_eq!(restored.active_key.as_deref(), Some("com.arke.panel:board"));

    // 收起面板后折叠侧边栏：图标栏入口可再次展开面板，宽度保留。
    click_selector(cx, "plugin-panel-close:com.arke.panel:board");
    redraw(&ws, cx);
    assert!(!ws.read_with(cx, |w, _| w.plugin_panel_is_open()));
    change_settings(cx, |st| st.sidebar_collapsed = true);
    redraw(&ws, cx);
    assert!(cx.debug_bounds("sidebar-rail").is_some());
    assert!(cx.debug_bounds("plugin-panel-rail:com.arke.panel:board").is_some());
    click_selector(cx, "plugin-panel-rail:com.arke.panel:board");
    redraw(&ws, cx);
    wait_panel(cx, &ws, "reopen from rail", |w| {
        w.plugin_panel_is_open()
    });
    let (_, _, width) = panel_settings(cx);
    assert!((width - 360.).abs() < 0.01, "width kept after reopen: {width}");
    assert!(cx.debug_bounds("plugin-panel-dock").is_some());
}

/// 面板未打开时不调用渲染；目录切换时上下文按 100 ms 节流推送并刷新面板；关闭后停止推送。
#[gpui::test]
fn plugin_panel_context_updates_are_throttled_and_stop_when_closed(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\vault", vec![file("a.txt", 10)]);
    fs.insert_dir(r"C:\zone", vec![file("b.txt", 10)]);
    let (ws, cx) = setup_workspace(cx, fs, r"C:\vault");
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &view, "load", loaded(r"C:\vault"));
    cx.simulate_resize(gpui::size(px(1200.), px(800.)));
    let (_tmp, service) = init_service(cx);
    install_wat(&service, "com.arke.panel", "Panel Demo", panel_wat());
    redraw(&ws, cx);

    // 未打开：目录切换不触发任何渲染。
    view.update(cx, |v, cx| {
        v.navigate(PathBuf::from(r"C:\zone"), arke_core::NavKind::New, cx);
    });
    wait_until(cx, &view, "load zone", loaded(r"C:\zone"));
    redraw(&ws, cx);
    cx.executor().advance_clock(Duration::from_millis(200));
    redraw(&ws, cx);
    assert_eq!(ws.read_with(cx, |w, _| w.plugin_panel_render_calls()), 0);

    click_selector(cx, "plugin-panel-entry:com.arke.panel:board");
    wait_panel(cx, &ws, "first render", |w| {
        tree_contains_text(w, "ctx z")
    });
    assert_eq!(ws.read_with(cx, |w, _| w.plugin_panel_render_calls()), 1);

    // 目录在节流窗口内切换：立即帧只排队，不立刻再调插件。
    view.update(cx, |v, cx| {
        v.navigate(PathBuf::from(r"C:\vault"), arke_core::NavKind::New, cx);
    });
    wait_until(cx, &view, "load vault again", loaded(r"C:\vault"));
    ws.update(cx, |w, _| w.plugin_panel_mark_rendered_now_for_test());
    redraw(&ws, cx);
    assert_eq!(
        ws.read_with(cx, |w, _| w.plugin_panel_render_calls()),
        1,
        "context push must wait for the 100 ms window"
    );
    cx.executor().advance_clock(Duration::from_millis(150));
    cx.run_until_parked();
    wait_panel(cx, &ws, "throttled refresh", |w| {
        w.plugin_panel_render_calls() >= 2 && tree_contains_text(w, "ctx v")
    });

    // 关闭后不再推送上下文。
    click_selector(cx, "plugin-panel-close:com.arke.panel:board");
    redraw(&ws, cx);
    let calls = ws.read_with(cx, |w, _| w.plugin_panel_render_calls());
    view.update(cx, |v, cx| {
        v.navigate(PathBuf::from(r"C:\zone"), arke_core::NavKind::New, cx);
    });
    wait_until(cx, &view, "load zone again", loaded(r"C:\zone"));
    redraw(&ws, cx);
    cx.executor().advance_clock(Duration::from_millis(300));
    redraw(&ws, cx);
    assert_eq!(ws.read_with(cx, |w, _| w.plugin_panel_render_calls()), calls);
    assert!(ws.read_with(cx, |w, _| w.plugin_panel_error().is_none()));
}

/// 返回非法 UI 树：面板内显示错误恢复卡片与「重新加载」，点击重新加载再次调用插件；主界面正常。
#[gpui::test]
fn plugin_panel_bad_tree_shows_error_card_and_reloads(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\start", vec![file("a.txt", 10)]);
    let (ws, cx) = setup_workspace(cx, fs, r"C:\start");
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &view, "load", loaded(r"C:\start"));
    cx.simulate_resize(gpui::size(px(1200.), px(800.)));
    let (_tmp, service) = init_service(cx);
    install_wat(&service, "com.arke.badpanel", "Bad Panel", bad_tree_wat());
    redraw(&ws, cx);

    click_selector(cx, "plugin-panel-entry:com.arke.badpanel:board");
    wait_panel(cx, &ws, "bad tree error", |w| {
        w.plugin_panel_error().is_some()
    });
    redraw(&ws, cx);
    assert!(cx.debug_bounds("plugin-panel-error").is_some());
    assert!(cx.debug_bounds("plugin-panel-reload:com.arke.badpanel:board").is_some());
    // 主界面不受影响：资源管理器仍正常导航。
    view.update(cx, |v, cx| {
        v.navigate(PathBuf::from(r"C:\start"), arke_core::NavKind::New, cx);
    });
    wait_until(cx, &view, "main view alive", loaded(r"C:\start"));

    let calls = ws.read_with(cx, |w, _| w.plugin_panel_render_calls());
    click_selector(cx, "plugin-panel-reload:com.arke.badpanel:board");
    wait_panel(cx, &ws, "reload called", |w| {
        w.plugin_panel_render_calls() > calls && w.plugin_panel_error().is_some()
    });
    redraw(&ws, cx);
    assert!(cx.debug_bounds("plugin-panel-error").is_some());
}

/// Trap 与 2 s 超时都只在面板内显示错误卡片，主界面正常。
#[gpui::test]
fn plugin_panel_trap_and_timeout_show_error_cards(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\start", vec![file("a.txt", 10)]);
    let (ws, cx) = setup_workspace(cx, fs, r"C:\start");
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &view, "load", loaded(r"C:\start"));
    cx.simulate_resize(gpui::size(px(1200.), px(800.)));
    let (_tmp, service) = init_service(cx);
    install_wat(&service, "com.arke.trappanel", "Trap Panel", trap_wat());
    install_wat(&service, "com.arke.slowpanel", "Slow Panel", timeout_wat());
    redraw(&ws, cx);

    // Trap。
    click_selector(cx, "plugin-panel-entry:com.arke.trappanel:board");
    wait_panel(cx, &ws, "trap error", |w| {
        w.plugin_panel_error().is_some()
    });
    redraw(&ws, cx);
    assert!(cx.debug_bounds("plugin-panel-error").is_some());
    assert!(cx.debug_bounds("plugin-panel-reload:com.arke.trappanel:board").is_some());
    click_selector(cx, "plugin-panel-close:com.arke.trappanel:board");
    redraw(&ws, cx);

    // 超时（2 s 可取消）。
    click_selector(cx, "plugin-panel-entry:com.arke.slowpanel:board");
    wait_panel(cx, &ws, "timeout error", |w| {
        w.plugin_panel_error().is_some()
    });
    redraw(&ws, cx);
    assert!(cx.debug_bounds("plugin-panel-error").is_some());
    assert!(cx.debug_bounds("plugin-panel-reload:com.arke.slowpanel:board").is_some());
    // 主界面仍正常。
    view.update(cx, |v, cx| {
        v.navigate(PathBuf::from(r"C:\start"), arke_core::NavKind::New, cx);
    });
    wait_until(cx, &view, "main view alive after timeout", loaded(r"C:\start"));
}

/// 无侧边面板插件时：侧边栏与折叠图标栏不出现任何插件入口，面板槽不存在（布局与原来一致）。
#[gpui::test]
fn plugin_panel_absent_leaves_sidebar_and_rail_unchanged(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\start", vec![file("a.txt", 10)]);
    let (ws, cx) = setup_workspace(cx, fs, r"C:\start");
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &view, "load", loaded(r"C:\start"));
    cx.simulate_resize(gpui::size(px(1200.), px(800.)));
    let (_tmp, _service) = init_service(cx);
    redraw(&ws, cx);

    let entries = cx.update(|_, cx| {
        crate::plugin_ui::panel_entries(cx).len()
    });
    assert_eq!(entries, 0);
    assert!(cx.debug_bounds("sidebar-column").is_some());
    assert!(cx.debug_bounds("plugin-panel-dock").is_none());

    change_settings(cx, |st| st.sidebar_collapsed = true);
    redraw(&ws, cx);
    assert!(cx.debug_bounds("sidebar-rail").is_some());
    assert!(cx.debug_bounds("plugin-panel-dock").is_none());
}