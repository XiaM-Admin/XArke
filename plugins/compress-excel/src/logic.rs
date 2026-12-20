//! Pure form parsing and result text for the Compress Excel guest plugin.

use arke_plugin_algos::excel_compress::{
    CompressedWorkbook, ExcelImageOptions, ExcelTrim, format_size,
};

/// Compression preset chosen with the radio field.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tier {
    /// Lossless structural cleanup only.
    Light,
    /// Tail trimming, type optimization and picture recompression.
    Balanced,
    /// All-empty row/column trimming plus picture recompression.
    Extreme,
}

/// Values parsed from the declarative action form.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CompressForm {
    /// Chosen preset.
    pub tier: Tier,
    /// JPEG quality for embedded pictures, 10..=100.
    pub quality: u8,
    /// Turn opaque PNG pictures into JPEG.
    pub png_to_jpeg: bool,
    /// Keep hidden and very hidden worksheets.
    pub keep_hidden: bool,
    /// Keep the original workbook as a numbered `.bak`.
    pub keep_backup: bool,
}

impl Default for CompressForm {
    fn default() -> Self {
        Self {
            tier: Tier::Balanced,
            quality: 85,
            png_to_jpeg: false,
            keep_hidden: true,
            keep_backup: true,
        }
    }
}

/// Algorithm options derived from a [`CompressForm`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CompressPreset {
    /// Empty rows/columns to drop.
    pub trim: ExcelTrim,
    /// Turn numeric text cells into numbers.
    pub optimize_types: bool,
    /// Keep hidden sheets.
    pub keep_hidden: bool,
    /// Picture recompression settings.
    pub image: Option<ExcelImageOptions>,
}

/// Parses the form values handed over by the host, filling defaults for missing fields.
pub fn parse_form(values: &[(String, String)]) -> CompressForm {
    let value = |id: &str| {
        values
            .iter()
            .find(|(key, _)| key == id)
            .map(|(_, value)| value.trim())
    };
    let tier = match value("tier").unwrap_or("balanced").to_ascii_lowercase().as_str() {
        "light" => Tier::Light,
        "extreme" => Tier::Extreme,
        _ => Tier::Balanced,
    };
    let quality = value("quality")
        .and_then(|raw| raw.parse::<f64>().ok())
        .map_or(85, |number| {
            if number.is_finite() {
                number.round().clamp(10.0, 100.0) as u8
            } else {
                85
            }
        });
    CompressForm {
        tier,
        quality,
        png_to_jpeg: parse_bool(value("png_to_jpeg"), false),
        keep_hidden: parse_bool(value("keep_hidden"), true),
        keep_backup: parse_bool(value("keep_backup"), true),
    }
}

/// Maps the form onto the workbook compression options.
pub fn preset(form: &CompressForm) -> CompressPreset {
    match form.tier {
        Tier::Light => CompressPreset {
            trim: ExcelTrim::TailOnly,
            optimize_types: false,
            keep_hidden: form.keep_hidden,
            image: None,
        },
        Tier::Balanced => CompressPreset {
            trim: ExcelTrim::TailOnly,
            optimize_types: true,
            keep_hidden: form.keep_hidden,
            image: Some(ExcelImageOptions {
                max_width: 800,
                jpeg_quality: form.quality,
                png_to_jpeg: form.png_to_jpeg,
            }),
        },
        Tier::Extreme => CompressPreset {
            trim: ExcelTrim::AllEmpty,
            optimize_types: true,
            keep_hidden: form.keep_hidden,
            image: Some(ExcelImageOptions {
                max_width: 640,
                jpeg_quality: form.quality,
                png_to_jpeg: form.png_to_jpeg,
            }),
        },
    }
}

/// Formats the result message, always including the before and after sizes.
pub fn format_summary(name: &str, result: &CompressedWorkbook) -> String {
    if result.cancelled {
        return format!("{name}: cancelled");
    }
    if result.after >= result.before {
        return format!(
            "{name}: already optimal at {}; nothing was written",
            format_size(result.before)
        );
    }
    let saved = result.before - result.after;
    let percent = saved as f64 * 100.0 / result.before.max(1) as f64;
    format!(
        "{name}: {} → {} ({percent:.1}% smaller)",
        format_size(result.before),
        format_size(result.after)
    )
}

