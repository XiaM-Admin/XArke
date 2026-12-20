//! Settings › Plugins: the built-in feature plugins (`plugins.rs`) plus the cloud plugin tabs
//! (installed plugins and the market), with local `.xarke-plugin` import and source management.
//!
//! The page is rebuilt every frame from `PluginService` snapshots; dialogs live in
//! `plugin_dialogs.rs` and are drawn over the page by `render_settings_page`.

use gpui::{AnyElement, App, ClickEvent, Context, Focusable as _, SharedString, Window, div, prelude::*};
use rust_i18n::t;

use super::Workspace;
use super::settings_panel::{Browse, SettingsPage, card, card_min_h, group, row, switch};
use crate::a11y::A11yExt as _;
use crate::keynav::KeyStop as _;
use crate::plugins::{self, InstalledOrigin, MarketEntry, PluginProgress, PluginService, origin_of};
use crate::settings::Settings;
use crate::theme;
use arke_plugins::{InstalledPlugin, RegistryVersion};

/// 宿主当前实现的插件 API 主版本（与 `plugin.toml` 的 `api_version` 对齐）。
const HOST_API: &str = "1";

/// Settings › Plugins 页的标签页。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum PluginTab {
    /// 原有的内置功能开关。
    #[default]
    Builtin,
    /// 已安装的云端 / 本地插件。
    Installed,
    /// 可安装的插件市场。
    Market,
}

/// The Plugins page's sections: tab bar with search and actions, then the selected tab's rows.
pub(super) fn section(
    s: &Settings,
    page: &SettingsPage,
    window: &Window,
    cx: &mut Context<Workspace>,
) -> Vec<AnyElement> {
    let service = PluginService::global(cx);
    let installed = service.as_ref().map_or_else(Vec::new, PluginService::installed);
    let market = service.as_ref().map_or_else(Vec::new, PluginService::market);
    let query = page.plugin_search.read(cx).text().trim().to_lowercase();
    let mut out = vec![group(None, vec![toolbar(s, page, window, cx)])];
    let installed_ids: Vec<&str> = installed.iter().map(|p| p.id.as_str()).collect();
    let missing = migration_recommendations(s, &installed_ids);
    if !missing.is_empty() {
        out.push(group(None, vec![migration_banner(&missing, cx)]));
    }
    if let Some(notice) = page.plugin_notice.clone() {
        out.push(
            div()
                .id("plugin-notice")
                .debug_selector(|| "plugin-notice".to_owned())
                .px(theme::s_4())
                .pt(theme::s_4())
                .text_size(theme::fs_12())
                .text_color(theme::danger())
                .child(notice)
                .into_any_element(),
        );
    }
    match page.plugin_tab {
        PluginTab::Builtin => out.push(group(None, builtin_rows(s, &query))),
        PluginTab::Installed => out.push(group(
            Some(t!("plugins.installed_title")),
            installed_rows(&installed, &query, service.as_ref(), cx),
        )),
        PluginTab::Market => out.push(group(
            Some(t!("plugins.market_title")),
            market_rows(&market, &installed, &query, service.as_ref(), cx),
        )),
    }
    out
}

