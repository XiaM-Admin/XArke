//! WASM Component Model exports for the Compress Excel plugin.

wit_bindgen::generate!({
    path: "../../crates/plugins/wit/v1",
    world: "guest",
    generate_all,
});

use std::sync::atomic::AtomicBool;

use arke::plugin::host;
use arke::plugin::types::FileRef;
use arke_plugin_algos::excel_compress::{ExcelOptions, ExcelProgress, compress_bytes};

use crate::logic;

/// The exported component type.
struct Component;

impl Guest for Component {
    fn init() -> Result<InitResult, String> {
        Ok(InitResult {
            name: "Compress Excel".to_owned(),
            version: env!("CARGO_PKG_VERSION").to_owned(),
        })
    }
}

impl exports::arke::plugin::actions::Guest for Component {
    fn run_action(
        action_id: String,
        files: Vec<FileRef>,
        form_values: Vec<(String, String)>,
    ) -> Result<String, String> {
        if action_id != "compress" {
            return Err(format!("unknown action `{action_id}`"));
        }
        if files.len() != 1 {
            return Err("select exactly one .xlsx workbook".to_owned());
        }
        let file = &files[0];
        if file.is_dir {
            return Err(format!("{} is a folder, not a workbook", file.name));
        }
        if !file.name.to_ascii_lowercase().ends_with(".xlsx") {
            return Err(format!("{} is not an .xlsx workbook", file.name));
        }

        let form = logic::parse_form(&form_values);
        let preset = logic::preset(&form);
        host::progress("compress-excel", 0, "Reading workbook");
        let bytes = host::read_file(&file.path)?;
        let cancel = AtomicBool::new(false);
        let report = |progress: ExcelProgress| {
            let percent = if progress.total > 0 {
                u32::try_from(progress.done.saturating_mul(100) / progress.total).unwrap_or(100)
            } else {
                0
            };
            host::progress("compress-excel", percent.min(100), "Compressing workbook");
        };
        let options = ExcelOptions {
            cancel: &cancel,
            progress: &report,
            trim: preset.trim,
            optimize_types: preset.optimize_types,
            keep_hidden: preset.keep_hidden,
            image: preset.image,
        };
        let result = compress_bytes(&bytes, &options).map_err(|error| error.to_string())?;
        drop(bytes);
        if result.cancelled {
            return Ok(logic::format_summary(&file.name, &result));
        }
        let mut message = logic::format_summary(&file.name, &result);
        if result.after < result.before {
            host::progress("compress-excel", 100, "Saving workbook");
            host::commit_atomic_replace(&file.path, &result.data, form.keep_backup)?;
            host::notify("Compress Excel", &message);
        } else {
            host::progress("compress-excel", 100, "Already optimal");
            message = logic::format_summary(&file.name, &result);
        }
        Ok(message)
    }
}

impl exports::arke::plugin::preview::Guest for Component {
    fn render_preview(
        _file: FileRef,
        _width: u32,
        _height: u32,
    ) -> Result<exports::arke::plugin::preview::PreviewOutput, String> {
        Err("Compress Excel does not provide file previews".to_owned())
    }
}

export!(Component);