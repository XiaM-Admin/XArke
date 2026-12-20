//! SDK 构建器输出与宿主安全解析器的契约测试：SDK 生成的 UI 树 / 响应 JSON 必须能被
//! 宿主 `ui::parse_ui_tree` / `parse_ui_response` 接受，双方事件字段名保持一致。

#![allow(
    clippy::expect_used,
    clippy::unwrap_used,
    reason = "contract test asserts on parse results"
)]

use arke_plugin_sdk::{UiIntent, UiTreeBuilder};

#[test]
fn sdk_ui_tree_and_response_parse_in_host() {
    let mut ui = UiTreeBuilder::new();
    let title = ui.styled_text("Board", "subtitle", "default");
    let badge = ui.badge("ready", "success");
    let q = ui.text_input("q", "", Some("Search"));
    let tog = ui.toggle("flag", "Enabled", true);
    let btn = ui.button_styled("run", "Run", "primary", false);
    let pick = ui.select("mode", Some("Mode"), "b", &[("a", "Alpha"), ("b", "Beta")]);
    let list = ui.list(
        "items",
        &[("i1", "One", Some("first"), true), ("i2", "Two", None, false)],
        Some("i1"),
    );
    let tree = ui.tree(
        "tree",
        &[("n1", "Root", 0, true, Some(true), false)],
        None,
    );
    let kv = ui.key_value("Files", "3");
    let bar = ui.progress(0.5, Some("Half"));
    let code = ui.code_block("fn main() {}", Some("rust"));
    let empty = ui.empty_state("Nothing", Some("Pick a folder"));
    let div = ui.divider();
    let space = ui.spacer(Some(8));
    let icon = ui.icon("folder", "muted");
    let header = ui.row(&[title, badge]);
    let root = ui.column(&[
        header, q, tog, btn, pick, list, tree, kv, bar, code, empty, div, space, icon,
    ]);
    ui.keep_only(&[root]);

    let tree_json = ui.tree_json();
    let parsed = arke_plugins::ui::parse_ui_tree(&tree_json).expect("SDK tree parses");
    assert_eq!(parsed.version, 1);
    assert_eq!(parsed.roots.len(), 1);

    let response = ui.response_json(&[
        UiIntent::navigate_to(r"C:\temp"),
        UiIntent::select_files([r"C:\a.txt", r"C:\b.txt"]),
        UiIntent::notify("done"),
        UiIntent::copy_text("token"),
    ]);
    let parsed = arke_plugins::ui::parse_ui_response(&response).expect("SDK response parses");
    assert!(parsed.tree.is_some());
    assert_eq!(parsed.intents.len(), 4);

    let only = UiTreeBuilder::intents_only_json(&[UiIntent::notify("hi")]);
    let parsed = arke_plugins::ui::parse_ui_response(&only).expect("intents only parses");
    assert!(parsed.tree.is_none());
    assert_eq!(parsed.intents.len(), 1);

    // 宿主事件 JSON → SDK UiEvent 解析。
    let event = arke_plugins::ui::UiEvent::new("q", arke_plugins::ui::UiEventKind::Input, "qj");
    let json = event.to_json().expect("event json");
    let sdk_event = arke_plugin_sdk::parse_ui_event(&json).expect("sdk event parse");
    assert_eq!(sdk_event.widget_id, "q");
    assert_eq!(sdk_event.kind, "input");
    assert_eq!(sdk_event.payload, "qj");
}
