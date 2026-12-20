//! Example plugin: search provider, dynamic command and content text extractor.

use arke_plugin_sdk::{
    actions, columns, host, hooks, preview, search, ui, FileRef, Guest, InitResult,
};

struct Component;

impl Guest for Component {
    fn init() -> Result<InitResult, String> {
        Ok(InitResult {
            name: "Search Demo".into(),
            version: env!("CARGO_PKG_VERSION").into(),
        })
    }
}

impl search::Guest for Component {
    fn query(text: String, _scope: Option<String>) -> Result<Vec<String>, String> {
        Ok(vec![format!("note:{text}")])
    }

    fn query_hits(
        text: String,
        _scope: Option<String>,
    ) -> Result<Vec<search::SearchHit>, String> {
        Ok(vec![search::SearchHit {
            title: format!("Note: {text}"),
            subtitle: "Demo Notes".into(),
            icon: "note".into(),
            kind: "action".into(),
            path: None,
            action_id: Some("count".into()),
            payload: Some(text),
        }])
    }

    fn run_command(cmd_id: String) -> Result<(), String> {
        if cmd_id == "count" {
            Ok(())
        } else {
            Err(format!("unknown command `{cmd_id}`"))
        }
    }

    fn run_command_context(
        cmd_id: String,
        dir: String,
        selected: Vec<String>,
        surface: String,
    ) -> Result<String, String> {
        Ok(format!(
            "{cmd_id}: {dir} ({} selected, from {surface})",
            selected.len()
        ))
    }

    fn match_filter(file: FileRef) -> bool {
        file.name.ends_with(".txt")
    }

    fn extract_text(file: FileRef) -> Result<String, String> {
        let bytes = host::read_file(&file.path)?;
        Ok(String::from_utf8_lossy(&bytes).into_owned())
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
