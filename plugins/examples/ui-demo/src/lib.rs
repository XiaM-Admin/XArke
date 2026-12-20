//! Example plugin: declarative sidebar panel built with `UiTreeBuilder`.

use arke_plugin_sdk::serde_json;
use arke_plugin_sdk::{
    actions, columns, host, hooks, parse_ui_event, preview, search, ui, FileRef, Guest,
    InitResult, UiIntent, UiTreeBuilder,
};

struct Component;

impl Guest for Component {
    fn init() -> Result<InitResult, String> {
        Ok(InitResult {
            name: "UI Demo".into(),
            version: env!("CARGO_PKG_VERSION").into(),
        })
    }
}

fn load_clicks() -> i64 {
    host::storage_get("clicks")
        .ok()
        .flatten()
        .and_then(|raw| raw.parse().ok())
        .unwrap_or(0)
}

fn save_clicks(clicks: i64) -> Result<(), String> {
    host::storage_set("clicks", &clicks.to_string())
}

fn panel_tree(ctx: &str, clicks: i64) -> UiTreeBuilder {
    let mut ui = UiTreeBuilder::new();
    let title = ui.styled_text("Demo Panel", "title", "default");
    let dir = ui.key_value("Folder", ctx);
    let count = ui.key_value("Clicks", &clicks.to_string());
    let badge = ui.badge("ready", "success");
    let button = ui.button_styled("inc", "Click me (+1)", "primary", false);
    let copy = ui.button("copy", "Copy token");
    let toggle = ui.toggle("compact", "Compact view", false);
    let select = ui.select(
        "mode",
        Some("Mode"),
        "a",
        &[("a", "Alpha"), ("b", "Beta")],
    );
    let list = ui.list(
        "items",
        &[("i1", "First item", None, true), ("i2", "Second item", None, false)],
        Some("i1"),
    );
    let divider = ui.divider();
    let root = ui.column(&[
        title, badge, dir, count, divider, button, copy, toggle, select, list,
    ]);
    ui.keep_only(&[root]);
    ui
}

impl ui::Guest for Component {
    fn render_panel(_panel_id: String, ctx: String) -> Result<String, String> {
        let summary = serde_json::from_str::<serde_json::Value>(&ctx)
            .ok()
            .and_then(|value| value.get("dir").and_then(|dir| dir.as_str()).map(str::to_owned))
            .unwrap_or_else(|| ctx.clone());
        Ok(panel_tree(&summary, load_clicks()).tree_json())
    }

    fn handle_event(_panel_id: String, event: String) -> Result<String, String> {
        let event = parse_ui_event(&event)?;
        match event.widget_id.as_str() {
            "inc" => {
                let clicks = load_clicks() + 1;
                save_clicks(clicks)?;
                let ui = panel_tree("", clicks);
                Ok(ui.response_json(&[UiIntent::notify(format!("Clicks: {clicks}"))]))
            }
            "copy" => Ok(UiTreeBuilder::intents_only_json(&[UiIntent::copy_text(
                "demo-token",
            )])),
            "compact" => {
                let checked = event.payload == "true";
                let mut ui = panel_tree("", load_clicks());
                let note = ui.text(if checked { "Compact on" } else { "Compact off" });
                ui.keep_only(&[note]);
                Ok(ui.response_json(&[]))
            }
            other => Err(format!("unknown widget `{other}`")),
        }
    }
}

impl actions::Guest for Component {
    fn run_action(
        _action_id: String,
        _files: Vec<FileRef>,
        _form_values: Vec<(String, String)>,
    ) -> Result<String, String> {
        Err("not supported by this example".into())
    }
}

impl preview::Guest for Component {
    fn render_preview(
        _file: FileRef,
        _width: u32,
        _height: u32,
    ) -> Result<preview::PreviewOutput, String> {
        Err("not supported by this example".into())
    }
}

impl columns::Guest for Component {
    fn evaluate_columns(
        _files: Vec<FileRef>,
        _col_ids: Vec<String>,
    ) -> Result<Vec<Vec<String>>, String> {
        Err("not supported by this example".into())
    }

    fn evaluate_cells(
        _files: Vec<FileRef>,
        _col_ids: Vec<String>,
    ) -> Result<Vec<Vec<columns::CellValue>>, String> {
        Err("not supported by this example".into())
    }

    fn get_properties(_file: FileRef) -> Result<Vec<(String, String)>, String> {
        Err("not supported by this example".into())
    }
}

impl search::Guest for Component {
    fn query(_text: String, _scope: Option<String>) -> Result<Vec<String>, String> {
        Err("not supported by this example".into())
    }

    fn query_hits(
        _text: String,
        _scope: Option<String>,
    ) -> Result<Vec<search::SearchHit>, String> {
        Err("not supported by this example".into())
    }

    fn run_command(_cmd_id: String) -> Result<(), String> {
        Err("not supported by this example".into())
    }

    fn run_command_context(
        _cmd_id: String,
        _dir: String,
        _selected: Vec<String>,
        _surface: String,
    ) -> Result<String, String> {
        Err("not supported by this example".into())
    }

    fn match_filter(_file: FileRef) -> bool {
        false
    }

    fn extract_text(_file: FileRef) -> Result<String, String> {
        Err("not supported by this example".into())
    }
}

impl hooks::Guest for Component {
    fn on_event(_event: String) {}
}

arke_plugin_sdk::export_plugin!(Component);
