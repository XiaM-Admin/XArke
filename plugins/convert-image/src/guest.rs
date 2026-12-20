//! WASM Component Model exports for the Convert Image plugin.

wit_bindgen::generate!({
    path: "../../crates/plugins/wit/v1",
    world: "guest",
    generate_all,
});

use arke::plugin::host;
use arke::plugin::types::FileRef;
use arke_plugin_algos::image_convert::convert_bytes;

use crate::logic::{self, BatchSummary};

/// The exported component type.
struct Component;

impl Guest for Component {
    fn init() -> Result<InitResult, String> {
        Ok(InitResult {
            name: "Convert Image".to_owned(),
            version: env!("CARGO_PKG_VERSION").to_owned(),
        })
    }
}

impl exports::arke::plugin::actions::Guest for Component {
    fn run_action(
        action_id: String,
        files: Vec<FileRef>,
        _form_values: Vec<(String, String)>,
    ) -> Result<String, String> {
        let format = logic::format_from_action(&action_id)
            .ok_or_else(|| format!("unknown action `{action_id}`"))?;
        if files.is_empty() {
            return Err("select at least one image".to_owned());
        }
        let total = files.len() as u32;
        let mut summary = BatchSummary::default();
        for (index, file) in files.iter().enumerate() {
            let name = if file.name.is_empty() {
                logic::file_name(&file.path).to_owned()
            } else {
                file.name.clone()
            };
            if file.is_dir || !logic::should_convert(&name, format) {
                summary.skipped();
                report_progress(index, total, "Skipping image");
                continue;
            }
            let Some(dir) = logic::parent_dir(&file.path) else {
                summary.failed(format!("{name}: couldn't find the containing folder"));
                report_progress(index, total, "Skipping image");
                continue;
            };
            report_progress(index, total, "Reading image");
            let bytes = match host::read_file(&file.path) {
                Ok(bytes) => bytes,
                Err(error) => {
                    summary.failed(format!("{name}: {error}"));
                    report_progress(index, total, "Skipping image");
                    continue;
                }
            };
            let data = match convert_bytes(&bytes, format) {
                Ok(data) => data,
                Err(error) => {
                    summary.failed(format!("{name}: {error}"));
                    report_progress(index, total, "Skipping image");
                    continue;
                }
            };
            // Release the source buffer before asking the host to write the output.
            drop(bytes);
            let target = logic::target_name(&name, format);
            report_progress(index, total, "Writing image");
            match host::create_sibling(dir, &target, &data) {
                Ok(path) => summary.converted(path),
                Err(error) => summary.failed(format!("{name}: {error}")),
            }
            drop(data);
            report_progress(index, total, "Converting image");
        }
        host::progress("convert-image", 100, "Done");
        let text = summary.text(format);
        if summary.converted == 0 && summary.failed > 0 {
            return Err(text);
        }
        if summary.converted > 0 {
            host::notify("Convert Image", &text);
        }
        Ok(text)
    }
}

/// Reports per-file progress across the batch.
fn report_progress(index: usize, total: u32, label: &str) {
    let percent = u32::try_from(index.saturating_add(1) * 100)
        .unwrap_or(100)
        .checked_div(total)
        .unwrap_or(0)
        .min(100);
    host::progress("convert-image", percent, label);
}

impl exports::arke::plugin::preview::Guest for Component {
    fn render_preview(
        _file: FileRef,
        _width: u32,
        _height: u32,
    ) -> Result<exports::arke::plugin::preview::PreviewOutput, String> {
        Err("Convert Image does not provide file previews".to_owned())
    }
}

export!(Component);