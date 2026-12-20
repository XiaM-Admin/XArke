//! Pure helpers for the Convert Image guest plugin: action ids, paths and summary text.

use arke_plugin_algos::image_convert::{ConvertFormat, can_convert_name};

/// Maps an action ID from `plugin.toml` to the output format it writes.
pub fn format_from_action(action_id: &str) -> Option<ConvertFormat> {
    match action_id.trim().to_ascii_lowercase().as_str() {
        "png" => Some(ConvertFormat::Png),
        "jpeg" | "jpg" => Some(ConvertFormat::Jpeg),
        "webp" => Some(ConvertFormat::WebP),
        "bmp" => Some(ConvertFormat::Bmp),
        "ico" => Some(ConvertFormat::Ico),
        "tiff" | "tif" => Some(ConvertFormat::Tiff),
        _ => None,
    }
}

/// Whether a selected file should be converted to `format`.
///
/// Files whose name is not a readable image, or that already are in the target format, are skipped.
pub fn should_convert(name: &str, format: ConvertFormat) -> bool {
    if !can_convert_name(name) {
        return false;
    }
    let extension = name.rsplit_once('.').map_or("", |(_, extension)| extension);
    !format.matches_extension(extension)
}

/// The new file name beside the source: `photo.png` converted to JPEG becomes `photo.jpg`.
pub fn target_name(name: &str, format: ConvertFormat) -> String {
    let stem = name
        .rsplit_once('.')
        .map(|(stem, _)| stem)
        .filter(|stem| !stem.is_empty())
        .unwrap_or(name);
    format!("{stem}.{}", format.extension())
}

/// The folder part of a path, handling both Windows backslashes and Unix slashes.
///
/// The wasm guest runs with Unix path rules whatever the host OS is, so it parses separators
/// itself instead of using `std::path`.
pub fn parent_dir(path: &str) -> Option<&str> {
    let index = path.rfind(['/', '\\'])?;
    if index == 0 {
        return Some(&path[..1]);
    }
    // `C:\file.png`: keep the trailing separator so the drive root is a valid folder.
    if index == 2 && path.as_bytes()[1] == b':' && path.as_bytes()[0].is_ascii_alphabetic() {
        return Some(&path[..3]);
    }
    Some(&path[..index])
}

/// The last path segment, used as the display name when the host gave none.
pub fn file_name(path: &str) -> &str {
    path.rsplit(['/', '\\']).next().unwrap_or(path)
}

/// Uppercase display name of a target format, for user-facing summaries.
pub fn display_name(format: ConvertFormat) -> &'static str {
    match format {
        ConvertFormat::Png => "PNG",
        ConvertFormat::Jpeg => "JPEG",
        ConvertFormat::WebP => "WebP",
        ConvertFormat::Bmp => "BMP",
        ConvertFormat::Ico => "ICO",
        ConvertFormat::Tiff => "TIFF",
    }
}

/// Counters accumulated while converting a batch.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct BatchSummary {
    /// Images written.
    pub converted: u32,
    /// Images skipped because they were not convertible or already in the target format.
    pub skipped: u32,
    /// Images that failed to decode or write.
    pub failed: u32,
    /// First failure message, for the report.
    pub first_error: Option<String>,
    /// Final paths written, in input order.
    pub outputs: Vec<String>,
}

impl BatchSummary {
    /// Records one converted output.
    pub fn converted(&mut self, path: String) {
        self.converted += 1;
        self.outputs.push(path);
    }

    /// Records one skipped input.
    pub fn skipped(&mut self) {
        self.skipped += 1;
    }

    /// Records one failed input, keeping the first error message.
    pub fn failed(&mut self, message: String) {
        self.failed += 1;
        if self.first_error.is_none() {
            self.first_error = Some(message);
        }
    }

    /// Whether every input was skipped and nothing was attempted.
    pub fn all_skipped(&self) -> bool {
        self.converted == 0 && self.failed == 0 && self.skipped > 0
    }

