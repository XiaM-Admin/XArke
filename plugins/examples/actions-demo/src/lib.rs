//! Example plugin: a context-menu action with a declarative form.

use arke_plugin_sdk::{
    actions, columns, form_flag, form_value, hooks, preview, search, ui, FileRef, Guest,
    InitResult,
};

struct Component;

impl Guest for Component {
    fn init() -> Result<InitResult, String> {
        Ok(InitResult {
            name: "Actions Demo".into(),
            version: env!("CARGO_PKG_VERSION").into(),
        })
    }
}

impl actions::Guest for Component {
    fn run_action(
        action_id: String,
        files: Vec<FileRef>,
        form_values: Vec<(String, String)>,
    ) -> Result<String, String> {
        if action_id != "hello" {
            return Err(format!("unknown action `{action_id}`"));
        }
        if files.is_empty() {
            return Err("select at least one file".into());
        }
        let greeting = form_value(&form_values, "greeting").unwrap_or("Hello");
        let exclaim = form_flag(&form_values, "exclaim", true);
        let names: Vec<&str> = files.iter().map(|file| file.name.as_str()).collect();
        let suffix = if exclaim { "!" } else { "." };
        Ok(format!("{greeting}, {}{suffix}", names.join(", ")))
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

impl ui::Guest for Component {
    fn render_panel(_panel_id: String, _ctx: String) -> Result<String, String> {
        Err("not supported by this example".into())
    }

    fn handle_event(_panel_id: String, _event: String) -> Result<String, String> {
        Err("not supported by this example".into())
    }
}

impl hooks::Guest for Component {
    fn on_event(_event: String) {}
}

arke_plugin_sdk::export_plugin!(Component);
