//! Example plugin: custom column + badge evaluators and property metadata.

use arke_plugin_sdk::{
    actions, columns, hooks, preview, search, ui, FileRef, Guest, InitResult,
};

struct Component;

impl Guest for Component {
    fn init() -> Result<InitResult, String> {
        Ok(InitResult {
            name: "Columns Demo".into(),
            version: env!("CARGO_PKG_VERSION").into(),
        })
    }
}

fn bucket(size: u64) -> &'static str {
    if size < 1024 {
        "small"
    } else if size < 1024 * 1024 {
        "medium"
    } else {
        "large"
    }
}

impl columns::Guest for Component {
    fn evaluate_columns(
        files: Vec<FileRef>,
        col_ids: Vec<String>,
    ) -> Result<Vec<Vec<String>>, String> {
        let mut rows = Vec::with_capacity(files.len());
        for file in &files {
            let mut row = Vec::with_capacity(col_ids.len());
            for id in &col_ids {
                row.push(match id.as_str() {
                    "size-bucket" => bucket(file.size).to_owned(),
                    _ => String::new(),
                });
            }
            rows.push(row);
        }
        Ok(rows)
    }

    fn evaluate_cells(
        files: Vec<FileRef>,
        col_ids: Vec<String>,
    ) -> Result<Vec<Vec<columns::CellValue>>, String> {
        let mut rows = Vec::with_capacity(files.len());
        for file in &files {
            let mut row = Vec::with_capacity(col_ids.len());
            for id in &col_ids {
                let cell = match id.as_str() {
                    "size-bucket" => columns::CellValue {
                        display: bucket(file.size).to_owned(),
                        sort: bucket(file.size).to_owned(),
                        badge: None,
                    },
                    "big" => columns::CellValue {
                        display: String::new(),
                        sort: String::new(),
                        badge: Some(columns::Badge {
                            text: "BIG".into(),
                            tone: "warning".into(),
                            tooltip: format!("{} bytes", file.size),
                        }),
                    },
                    _ => columns::CellValue {
                        display: String::new(),
                        sort: String::new(),
                        badge: None,
                    },
                };
                row.push(cell);
            }
            rows.push(row);
        }
        Ok(rows)
    }

    fn get_properties(file: FileRef) -> Result<Vec<(String, String)>, String> {
        Ok(vec![
            ("Size".into(), file.size.to_string()),
            ("Bucket".into(), bucket(file.size).into()),
        ])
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