/// Tab chips, the filter box, and the "local package" / "dev folder" / "sources" actions.
fn toolbar(
    s: &Settings,
    page: &SettingsPage,
    window: &Window,
    cx: &mut Context<Workspace>,
) -> AnyElement {
    let current = page.plugin_tab;
    let chip = |id: &'static str,
                label: SharedString,
                target: PluginTab,
                cx: &mut Context<Workspace>| {
        let on = current == target;
        div()
            .id(id)
            .debug_selector(move || id.to_owned())
            .a11y(gpui::Role::Tab, label.clone())
            .aria_selected(on)
            .key_stop()
            .h(theme::h_ctl_sm())
            .px(theme::s_12())
            .flex()
            .items_center()
            .rounded(theme::r_8())
            .cursor_pointer()
            .text_size(theme::fs_12())
            .when(on, |d| {
                d.bg(theme::selection())
                    .font_weight(theme::FW_STRONG)
                    .text_color(theme::text())
            })
            .when(!on, |d| {
                d.text_color(theme::text_muted())
                    .hover(|s| s.bg(theme::wash()).text_color(theme::text()))
            })
            .child(label)
            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                if let Some(page) = &mut this.settings_panel {
                    page.plugin_tab = target;
                    cx.notify();
                }
            }))
            .into_any_element()
    };
    let focused = page.plugin_search.focus_handle(cx).is_focused(window);
    div()
        .px(theme::s_16())
        .py(theme::s_12())
        .flex()
        .items_center()
        .gap(theme::s_8())
        .child(chip(
            "plugin-tab-builtin",
            t!("plugins.tab_builtin").into_owned().into(),
            PluginTab::Builtin,
            cx,
        ))
        .child(chip(
            "plugin-tab-installed",
            t!("plugins.tab_installed").into_owned().into(),
            PluginTab::Installed,
            cx,
        ))
        .child(chip(
            "plugin-tab-market",
            t!("plugins.tab_market").into_owned().into(),
            PluginTab::Market,
            cx,
        ))
        .child(div().flex_1())
        .child(
            div()
                .w(theme::scaled_px(180.))
                .h(theme::h_ctl())
                .px(theme::s_8())
                .flex()
                .items_center()
                .rounded(theme::r_8())
                .border_1()
                .when(focused, |d| {
                    d.bg(theme::surface()).border_color(theme::signal_line())
                })
                .when(!focused, |d| d.bg(theme::wash()).border_color(theme::line()))
                .child(page.plugin_search.clone()),
        )
        .child(row_button(
            SharedString::from("plugin-load-local"),
            t!("plugins.load_local").into_owned().into(),
            cx.listener(|this, _: &ClickEvent, window, cx| {
                this.browse(Browse::PluginPackage, window, cx);
            }),
        ))
        .children(s.plugin_dev_mode.then(|| {
            row_button(
                SharedString::from("plugin-load-dev-dir"),
                t!("plugins.load_dev_dir").into_owned().into(),
                cx.listener(|this, _: &ClickEvent, window, cx| {
                    this.browse(Browse::PluginDevDir, window, cx);
                }),
            )
        }))
        .child(row_button(
            SharedString::from("plugin-manage-sources"),
            t!("plugins.manage_sources").into_owned().into(),
            cx.listener(|this, _: &ClickEvent, window, cx| this.open_plugin_sources(window, cx)),
        ))
        .into_any_element()
}

/// 老用户迁移提示覆盖的两项内置功能：旧开关 key 与对应官方云端插件 ID。
const MIGRATION_TARGETS: [(&str, &str); 2] = [
    ("compress_excel", "official.compress-excel"),
    ("convert_image", "official.convert-image"),
];

/// 需要推荐安装的官方插件 ID：提示条未关闭、旧内置开关未禁用且对应官方插件尚未安装。
pub(super) fn migration_recommendations(
    settings: &Settings,
    installed_ids: &[&str],
) -> Vec<&'static str> {
    if settings.plugin_migration_dismissed {
        return Vec::new();
    }
    MIGRATION_TARGETS
        .iter()
        .filter(|(legacy, official)| {
            let legacy_on = !settings
                .plugins_disabled
                .iter()
                .any(|key| key.as_str() == *legacy);
            legacy_on && !installed_ids.contains(official)
        })
        .map(|(_, official)| *official)
        .collect()
}