    /// Human-readable summary, always naming what was written, skipped or failed.
    pub fn text(&self, format: ConvertFormat) -> String {
        let name = display_name(format);
        if self.all_skipped() {
            return format!(
                "Nothing to convert: all {} image(s) are already {name}",
                self.skipped
            );
        }
        let mut parts = vec![format!("Converted {} image(s) to {name}", self.converted)];
        if self.skipped > 0 {
            parts.push(format!("{} skipped", self.skipped));
        }
        if self.failed > 0 {
            parts.push(format!("{} failed", self.failed));
        }
        let mut text = parts.join(", ");
        if let Some(error) = &self.first_error {
            text.push_str(": ");
            text.push_str(error);
        }
        text
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn action_ids_map_to_formats() {
        assert_eq!(format_from_action("png"), Some(ConvertFormat::Png));
        assert_eq!(format_from_action("JPEG"), Some(ConvertFormat::Jpeg));
        assert_eq!(format_from_action("webp"), Some(ConvertFormat::WebP));
        assert_eq!(format_from_action("bmp"), Some(ConvertFormat::Bmp));
        assert_eq!(format_from_action("ico"), Some(ConvertFormat::Ico));
        assert_eq!(format_from_action("tiff"), Some(ConvertFormat::Tiff));
        assert_eq!(format_from_action("gif"), None);
    }

    #[test]
    fn files_already_in_the_target_format_are_skipped() {
        assert!(should_convert("photo.png", ConvertFormat::Jpeg));
        assert!(!should_convert("photo.png", ConvertFormat::Png));
        assert!(!should_convert("photo.jpg", ConvertFormat::Jpeg));
        assert!(should_convert("scan.jpeg", ConvertFormat::Png));
        assert!(!should_convert("notes.txt", ConvertFormat::Png));
    }

    #[test]
    fn target_names_swap_the_extension() {
        assert_eq!(target_name("photo.png", ConvertFormat::Jpeg), "photo.jpg");
        assert_eq!(target_name("archive.v2.png", ConvertFormat::WebP), "archive.v2.webp");
        assert_eq!(target_name("noext", ConvertFormat::Png), "noext.png");
        assert_eq!(target_name(".hidden.png", ConvertFormat::Bmp), ".hidden.bmp");
    }

    #[test]
    fn parent_dirs_work_for_both_separators() {
        assert_eq!(parent_dir("C:\\Users\\me\\photo.png"), Some("C:\\Users\\me"));
        assert_eq!(parent_dir("C:\\photo.png"), Some("C:\\"));
        assert_eq!(parent_dir("/home/me/photo.png"), Some("/home/me"));
        assert_eq!(parent_dir("/photo.png"), Some("/"));
        assert_eq!(parent_dir("photo.png"), None);
        assert_eq!(file_name("C:\\Users\\me\\photo.png"), "photo.png");
        assert_eq!(file_name("/home/me/photo.png"), "photo.png");
    }

    #[test]
    fn summary_mentions_counts_and_first_error() {
        let mut summary = BatchSummary::default();
        summary.converted("/tmp/a.jpg".to_owned());
        summary.skipped();
        summary.failed("bad.png: not an image".to_owned());
        let text = summary.text(ConvertFormat::Jpeg);
        assert!(text.contains("Converted 1"), "{text}");
        assert!(text.contains("1 skipped"), "{text}");
        assert!(text.contains("1 failed"), "{text}");
        assert!(text.contains("bad.png: not an image"), "{text}");
    }

    #[test]
    fn all_skipped_summary_says_nothing_to_convert() {
        let mut summary = BatchSummary::default();
        summary.skipped();
        summary.skipped();
        assert!(summary.all_skipped());
        let text = summary.text(ConvertFormat::Png);
        assert!(text.contains("Nothing to convert"), "{text}");
    }
}