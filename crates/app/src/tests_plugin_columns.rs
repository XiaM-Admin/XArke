//! GPUI tests for plugin-contributed Details columns, badges and Properties metadata.

use super::*;
use crate::prefs::Col;
use gpui::{Modifiers, MouseButton, point, px};

/// 测试插件清单：一个数字排序列、一个徽章、一个属性元数据贡献点（均限定 .dwg）。
#[allow(
    clippy::too_many_lines,
    reason = "inline plugin manifest fixture read top to bottom"
)]
fn columns_manifest() -> &'static str {
    r#"[plugin]
id = "com.arke.cols"
name = "Cols"
version = "1.0.0"
api_version = "1"

[[contributions.columns]]
id = "size"
label = "Plugin Size"
default_width = 110
align = "right"
sort = "number"
extensions = ["dwg"]
target = "files"

[[contributions.badges]]
id = "badge"
label = "Checked"
extensions = ["dwg"]
target = "files"

[contributions.properties]
extensions = ["dwg"]
target = "files"
"#
}

/// 列 / 徽章 / 属性测试用 WAT 组件。
///
/// `evaluate-cells` 按输入文件下标返回数值 30 / 10 / 20（用于排序验证），每个单元格都带
/// badge=Some("OK", "success", "checked")；`get-properties` 返回 ("Layer","TOP") 与
/// ("Checked","Yes")。
#[allow(
    clippy::too_many_lines,
    reason = "inline WAT component fixture for plugin columns and properties"
)]
fn columns_wat() -> String {
    r#"(component
  (core module $m
    (memory (export "memory") 1)
    (data (i32.const 16) "30")
    (data (i32.const 24) "10")
    (data (i32.const 32) "20")
    (data (i32.const 40) "OK")
    (data (i32.const 48) "success")
    (data (i32.const 64) "checked")
    (data (i32.const 80) "Layer")
    (data (i32.const 96) "TOP")
    (data (i32.const 104) "Checked")
    (data (i32.const 120) "Yes")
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
      (local $i i32) (local $j i32) (local $cell i32) (local $base i32) (local $valptr i32)
      (i32.store (i32.const 4096) (i32.const 0))
      (i32.store (i32.const 4100) (i32.const 6000))
      (i32.store (i32.const 4104) (local.get 1))
      (block $done_i
        (loop $loop_i
          (br_if $done_i (i32.ge_u (local.get $i) (local.get 1)))
          (local.set $base (i32.add (i32.const 5200) (i32.mul (local.get $i) (i32.const 128))))
          (i32.store (i32.add (i32.const 6000) (i32.mul (local.get $i) (i32.const 8))) (local.get $base))
          (i32.store (i32.add (i32.const 6004) (i32.mul (local.get $i) (i32.const 8))) (local.get 3))
          (local.set $valptr
            (if (result i32) (i32.eq (local.get $i) (i32.const 0))
              (then (i32.const 16))
              (else (if (result i32) (i32.eq (local.get $i) (i32.const 1))
                (then (i32.const 24))
                (else (i32.const 32))))))
          (block $done_j
            (loop $loop_j
              (br_if $done_j (i32.ge_u (local.get $j) (local.get 3)))
              (local.set $cell (i32.add (local.get $base) (i32.mul (local.get $j) (i32.const 44))))
              (i32.store (local.get $cell) (local.get $valptr))
              (i32.store (i32.add (local.get $cell) (i32.const 4)) (i32.const 2))
              (i32.store (i32.add (local.get $cell) (i32.const 8)) (local.get $valptr))
              (i32.store (i32.add (local.get $cell) (i32.const 12)) (i32.const 2))
              (i32.store8 (i32.add (local.get $cell) (i32.const 16)) (i32.const 1))
              (i32.store (i32.add (local.get $cell) (i32.const 20)) (i32.const 40))
              (i32.store (i32.add (local.get $cell) (i32.const 24)) (i32.const 2))
              (i32.store (i32.add (local.get $cell) (i32.const 28)) (i32.const 48))
              (i32.store (i32.add (local.get $cell) (i32.const 32)) (i32.const 7))
              (i32.store (i32.add (local.get $cell) (i32.const 36)) (i32.const 64))
              (i32.store (i32.add (local.get $cell) (i32.const 40)) (i32.const 7))
              (local.set $j (i32.add (local.get $j) (i32.const 1)))
              (br $loop_j)
            )
          )
          (local.set $j (i32.const 0))
          (local.set $i (i32.add (local.get $i) (i32.const 1)))
          (br $loop_i)
        )
      )
      (i32.const 4096)
    )
    (func (export "cabi_post_evaluate-cells") (param i32))
    (func (export "get-properties") (param i32 i32 i32 i32 i64 i64 i32) (result i32)
      (i32.store (i32.const 4096) (i32.const 0))
      (i32.store (i32.const 4100) (i32.const 4700))
      (i32.store (i32.const 4104) (i32.const 2))
      (i32.store (i32.const 4700) (i32.const 80))
      (i32.store (i32.const 4704) (i32.const 5))
      (i32.store (i32.const 4708) (i32.const 96))
      (i32.store (i32.const 4712) (i32.const 3))
      (i32.store (i32.const 4716) (i32.const 104))
      (i32.store (i32.const 4720) (i32.const 7))
      (i32.store (i32.const 4724) (i32.const 120))
      (i32.store (i32.const 4728) (i32.const 3))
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
    .to_owned()
}

fn init_plugin_service(
    cx: &mut VisualTestContext,
) -> (tempfile::TempDir, crate::plugins::PluginService) {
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
    view.update(cx, |_, cx| cx.notify());
    cx.run_until_parked();
}


/// 当前显示顺序（包含插件列排序结果）。
fn view_names(v: &Explorer) -> Vec<String> {
    v.view()
        .map_or_default(|list| list.iter().map(|e| e.name.to_string()).collect())
}

/// 安装带列/徽章/属性的测试插件：详情视图出现自定义列并异步填充、徽章渲染、点击列头排序、
/// 列显隐持久化，禁用/卸载后列自动隐藏且内置列零破坏。
#[gpui::test]
#[allow(
    clippy::too_many_lines,
    reason = "one end-to-end plugin column scenario: fill, sort, hide, resize, disable and uninstall"
)]
fn plugin_columns_fill_sort_badge_and_hide_on_disable(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(
        r"C:\c",
        vec![
            file("a.dwg", 10),
            file("b.dwg", 20),
            file("c.dwg", 30),
            file("d.txt", 1),
        ],
    );
    let shell = Arc::new(FakeShell::default());
    let (view, cx) = setup(cx, fs, shell, r"C:\c");
    cx.simulate_resize(gpui::size(px(1200.), px(800.)));
    wait_until(cx, &view, "load", loaded(r"C:\c"));
    cx.update(|_, cx| crate::prefs::apply(&crate::settings::SettingsStore::global(cx).read(cx).settings));
    cx.run_until_parked();
    let baseline_headers = view.update(cx, |v, _| v.header_for_test());
    let baseline_labels: Vec<String> = baseline_headers
        .iter()
        .filter_map(|(col, _)| match col {
            Col::Name | Col::Modified | Col::Type | Col::Size => Some(format!("{col:?}")),
            _ => None,
        })
        .collect();

    let (_tmp, service) = init_plugin_service(cx);
    let wasm = wat::parse_str(columns_wat()).expect("wat");
    install_plugin(&service, "com.arke.cols", columns_manifest(), &wasm);
    refresh(&view, cx);

    // 列头出现插件列，宽度取清单 default_width。
    wait_until(cx, &view, "plugin column header", |v| {
        v.header_labels_for_test().iter().any(|l| l == "Plugin Size")
    });
    let plugin_headers = view.update(cx, |v, _| v.plugin_header_columns_for_test());
    assert!(
        plugin_headers
            .iter()
            .any(|(k, _, w)| k == "plugin:com.arke.cols:size" && *w == px(110.)),
        "plugin header width should use default_width: {plugin_headers:?}"
    );

    // 后台异步求值填充单元格（不阻塞 UI 线程）。
    wait_until(cx, &view, "plugin cells filled", |v| {
        v.plugin_cell_text_for_test("a.dwg", "com.arke.cols", "size").as_deref() == Some("30")
            && v.plugin_cell_text_for_test("b.dwg", "com.arke.cols", "size").as_deref()
                == Some("10")
            && v.plugin_cell_text_for_test("c.dwg", "com.arke.cols", "size").as_deref()
                == Some("20")
    });
    // 不匹配扩展名的条目该列为空（不显示错误）。
    assert_eq!(
        view.update(cx, |v, _| {
            v.plugin_cell_text_for_test("d.txt", "com.arke.cols", "size")
        }),
        None
    );

    // 徽章在列表行渲染。
    wait_until(cx, &view, "plugin badge", |v| {
        v.plugin_badges_for_test("a.dwg") == ["OK"]
    });

    // 点击插件列头：按数值升序排列（未求值/不匹配的 d.txt 稳定排后）。
    let bounds = cx
        .debug_bounds("details-header-plugin:com.arke.cols:size")
        .expect("plugin header bounds");
    cx.simulate_click(bounds.center(), Modifiers::none());
    cx.run_until_parked();
    let sort_after_click = view.update(cx, |v, _| v.plugin_sort_for_test());
    assert_eq!(
        sort_after_click,
        [("plugin:com.arke.cols:size".to_owned(), false)],
        "plain click should sort by the plugin column (numeric: largest first)"
    );
    wait_until(cx, &view, "sorted by plugin column", |v| {
        view_names(v) == ["a.dwg", "c.dwg", "b.dwg", "d.txt"]
    });
    // Shift+点击翻转方向（多键排序的第一键翻转）。
    cx.simulate_click(bounds.center(), Modifiers::shift());
    cx.run_until_parked();
    wait_until(cx, &view, "ascending plugin sort", |v| {
        view_names(v) == ["b.dwg", "c.dwg", "a.dwg", "d.txt"]
    });
    assert_eq!(
        view.update(cx, |v, _| v.plugin_sort_for_test()),
        [("plugin:com.arke.cols:size".to_owned(), true)]
    );

    // 拖拽插件列头到 Modified 之前重排：Name 仍为首列，顺序写入设置。
    let plugin_bounds = cx
        .debug_bounds("details-header-plugin:com.arke.cols:size")
        .expect("plugin header bounds");
    let builtin_headers = view.update(cx, |v, _| v.header_columns_for_test());
    let (modified_left, modified_width) = builtin_headers
        .iter()
        .find(|(c, _, _)| *c == Col::Modified)
        .map_or_else(|| panic!("Modified not in header: {builtin_headers:?}"), |&(_, left, w)| (left, w));
    let start = plugin_bounds.center();
    let end = point(
        modified_left + modified_width / 2.,
        plugin_bounds.center().y,
    );
    cx.simulate_mouse_down(start, MouseButton::Left, Modifiers::none());
    cx.simulate_mouse_move(point(start.x - px(20.), start.y), MouseButton::Left, Modifiers::none());
    cx.simulate_mouse_move(end, MouseButton::Left, Modifiers::none());
    cx.simulate_mouse_up(end, MouseButton::Left, Modifiers::none());
    cx.run_until_parked();
    cx.update(|_, cx| crate::prefs::apply(&crate::settings::SettingsStore::global(cx).read(cx).settings));
    refresh(&view, cx);
    let labels_after_drag = view.update(cx, |v, _| v.header_labels_for_test());
    let saved_order = cx.update(|_, cx| {
        crate::settings::SettingsStore::global(cx)
            .read(cx)
            .settings
            .column_order
            .clone()
    });
    assert_eq!(
        labels_after_drag.first().map(String::as_str),
        Some("Name"),
        "Name stays first after drag: {labels_after_drag:?}"
    );
    assert_eq!(
        labels_after_drag.get(1).map(String::as_str),
        Some("Plugin Size"),
        "plugin column should move before Modified: {labels_after_drag:?}"
    );
    let builtin_after_drag: Vec<String> = view
        .update(cx, |v, _| v.header_for_test())
        .iter()
        .filter_map(|(col, _)| match col {
            Col::Name | Col::Modified | Col::Type | Col::Size => Some(format!("{col:?}")),
            _ => None,
        })
        .collect();
    assert_eq!(
        builtin_after_drag, baseline_labels,
        "built-in column order after Name should stay intact"
    );
    let plugin_at = saved_order.iter().position(|k| k == "plugin:com.arke.cols:size");
    let modified_at = saved_order.iter().position(|k| k == "modified");
    assert!(
        plugin_at.is_some() && plugin_at < modified_at,
        "plugin order should be persisted: {saved_order:?}"
    );

    // 列显隐菜单切换：隐藏后列头消失，设置里记录 key；再次切换恢复。
    let open_menu = |view: &Entity<Explorer>, cx: &mut VisualTestContext| {
        cx.update(|window, cx| {
            view.update(cx, |v, cx| {
                v.open_header_menu(point(px(300.), px(60.)), window, cx);
            });
        });
    };
    open_menu(&view, cx);
    run_command(&view, cx, MenuCommand::TogglePluginColumn(0));
    cx.update(|_, cx| crate::prefs::apply(&crate::settings::SettingsStore::global(cx).read(cx).settings));
    refresh(&view, cx);
    let hidden_now = cx.update(|_, cx| {
        crate::settings::SettingsStore::global(cx)
            .read(cx)
            .settings
            .plugin_columns_hidden
            .clone()
    });
    assert!(
        hidden_now.contains(&"plugin:com.arke.cols:size".to_owned()),
        "toggle should record hidden key: {hidden_now:?}"
    );
    wait_until(cx, &view, "plugin column hidden", |v| {
        !v.header_labels_for_test().iter().any(|l| l == "Plugin Size")
    });
    let hidden = cx.update(|_, cx| {
        crate::settings::SettingsStore::global(cx)
            .read(cx)
            .settings
            .plugin_columns_hidden
            .clone()
    });
    assert!(hidden.contains(&"plugin:com.arke.cols:size".to_owned()));
    open_menu(&view, cx);
    run_command(&view, cx, MenuCommand::TogglePluginColumn(0));
    cx.update(|_, cx| crate::prefs::apply(&crate::settings::SettingsStore::global(cx).read(cx).settings));
    refresh(&view, cx);
    wait_until(cx, &view, "plugin column shown again", |v| {
        v.header_labels_for_test().iter().any(|l| l == "Plugin Size")
    });

    // 调宽持久化：插件列宽写入设置。
    cx.update(|_, _| {
        crate::prefs::set_plugin_width("plugin:com.arke.cols:size", Some(px(180.)));
    });
    refresh(&view, cx);
    let plugin_headers = view.update(cx, |v, _| v.plugin_header_columns_for_test());
    assert!(
        plugin_headers
            .iter()
            .any(|(k, _, w)| k == "plugin:com.arke.cols:size" && *w == px(180.))
    );
    cx.update(|_, cx| {
        crate::settings::SettingsStore::global(cx).update(cx, |store, cx| {
            store.update(
                |st| {
                    st.plugin_column_widths = crate::prefs::stored_plugin_widths();
                },
                cx,
            );
        });
    });
    let saved = cx.update(|_, cx| {
        crate::settings::SettingsStore::global(cx)
            .read(cx)
            .settings
            .plugin_column_widths
            .get("plugin:com.arke.cols:size")
            .copied()
    });
    assert_eq!(saved, Some(180));

    // 禁用插件：自定义列/徽章/排序自动消失，内置列与无插件时完全一致。
    service.set_enabled("com.arke.cols", false).expect("disable");
    refresh(&view, cx);
    wait_until(cx, &view, "plugin column hidden after disable", |v| {
        !v.header_labels_for_test().iter().any(|l| l == "Plugin Size")
            && v.plugin_sort_for_test().is_empty()
            && v.plugin_badges_for_test("a.dwg").is_empty()
    });
    let headers_after = view.update(cx, |v, _| v.header_for_test());
    assert_eq!(headers_after, baseline_headers);
    let labels_after: Vec<String> = headers_after
        .iter()
        .filter_map(|(col, _)| match col {
            Col::Name | Col::Modified | Col::Type | Col::Size => Some(format!("{col:?}")),
            _ => None,
        })
        .collect();
    assert_eq!(labels_after, baseline_labels);
    // 禁用后恢复名称基线顺序。
    wait_until(cx, &view, "builtin order restored", |v| {
        view_names(v) == ["a.dwg", "b.dwg", "c.dwg", "d.txt"]
    });

    // 重新启用：记住的列顺序/列宽仍在；再卸载插件同样不破坏内置列。
    service.set_enabled("com.arke.cols", true).expect("enable");
    refresh(&view, cx);
    wait_until(cx, &view, "plugin column back", |v| {
        v.header_labels_for_test().iter().any(|l| l == "Plugin Size")
    });
    service
        .uninstall_blocking("com.arke.cols", true)
        .expect("uninstall");
    refresh(&view, cx);
    wait_until(cx, &view, "plugin column gone after uninstall", |v| {
        !v.header_labels_for_test().iter().any(|l| l == "Plugin Size")
    });
    assert_eq!(view.update(cx, |v, _| v.header_for_test()), baseline_headers);
}

