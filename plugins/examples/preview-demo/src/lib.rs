//! Example plugin: a preview provider built with `PreviewBuilder`.

use arke_plugin_sdk::{
    actions, columns, hooks, preview, search, ui, FileRef, Guest, InitResult, PreviewBuilder,
};

struct Component;

impl Guest for Component {
    fn init() -> Result<InitResult, String> {
        Ok(InitResult {
            name: "Preview Demo".into(),
            version: env!("CARGO_PKG_VERSION").into(),
        })
    }
}

impl preview::Guest for Component {
    fn render_preview(
        file: FileRef,
        _width: u32,
        _height: u32,
    ) -> Result<preview::PreviewOutput, String> {
        let body = format!(
            "# {}\n\n- Path: `{}`\n- Size: {} bytes\n- Modified: {}\n",
            file.name, file.path, file.size, file.mtime
        );
        PreviewBuilder::markdown(file.name, body).into_result()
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