/// Whether the form checkbox is on, accepting the usual boolean spellings.
fn parse_bool(raw: Option<&str>, default: bool) -> bool {
    match raw.map(str::to_ascii_lowercase).as_deref() {
        Some("true" | "1" | "yes" | "on") => true,
        Some("false" | "0" | "no" | "off") => false,
        _ => default,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use arke_plugin_algos::excel_compress::ExcelCompressStats;

    fn pairs(entries: &[(&str, &str)]) -> Vec<(String, String)> {
        entries
            .iter()
            .map(|(key, value)| ((*key).to_owned(), (*value).to_owned()))
            .collect()
    }

    #[test]
    fn defaults_match_the_manifest() {
        let form = parse_form(&[]);
        assert_eq!(form, CompressForm::default());
        assert_eq!(form.tier, Tier::Balanced);
        assert_eq!(form.quality, 85);
        assert!(!form.png_to_jpeg);
        assert!(form.keep_hidden);
        assert!(form.keep_backup);
    }

    #[test]
    fn explicit_values_are_parsed_and_clamped() {
        let form = parse_form(&pairs(&[
            ("tier", "extreme"),
            ("quality", "300"),
            ("png_to_jpeg", "true"),
            ("keep_hidden", "false"),
            ("keep_backup", "false"),
        ]));
        assert_eq!(form.tier, Tier::Extreme);
        assert_eq!(form.quality, 100);
        assert!(form.png_to_jpeg);
        assert!(!form.keep_hidden);
        assert!(!form.keep_backup);

        let low = parse_form(&pairs(&[("quality", "1")]));
        assert_eq!(low.quality, 10);
        let nan = parse_form(&pairs(&[("quality", "NaN")]));
        assert_eq!(nan.quality, 85);
    }

    #[test]
    fn presets_follow_the_tier() {
        let light = preset(&parse_form(&pairs(&[("tier", "light")])));
        assert_eq!(light.trim, ExcelTrim::TailOnly);
        assert!(!light.optimize_types);
        assert!(light.image.is_none());

        let balanced = preset(&parse_form(&pairs(&[("tier", "balanced"), ("quality", "77")])));
        assert_eq!(balanced.trim, ExcelTrim::TailOnly);
        assert!(balanced.optimize_types);
        let image = balanced.image.expect("balanced compresses pictures");
        assert_eq!(image.max_width, 800);
        assert_eq!(image.jpeg_quality, 77);
        assert!(!image.png_to_jpeg);

        let extreme = preset(&parse_form(&pairs(&[
            ("tier", "extreme"),
            ("png_to_jpeg", "true"),
        ])));
        assert_eq!(extreme.trim, ExcelTrim::AllEmpty);
        let image = extreme.image.expect("extreme compresses pictures");
        assert_eq!(image.max_width, 640);
        assert!(image.png_to_jpeg);
    }

    fn result(before: u64, after: u64, cancelled: bool) -> CompressedWorkbook {
        CompressedWorkbook {
            data: Vec::new(),
            stats: ExcelCompressStats::default(),
            before,
            after,
            cancelled,
        }
    }

    #[test]
    fn summary_reports_before_after_and_saving() {
        let text = format_summary("report.xlsx", &result(2048, 1024, false));
        assert!(text.contains("report.xlsx"), "{text}");
        assert!(text.contains("2.00 KB"), "{text}");
        assert!(text.contains("1.00 KB"), "{text}");
        assert!(text.contains("50.0% smaller"), "{text}");
    }

    #[test]
    fn summary_says_when_nothing_was_written() {
        let text = format_summary("report.xlsx", &result(2048, 2048, false));
        assert!(text.contains("already optimal"), "{text}");
        let cancelled = format_summary("report.xlsx", &result(2048, 2048, true));
        assert!(cancelled.contains("cancelled"), "{cancelled}");
    }
}