/// 设置 › 插件顶部的非侵入式迁移提示条：一键安装、离线导入入口与不再提示。
fn migration_banner(missing: &[&'static str], cx: &mut Context<Workspace>) -> AnyElement {
    let mut descriptions = div().flex().flex_col().gap(theme::s_2());
    for id in missing {
        let (selector, text) = match *id {
            "official.compress-excel" => (
                "plugin-migration-desc-compress",
                t!("plugins.migration_compress").into_owned(),
            ),
            _ => (
                "plugin-migration-desc-convert",
                t!("plugins.migration_convert").into_owned(),
            ),
        };
        descriptions = descriptions.child(
            div()
                .id(selector)
                .debug_selector(move || selector.to_owned())
                .text_size(theme::fs_12())
                .text_color(theme::text_subtle())
                .child(text),
        );
    }
    div()
        .id("plugin-migration-banner")
        .debug_selector(|| "plugin-migration-banner".to_owned())
        .mx(theme::s_16())
        .my(theme::s_8())
        .p(theme::s_12())
        .rounded(theme::r_8())
        .border_1()
        .border_color(theme::line())
        .bg(theme::wash())
        .flex()
        .flex_col()
        .gap(theme::s_8())
        .child(
            div()
                .text_size(theme::fs_12())
                .font_weight(theme::FW_STRONG)
                .text_color(theme::text())
                .child(t!("plugins.migration_title").into_owned()),
        )
        .child(descriptions)
        .child(
            div()
                .text_size(theme::fs_11())
                .text_color(theme::text_subtle())
                .child(t!("plugins.migration_offline").into_owned()),
        )
        .child(
            div()
                .flex()
                .items_center()
                .gap(theme::s_8())
                .child(row_button(
                    SharedString::from("plugin-migration-install"),
                    t!("plugins.migration_install").into_owned().into(),
                    cx.listener(|this, _: &ClickEvent, window, cx| {
                        this.start_migration_install(window, cx);
                    }),
                ))
                .child(row_button(
                    SharedString::from("plugin-migration-import"),
                    t!("plugins.migration_import").into_owned().into(),
                    cx.listener(|this, _: &ClickEvent, window, cx| {
                        this.browse(Browse::PluginPackage, window, cx);
                    }),
                ))
                .child(row_button(
                    SharedString::from("plugin-migration-dismiss"),
                    t!("plugins.migration_dismiss").into_owned().into(),
                    cx.listener(|this, _: &ClickEvent, _, cx| {
                        this.dismiss_plugin_migration(cx);
                    }),
                )),
        )
        .into_any_element()
}

/// The built-in switches (`plugin-<key>` selectors keep the existing Settings tests working),
/// plus the developer-mode switch that unlocks mounting local plugin folders.
fn builtin_rows(s: &Settings, query: &str) -> Vec<AnyElement> {
    let mut rows: Vec<AnyElement> = plugins::PLUGINS
        .iter()
        .filter(|plugin| {
            query.is_empty()
                || t!(plugin.name).to_lowercase().contains(query)
                || t!(plugin.desc).to_lowercase().contains(query)
        })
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
    if query.is_empty()
        || t!("plugins.dev_mode").to_lowercase().contains(query)
        || t!("plugins.dev_mode_desc").to_lowercase().contains(query)
    {
        rows.push(card(
            crate::assets::Icon::Terminal,
            t!("plugins.dev_mode"),
            Some(t!("plugins.dev_mode_desc")),
            switch("plugin-dev-mode", s.plugin_dev_mode, |st| {
                st.plugin_dev_mode = !st.plugin_dev_mode;
            }),
        ));
    }
    if query.is_empty()
        || t!("plugins.search_enabled").to_lowercase().contains(query)
        || t!("plugins.search_enabled_desc").to_lowercase().contains(query)
    {
        rows.push(card(
            crate::assets::Icon::Search,
            t!("plugins.search_enabled"),
            Some(t!("plugins.search_enabled_desc")),
            switch("plugin-search-enabled", s.plugin_search_enabled, |st| {
                st.plugin_search_enabled = !st.plugin_search_enabled;
            }),
        ));
    }
    if rows.is_empty() {
        vec![hint_row(t!("plugins.no_match").to_string())]
    } else {
        rows
    }
}

/// 已安装列表。
fn installed_rows(
    installed: &[InstalledPlugin],
    query: &str,
    service: Option<&PluginService>,
    cx: &mut Context<Workspace>,
) -> Vec<AnyElement> {
    if installed.is_empty() {
        return vec![hint_row(t!("plugins.installed_empty").to_string())];
    }
    let rows: Vec<AnyElement> = installed
        .iter()
        .filter(|p| matches_query(&p.name, &p.id, &p.description, query))
        .map(|p| installed_row(p, service, cx))
        .collect();
    if rows.is_empty() {
        vec![hint_row(t!("plugins.no_match").to_string())]
    } else {
        rows
    }
}

fn installed_row(
    p: &InstalledPlugin,
    service: Option<&PluginService>,
    cx: &mut Context<Workspace>,
) -> AnyElement {
    let origin = origin_of(p.source);
    let desc = div()
        .flex()
        .items_center()
        .gap(theme::s_6())
        .child(div().child(p.id.clone()))
        .child(origin_badge(origin))
        .when(p.dev_dir.is_some(), |d| d.child(tag_badge(
            t!("plugins.dev_badge").into_owned().into(),
            false,
        )))
        .into_any_element();
    let title = SharedString::from(
        t!(
            "plugins.item_title",
            name = p.name.clone(),
            version = p.version.clone()
        )
        .into_owned(),
    );
    let mut controls: Vec<AnyElement> = Vec::new();
    if let Some(progress) = service.and_then(|svc| svc.progress(&p.id)) {
        controls.push(progress_view(&p.id, progress, cx));
    } else {
        let id = p.id.clone();
        let enabled = p.enabled;
        controls.push(row_button(
            SharedString::from(format!("plugin-toggle-{}", p.id)),
            if enabled {
                t!("plugins.disable").into_owned().into()
            } else {
                t!("plugins.enable").into_owned().into()
            },
            cx.listener(move |_, _: &ClickEvent, _, cx| {
                if let Some(service) = PluginService::global(cx)
                    && let Err(err) = service.set_enabled(&id, !enabled)
                {
                    log::warn!("toggling plugin {id}: {err}");
                }
                crate::commands::refresh(cx);
                crate::plugin_theme::sync(cx);
                cx.notify();
            }),
        ));
        if p.previous_version.is_some() {
            let id = p.id.clone();
            controls.push(row_button(
                SharedString::from(format!("plugin-rollback-{}", p.id)),
                t!("plugins.rollback").into_owned().into(),
                cx.listener(move |this, _: &ClickEvent, _, cx| {
                    this.rollback_plugin(id.clone(), cx);
                }),
            ));
        }
        let id = p.id.clone();
        let name = p.name.clone();
        controls.push(row_button(
            SharedString::from(format!("plugin-uninstall-{}", p.id)),
            t!("plugins.uninstall").into_owned().into(),
            cx.listener(move |this, _: &ClickEvent, window, cx| {
                this.open_plugin_uninstall(id.clone(), name.clone(), window, cx);
            }),
        ));
    }
    let fault = p.fault.as_ref().map(|error| {
        div()
            .text_size(theme::fs_12())
            .text_color(theme::danger())
            .child(t!("plugins.fault", error = error.clone()).into_owned())
            .into_any_element()
    });
    let desc_col = div()
        .flex()
        .flex_col()
        .gap(theme::s_2())
        .child(desc)
        .children(fault)
        .into_any_element();
    row(
        crate::assets::Icon::Zip,
        title,
        Some(desc_col),
        div().flex().items_center().gap(theme::s_6()).children(controls).into_any_element(),
    )
}

/// 市场列表。
fn market_rows(
    market: &[MarketEntry],
    installed: &[InstalledPlugin],
    query: &str,
    service: Option<&PluginService>,
    cx: &mut Context<Workspace>,
) -> Vec<AnyElement> {
    let mut rows: Vec<AnyElement> = Vec::new();
    rows.push(row(
        crate::assets::Icon::Refresh,
        t!("plugins.refresh_title").into_owned().into(),
        Some(
            div()
                .text_size(theme::fs_12())
                .text_color(theme::text_subtle())
                .child(t!("plugins.refresh_desc").into_owned())
                .into_any_element(),
        ),
        row_button(
            SharedString::from("plugin-refresh"),
            t!("plugins.refresh").into_owned().into(),
            cx.listener(|this, _: &ClickEvent, _, cx| this.refresh_plugin_market(cx)),
        ),
    ));
    if let Some(service) = service {
        for error in service.market_errors() {
            rows.push(
                div()
                    .px(theme::s_16())
                    .py(theme::s_8())
                    .text_size(theme::fs_12())
                    .text_color(theme::danger())
                    .child(error)
                    .into_any_element(),
            );
        }
    }
    if market.is_empty() {
        rows.push(hint_row(t!("plugins.market_empty").to_string()));
        return rows;
    }
    let entries: Vec<AnyElement> = market
        .iter()
        .filter(|entry| {
            matches_query(
                &entry.plugin.name,
                &entry.plugin.id,
                &entry.plugin.description,
                query,
            )
        })
        .filter_map(|entry| market_row(entry, installed, service, cx))
        .collect();
    if entries.is_empty() {
        rows.push(hint_row(t!("plugins.no_match").to_string()));
    } else {
        rows.extend(entries);
    }
    rows
}

fn market_row(
    entry: &MarketEntry,
    installed: &[InstalledPlugin],
    service: Option<&PluginService>,
    cx: &mut Context<Workspace>,
) -> Option<AnyElement> {
    let plugin = &entry.plugin;
    let recommended = plugin.recommend(HOST_API)?.clone();
    let current = installed.iter().find(|p| p.id == plugin.id);
    let title = SharedString::from(
        t!(
            "plugins.item_title",
            name = plugin.name,
            version = recommended.version
        )
        .into_owned(),
    );
    let desc = div()
        .flex()
        .flex_col()
        .gap(theme::s_2())
        .child(
            div()
                .text_size(theme::fs_12())
                .text_color(theme::text_subtle())
                .child(plugin.description.clone()),
        )
        .child(
            div()
                .flex()
                .items_center()
                .gap(theme::s_6())
                .text_size(theme::fs_12())
                .text_color(theme::text_subtle())
                .child(plugin.id.clone())
                .child(origin_badge(origin_of(entry.source.source)))
                .when_some(current, |d, p| {
                    d.child(format!("· {}", t!("plugins.installed_version", version = p.version.clone())))
                }),
        )
        .into_any_element();
    let control = if let Some(progress) = service.and_then(|svc| svc.progress(&plugin.id)) {
        progress_view(&plugin.id, progress, cx)
    } else {
        let label: SharedString = match current {
            None => t!("plugins.install").into_owned().into(),
            Some(p) if p.version == recommended.version => {
                t!("plugins.reinstall").into_owned().into()
            }
            Some(_) => t!("plugins.update_to", version = recommended.version)
                .into_owned()
                .into(),
        };
        let entry = entry.clone();
        let version = recommended;
        row_button(
            SharedString::from(format!("plugin-install-{}", plugin.id)),
            label,
            cx.listener(move |this, _: &ClickEvent, window, cx| {
                this.start_market_install(entry.clone(), version.clone(), window, cx);
            }),
        )
    };
    Some(row(
        crate::assets::Icon::Cloud,
        title,
        Some(desc),
        control,
    ))
}

impl Workspace {
    /// 刷新市场：后台拉取所有启用源的索引，失败时保留错误提示并重绘。
    fn refresh_plugin_market(&mut self, cx: &mut Context<Self>) {
        let Some(service) = PluginService::global(cx) else {
            self.set_plugin_notice(Some(t!("plugins.service_unavailable").to_string()), cx);
            return;
        };
        let settings = crate::settings::SettingsStore::global(cx)
            .read(cx)
            .settings
            .clone();
        let sources = PluginService::sources(&settings);
        self.set_plugin_notice(None, cx);
        let worker = service;
        cx.spawn(async move |this, cx| {
            cx.background_spawn(async move { worker.refresh_market_blocking(&sources) })
                .await;
            let _ = this.update(cx, |_, cx| cx.notify());
        })
        .detach();
    }

    /// 开始一次市场安装：后台下载 → 验签 → 解压，随后弹权限确认或静默更新。
    fn start_market_install(
        &mut self,
        entry: MarketEntry,
        version: RegistryVersion,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(service) = PluginService::global(cx) else {
            self.set_plugin_notice(Some(t!("plugins.service_unavailable").to_string()), cx);
            return;
        };
        self.set_plugin_notice(None, cx);
        let id = entry.plugin.id.clone();
        let first = !service.installed().iter().any(|p| p.id == id);
        let worker = service;
        let source = entry.source;
        let download_id = id;
        cx.spawn_in(window, async move |this, cx| {
            let prepared = cx
                .background_spawn(async move {
                    worker.prepare_install_blocking(&download_id, &version, &source)
                })
                .await;
            let _ = this.update_in(cx, |this, window, cx| match prepared {
                Ok(prepared) => this.handle_prepared_install(prepared, first, window, cx),
                Err(err) => this.set_plugin_notice(
                    Some(t!("plugins.install_failed", error = err.to_string()).to_string()),
                    cx,
                ),
            });
        })
        .detach();
    }

    /// 迁移提示条「一键安装」：把尚未安装的官方插件按市场条目排入队列，逐个下载并走既有确认流程。
    fn start_migration_install(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(service) = PluginService::global(cx) else {
            self.set_plugin_notice(Some(t!("plugins.service_unavailable").to_string()), cx);
            return;
        };
        let settings = crate::settings::SettingsStore::global(cx)
            .read(cx)
            .settings
            .clone();
        let installed = service.installed();
        let installed_ids: Vec<&str> = installed.iter().map(|p| p.id.as_str()).collect();
        let missing = migration_recommendations(&settings, &installed_ids);
        let market = service.market();
        let queue: Vec<(MarketEntry, RegistryVersion)> = missing
            .iter()
            .filter_map(|id| {
                let entry = market.iter().find(|e| e.plugin.id == *id)?;
                let version = entry.plugin.recommend(HOST_API)?.clone();
                Some((entry.clone(), version))
            })
            .collect();
        if queue.is_empty() {
            self.set_plugin_notice(Some(t!("plugins.migration_offline").into_owned()), cx);
            return;
        }
        if let Some(page) = self.settings_panel.as_mut() {
            page.plugin_migration_queue = queue;
        }
        self.set_plugin_notice(None, cx);
        self.install_next_migration(window, cx);
    }

    /// 安装迁移队列中的下一个官方插件；队列为空时什么都不做。
    pub(super) fn install_next_migration(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let next = self.settings_panel.as_mut().and_then(|page| {
            if page.plugin_migration_queue.is_empty() {
                None
            } else {
                Some(page.plugin_migration_queue.remove(0))
            }
        });
        let Some((entry, version)) = next else {
            return;
        };
        let Some(service) = PluginService::global(cx) else {
            self.set_plugin_notice(Some(t!("plugins.service_unavailable").to_string()), cx);
            return;
        };
        let id = entry.plugin.id.clone();
        let first = !service.installed().iter().any(|p| p.id == id);
        let worker = service;
        let source = entry.source;
        let download_id = id;
        cx.spawn_in(window, async move |this, cx| {
            let prepared = cx
                .background_spawn(async move {
                    worker.prepare_install_blocking(&download_id, &version, &source)
                })
                .await;
            let _ = this.update_in(cx, |this, window, cx| match prepared {
                Ok(prepared) => this.handle_prepared_install(prepared, first, window, cx),
                Err(err) => {
                    log::warn!("migration plugin install failed: {err}");
                    if let Some(page) = this.settings_panel.as_mut() {
                        page.plugin_migration_queue.clear();
                    }
                    this.set_plugin_notice(
                        Some(t!("plugins.migration_offline").into_owned()),
                        cx,
                    );
                }
            });
        })
        .detach();
    }

    /// 迁移提示条「不再提示」：持久化设置并隐藏提示条。
    fn dismiss_plugin_migration(&mut self, cx: &mut Context<Self>) {
        crate::settings::SettingsStore::global(cx).update(cx, |s, cx| {
            s.update(|st| st.plugin_migration_dismissed = true, cx);
        });
        self.set_plugin_notice(None, cx);
        cx.notify();
    }
}

/// 搜索过滤：名称 / ID / 简介任一包含查询（空查询保留全部）。
fn matches_query(name: &str, id: &str, description: &str, query: &str) -> bool {
    query.is_empty()
        || name.to_lowercase().contains(query)
        || id.to_lowercase().contains(query)
        || description.to_lowercase().contains(query)
}

/// 提示行（空列表 / 无匹配）。
fn hint_row(text: String) -> AnyElement {
    div()
        .min_h(card_min_h())
        .px(theme::s_16())
        .py(theme::s_12())
        .flex()
        .items_center()
        .text_size(theme::fs_12())
        .text_color(theme::text_subtle())
        .child(text)
        .into_any_element()
}

/// 来源徽标：官方签名 / 第三方源 / 未签名本地插件。
fn origin_badge(origin: InstalledOrigin) -> AnyElement {
    let (text, warn) = match origin {
        InstalledOrigin::Official => (t!("plugins.origin_official").into_owned(), false),
        InstalledOrigin::ThirdParty => (t!("plugins.origin_third_party").into_owned(), false),
        InstalledOrigin::Local => (t!("plugins.origin_local").into_owned(), true),
    };
    tag_badge(SharedString::from(text), warn)
}

fn tag_badge(label: SharedString, warn: bool) -> AnyElement {
    div()
        .px(theme::s_6())
        .py(theme::s_2())
        .rounded(theme::r_8())
        .border_1()
        .border_color(if warn {
            theme::danger()
        } else {
            theme::line_strong()
        })
        .text_size(theme::fs_11())
        .text_color(if warn {
            theme::danger()
        } else {
            theme::text_muted()
        })
        .child(label)
        .into_any_element()
}

/// 下载进度文字 + 取消按钮。
fn progress_view(
    id: &str,
    progress: PluginProgress,
    cx: &mut Context<Workspace>,
) -> AnyElement {
    let label = match progress.percent() {
        Some(percent) => t!("plugins.downloading", percent = percent).into_owned(),
        None => t!("plugins.downloading_unknown").into_owned(),
    };
    let plugin_id = id.to_owned();
    div()
        .flex()
        .items_center()
        .gap(theme::s_8())
        .child(
            div()
                .text_size(theme::fs_12())
                .text_color(theme::text_muted())
                .child(label),
        )
        .child(row_button(
            SharedString::from(format!("plugin-cancel-{id}")),
            t!("plugins.cancel_download").into_owned().into(),
            cx.listener(move |_, _: &ClickEvent, _, cx| {
                if let Some(service) = PluginService::global(cx) {
                    service.cancel(&plugin_id);
                }
                cx.notify();
            }),
        ))
        .into_any_element()
}

/// 行内小按钮：描边、紧凑，ID 唯一（按插件 ID 生成）。
fn row_button(
    id: SharedString,
    label: SharedString,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> AnyElement {
    div()
        .id(id.clone())
        .debug_selector(move || id.to_string())
        .a11y_button(label.clone())
        .key_stop()
        .h(theme::h_ctl_sm())
        .px(theme::s_12())
        .flex()
        .items_center()
        .rounded(theme::r_8())
        .border_1()
        .border_color(theme::line_strong())
        .cursor_pointer()
        .text_size(theme::fs_12())
        .hover(|s| s.bg(theme::wash()))
        .child(label)
        .on_click(on_click)
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 迁移推荐：默认推荐两项；已关闭的旧开关与已安装的官方插件不再推荐；提示条关闭后全部为空。
    #[test]
    fn migration_recommendations_respect_dismissal_switches_and_installed() {
        let defaults = Settings::default();
        assert_eq!(
            migration_recommendations(&defaults, &[]),
            vec!["official.compress-excel", "official.convert-image"]
        );

        let mut disabled = defaults.clone();
        disabled.plugins_disabled = vec!["compress_excel".to_owned(), "future_plugin".to_owned()];
        assert_eq!(
            migration_recommendations(&disabled, &[]),
            vec!["official.convert-image"]
        );

        assert_eq!(
            migration_recommendations(&defaults, &["official.compress-excel"]),
            vec!["official.convert-image"]
        );
        assert_eq!(
            migration_recommendations(&defaults, &["official.convert-image"]),
            vec!["official.compress-excel"]
        );
        assert!(
            migration_recommendations(
                &defaults,
                &["official.compress-excel", "official.convert-image"]
            )
            .is_empty()
        );

        let mut dismissed = defaults;
        dismissed.plugin_migration_dismissed = true;
        assert!(migration_recommendations(&dismissed, &[]).is_empty());
    }
}
