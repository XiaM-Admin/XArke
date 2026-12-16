//! Built-in feature plugins: optional features that can be switched off in Settings › Plugins.
//!
//! A plugin is a built-in part of Arke, not a downloaded package (the engine packs in `packs.rs`
//! are separate). Each plugin has a stable key stored in `Settings::plugins_disabled` when it is
//! turned off; an empty list means every plugin is on, so existing settings files keep today's
//! behaviour and future plugins start enabled. Unknown keys in the list are kept untouched.

use crate::assets::Icon;
use crate::settings::Settings;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PluginId {
    VideoPreview,
    PdfPreview,
    CompressExcel,
    ConvertImage,
}

/// One built-in plugin: its id, the locale keys of its name and one-line description, and its
/// icon on the Plugins page.
pub(crate) struct Plugin {
    pub(crate) id: PluginId,
    pub(crate) name: &'static str,
    pub(crate) desc: &'static str,
    pub(crate) icon: Icon,
}

/// Every built-in plugin, in the order shown on the Plugins page.
pub(crate) const PLUGINS: &[Plugin] = &[
    Plugin {
        id: PluginId::VideoPreview,
        name: "plugins.video_preview",
        desc: "plugins.video_preview_desc",
        icon: Icon::Preview,
    },
    Plugin {
        id: PluginId::PdfPreview,
        name: "plugins.pdf_preview",
        desc: "plugins.pdf_preview_desc",
        icon: Icon::FtPdf,
    },
    Plugin {
        id: PluginId::CompressExcel,
        name: "plugins.compress_excel",
        desc: "plugins.compress_excel_desc",
        icon: Icon::Zip,
    },
    Plugin {
        id: PluginId::ConvertImage,
        name: "plugins.convert_image",
        desc: "plugins.convert_image_desc",
        icon: Icon::Image,
    },
];

impl PluginId {
    /// The stable key stored in `Settings::plugins_disabled`.
    pub(crate) const fn key(self) -> &'static str {
        match self {
            Self::VideoPreview => "video_preview",
            Self::PdfPreview => "pdf_preview",
            Self::CompressExcel => "compress_excel",
            Self::ConvertImage => "convert_image",
        }
    }

    /// The debug selector of the plugin's switch in Settings.
    pub(crate) const fn switch_id(self) -> &'static str {
        match self {
            Self::VideoPreview => "plugin-video_preview",
            Self::PdfPreview => "plugin-pdf_preview",
            Self::CompressExcel => "plugin-compress_excel",
            Self::ConvertImage => "plugin-convert_image",
        }
    }
}

/// Whether the plugin is enabled (the default: only plugins listed as disabled are off).
pub(crate) fn enabled(id: PluginId, settings: &Settings) -> bool {
    !settings.plugins_disabled.iter().any(|key| key == id.key())
}

/// Turns a plugin on or off, keeping other keys (including ones from newer versions) as they are.
pub(crate) fn set_enabled(id: PluginId, on: bool, settings: &mut Settings) {
    let key = id.key();
    if on {
        settings.plugins_disabled.retain(|k| k != key);
    } else if !settings.plugins_disabled.iter().any(|k| k == key) {
        settings.plugins_disabled.push(key.to_owned());
    }
}