/// 属性卡片打开时后台查询匹配插件的 get-properties，按插件名追加只读元数据分组；
/// 原生属性（loaded）不受影响。
#[gpui::test]
fn properties_appends_plugin_metadata_group(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\p", vec![file("a.dwg", 10)]);
    let shell = Arc::new(FakeShell::default());
    let tmp = tempfile::tempdir().unwrap();
    cx.update(|cx| {
        crate::plugins::PluginService::init(Some(tmp.path().to_path_buf()), cx);
    });
    let service = cx
        .update(|cx| crate::plugins::PluginService::global(cx))
        .expect("plugin service");
    let wasm = wat::parse_str(columns_wat()).expect("wat");
    install_plugin(&service, "com.arke.cols", columns_manifest(), &wasm);

    let (view, cx) = super::properties_window::props(cx, &fs, &shell, &[(r"C:\p\a.dwg", false)]);
    super::properties_window::ready(cx, &view);
    super::properties_window::wait_for(cx, &view, "plugin metadata group", |p| {
        p.plugin_metadata_for_test()
            .iter()
            .any(|(title, rows)| {
                title == "Cols"
                    && rows
                        == &[
                            ("Layer".to_owned(), "TOP".to_owned()),
                            ("Checked".to_owned(), "Yes".to_owned()),
                        ]
            })
    });
    // 原生属性照常存在。
    assert!(view.update(cx, |p, _| p.is_loaded_for_test()));
}