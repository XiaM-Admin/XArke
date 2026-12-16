//! Settings › Plugins: the built-in feature plugins (`plugins.rs`), one card with a switch each.
//! Turning one off takes effect at once and is saved with the other settings.

use gpui::AnyElement;
use rust_i18n::t;

use super::settings_panel::{card, group, switch};
use crate::plugins;
use crate::settings::Settings;

/// The Plugins page's rows, in registry order.
pub(super) fn section(s: &Settings) -> Vec<AnyElement> {
    let rows = plugins::PLUGINS
        .iter()
        .map(|plugin| {
            let on = plugins::enabled(plugin.id, s);
            let id = plugin.id;
            card(
                plugin.icon,
                t!(plugin.name),
                Some(t!(plugin.desc)),
                switch(plugin.id.switch_id(), on, move |st| {
                    plugins::set_enabled(id, !on, st);
                }),
            )
        })
        .collect();
    vec![group(None, rows)]
}
