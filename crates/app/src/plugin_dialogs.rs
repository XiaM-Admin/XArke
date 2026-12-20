//! Settings › Plugins 的模态对话框：安装/更新权限确认、卸载确认与自定义分发源管理。
//!
//! 对话框状态挂在 `SettingsPage::plugin_dialog` 上（与 `UninstallAsk` 同构），以 veil +
//! 面板覆盖在设置页纸面上；Esc 关闭（`CancelPluginDialog`，上下文 `PluginDialog`）。
//! 暂存的插件包在确认或取消前一直保留：取消时随 `StagedPackage::drop` 清理临时目录。

use gpui::{
    AnimationExt as _, AnyElement, App, ClickEvent, Context, Entity, FocusHandle, Focusable as _,
    KeyBinding, SharedString, Window, actions, div, prelude::*,
};
use rust_i18n::t;

use super::Workspace;
use super::settings_panel::set;
use crate::a11y::A11yExt as _;
use crate::keynav::KeyStop as _;
use crate::plugins::{PluginService, PreparedInstall};
use crate::settings::{PluginSourceConfig, SettingsStore};
use crate::text_input::TextInput;
use crate::theme::{self, UiFont as _};
use arke_plugins::{PluginSource, StagedPackage, permission_names};

actions!(workspace, [CancelPluginDialog]);

const CONTEXT: &str = "PluginDialog";

pub(super) fn bind_keys(cx: &mut App) {
    cx.bind_keys([KeyBinding::new("escape", CancelPluginDialog, Some(CONTEXT))]);
}

/// 安装/更新前的权限确认：首次安装展示全部权限，更新只展示新增权限。
pub(super) struct ConsentAsk {
    pub(super) name: String,
    pub(super) version: String,
    pub(super) first_install: bool,
    pub(super) permissions: Vec<String>,
    pub(super) source: PluginSource,
    pub(super) source_url: String,
    staged: Option<StagedPackage>,
    focus: FocusHandle,
    error: Option<String>,
}

/// 卸载确认：可选择保留或清除插件私有数据。
pub(super) struct UninstallPluginAsk {
    pub(super) id: String,
    pub(super) name: String,
    pub(super) keep_data: bool,
    focus: FocusHandle,
    error: Option<String>,
}

/// 自定义源管理：已有源列表 + 新增表单（名称、HTTPS 索引地址、可选 minisign 公钥）。
pub(super) struct SourcesAsk {
    focus: FocusHandle,
    name: Entity<TextInput>,
    url: Entity<TextInput>,
    key: Entity<TextInput>,
    error: Option<String>,
}

/// 当前打开的插件对话框。
pub(super) enum PluginDialog {
    Consent(Box<ConsentAsk>),
    Uninstall(Box<UninstallPluginAsk>),
    Sources(Box<SourcesAsk>),
}

impl Workspace {
    /// 设置页当前打开的插件对话框。
    fn plugin_dialog_mut(&mut self) -> Option<&mut PluginDialog> {
        self.settings_panel.as_mut()?.plugin_dialog.as_mut()
    }

    /// 在插件页上方显示一条提示（安装/导入/刷新失败等）。
    pub(super) fn set_plugin_notice(&mut self, notice: Option<String>, cx: &mut Context<Self>) {
        if let Some(page) = self.settings_panel.as_mut() {
            page.plugin_notice = notice;
        }
        cx.notify();
    }

    /// 下载/验签/解压完成后进入确认流程：首次安装或新增权限 → 弹窗确认；否则静默更新。
    pub(super) fn handle_prepared_install(
        &mut self,
        prepared: PreparedInstall,
        first_install: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !first_install && prepared.new_permissions.is_empty() {
            let Some(service) = PluginService::global(cx) else {
                return;
            };
            match service.finish_install(prepared) {
                Ok(installed) => {
                    log::info!("updated plugin {} to {}", installed.id, installed.version);
                    self.set_plugin_notice(None, cx);
                    crate::commands::refresh(cx);
                    crate::plugin_theme::sync(cx);
                    self.install_next_migration(window, cx);
                }
                Err(err) => {
                    log::warn!("updating a plugin: {err}");
                    self.set_plugin_notice(
                        Some(t!("plugins.install_failed", error = err.to_string()).to_string()),
                        cx,
                    );
                }
            }
            return;
        }
        let permissions = if first_install {
            permission_names(&prepared.staged.manifest.permissions)
        } else {
            prepared.new_permissions.clone()
        };
        let name = prepared.staged.manifest.plugin.name.clone();
        let version = prepared.staged.version.clone();
        let focus = cx.focus_handle();
        window.focus(&focus, cx);
        if let Some(page) = self.settings_panel.as_mut() {
            page.plugin_notice = None;
            page.plugin_dialog = Some(PluginDialog::Consent(Box::new(ConsentAsk {
                name,
                version,
                first_install,
                permissions,
                source: prepared.source,
                source_url: prepared.source_url,
                staged: Some(prepared.staged),
                focus,
                error: None,
            })));
        }
        cx.notify();
    }

    /// 本地 `.xarke-plugin` 被选中后：后台解压并在通过校验后进入权限确认。
    pub(super) fn import_plugin_package(
        &mut self,
        path: std::path::PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(service) = PluginService::global(cx) else {
            self.set_plugin_notice(
                Some(t!("plugins.service_unavailable").to_string()),
                cx,
            );
            return;
        };
        self.set_plugin_notice(None, cx);
        cx.spawn_in(window, async move |this, cx| {
            let worker = service.clone();
            let prepared = cx
                .background_spawn(async move { worker.prepare_local_zip_blocking(&path) })
                .await;
            let _ = this.update_in(cx, |this, window, cx| match prepared {
                Ok(prepared) => {
                    let first = PluginService::global(cx).is_none_or(|svc| {
                        !svc.installed()
                            .iter()
                            .any(|p| p.id == prepared.staged.id)
                    });
                    this.handle_prepared_install(prepared, first, window, cx);
                }
                Err(err) => this.set_plugin_notice(
                    Some(t!("plugins.install_failed", error = err.to_string()).to_string()),
                    cx,
                ),
            });
        })
        .detach();
    }

    /// 本地开发目录被选中后：后台校验清单并登记为「未签名本地插件」。
    pub(super) fn import_plugin_dev_dir(
        &mut self,
        dir: std::path::PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(service) = PluginService::global(cx) else {
            self.set_plugin_notice(Some(t!("plugins.service_unavailable").to_string()), cx);
            return;
        };
        self.set_plugin_notice(None, cx);
        cx.spawn_in(window, async move |this, cx| {
            let worker = service.clone();
            let result = cx
                .background_spawn(async move { worker.register_dev_dir_blocking(&dir) })
                .await;
            let _ = this.update_in(cx, |this, _window, cx| match result {
                Ok(installed) => {
                    log::info!(
                        "mounted dev plugin {} at {}",
                        installed.id,
                        installed.version
                    );
                    this.set_plugin_notice(None, cx);
                    crate::commands::refresh(cx);
                    crate::plugin_theme::sync(cx);
                }
                Err(err) => this.set_plugin_notice(
                    Some(t!("plugins.dev_dir_failed", error = err.to_string()).to_string()),
                    cx,
                ),
            });
        })
        .detach();
    }

    /// 确认安装：把暂存包事务性落盘并关闭对话框。
    fn confirm_plugin_consent(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(page) = self.settings_panel.as_mut() else {
            return;
        };
        let Some(PluginDialog::Consent(ask)) = page.plugin_dialog.as_mut() else {
            return;
        };
        let Some(staged) = ask.staged.take() else {
            return;
        };
        let prepared = PreparedInstall {
            staged,
            new_permissions: ask.permissions.clone(),
            source: ask.source,
            source_url: ask.source_url.clone(),
        };
        let Some(service) = PluginService::global(cx) else {
            return;
        };
        let mut installed_ok = false;
        match service.finish_install(prepared) {
            Ok(installed) => {
                log::info!(
                    "installed plugin {} {}",
                    installed.id,
                    installed.version
                );
                page.plugin_dialog = None;
                let focus = page.focus.clone();
                window.focus(&focus, cx);
                installed_ok = true;
            }
            Err(err) => {
                ask.error =
                    Some(t!("plugins.install_failed", error = err.to_string()).to_string());
            }
        }
        cx.notify();
        if installed_ok {
            crate::commands::refresh(cx);
            crate::plugin_theme::sync(cx);
            self.install_next_migration(window, cx);
        }
    }

    /// 打开卸载确认。
    pub(super) fn open_plugin_uninstall(
        &mut self,
        id: String,
        name: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let focus = cx.focus_handle();
        window.focus(&focus, cx);
        if let Some(page) = self.settings_panel.as_mut() {
            page.plugin_dialog = Some(PluginDialog::Uninstall(Box::new(UninstallPluginAsk {
                id,
                name,
                keep_data: true,
                focus,
                error: None,
            })));
        }
        cx.notify();
    }

    fn toggle_plugin_keep_data(&mut self, cx: &mut Context<Self>) {
        if let Some(PluginDialog::Uninstall(ask)) = self.plugin_dialog_mut() {
            ask.keep_data = !ask.keep_data;
            cx.notify();
        }
    }

    /// 确认卸载并关闭对话框。
    fn confirm_plugin_uninstall(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(PluginDialog::Uninstall(ask)) = self.plugin_dialog_mut() else {
            return;
        };
        let id = ask.id.clone();
        let keep_data = ask.keep_data;
        let Some(service) = PluginService::global(cx) else {
            return;
        };
        match service.uninstall_blocking(&id, keep_data) {
            Ok(()) => {
                log::info!("uninstalled plugin {id}");
                crate::commands::refresh(cx);
                crate::plugin_theme::sync(cx);
                self.close_plugin_dialog(window, cx);
            }
            Err(err) => {
                if let Some(PluginDialog::Uninstall(ask)) = self.plugin_dialog_mut() {
                    ask.error =
                        Some(t!("plugins.uninstall_failed", error = err.to_string()).to_string());
                }
                cx.notify();
            }
        }
    }

    /// 回滚已安装插件到上一版本（失败写插件页提示）。
    pub(super) fn rollback_plugin(&mut self, id: String, cx: &mut Context<Self>) {
        let Some(service) = PluginService::global(cx) else {
            return;
        };
        match service.rollback_blocking(&id) {
            Ok(installed) => {
                log::info!("rolled plugin {} back to {}", installed.id, installed.version);
                crate::commands::refresh(cx);
                crate::plugin_theme::sync(cx);
                self.set_plugin_notice(None, cx);
            }
            Err(err) => self.set_plugin_notice(
                Some(t!("plugins.rollback_failed", error = err.to_string()).to_string()),
                cx,
            ),
        }
    }

    /// 打开自定义源管理对话框。
    pub(super) fn open_plugin_sources(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let focus = cx.focus_handle();
        window.focus(&focus, cx);
        let name = cx.new(|cx| {
            TextInput::new(t!("plugins.source_name_placeholder").to_string(), cx).key_stop()
        });
        let url = cx.new(|cx| {
            TextInput::new(t!("plugins.source_url_placeholder").to_string(), cx).key_stop()
        });
        let key = cx.new(|cx| {
            TextInput::new(t!("plugins.source_key_placeholder").to_string(), cx).key_stop()
        });
        if let Some(page) = self.settings_panel.as_mut() {
            page.plugin_dialog = Some(PluginDialog::Sources(Box::new(SourcesAsk {
                focus,
                name,
                url,
                key,
                error: None,
            })));
        }
        cx.notify();
    }

    /// 校验表单并把新的自定义源加入设置。
    fn add_plugin_source(&mut self, cx: &mut Context<Self>) {
        let Some(PluginDialog::Sources(ask)) = self.plugin_dialog_mut() else {
            return;
        };
        let name = ask.name.read(cx).text().trim().to_owned();
        let url = ask.url.read(cx).text().trim().trim_end_matches('/').to_owned();
        let key = ask.key.read(cx).text().trim().to_owned();
        let error = if name.is_empty() {
            Some(t!("plugins.source_err_name").to_string())
        } else if !url.starts_with("https://") || url.len() <= "https://".len() {
            Some(t!("plugins.source_err_url").to_string())
        } else if !key.is_empty() && minisign_verify::PublicKey::from_base64(&key).is_err() {
            Some(t!("plugins.source_err_key").to_string())
        } else {
            None
        };
        if let Some(error) = error {
            ask.error = Some(error);
            cx.notify();
            return;
        }
        let config = PluginSourceConfig {
            name,
            base_url: url,
            public_keys: if key.is_empty() { Vec::new() } else { vec![key] },
            enabled: true,
        };
        set(cx, |st| st.plugin_sources.push(config));
        ask.error = None;
        ask.name.update(cx, |input, cx| input.set_text("", cx));
        ask.url.update(cx, |input, cx| input.set_text("", cx));
        ask.key.update(cx, |input, cx| input.set_text("", cx));
        cx.notify();
    }

    fn toggle_plugin_source(index: usize, cx: &mut Context<Self>) {
        set(cx, |st| {
            if let Some(source) = st.plugin_sources.get_mut(index) {
                source.enabled = !source.enabled;
            }
        });
        cx.notify();
    }

    fn remove_plugin_source(index: usize, cx: &mut Context<Self>) {
        set(cx, |st| {
            if index < st.plugin_sources.len() {
                st.plugin_sources.remove(index);
            }
        });
        cx.notify();
    }

    fn cancel_plugin_dialog(
        &mut self,
        _: &CancelPluginDialog,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.close_plugin_dialog(window, cx);
    }

    /// 关闭插件对话框并恢复设置页焦点（暂存包随对话框丢弃被清理）。
    pub(super) fn close_plugin_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(page) = self.settings_panel.as_mut() else {
            return;
        };
        if page.plugin_dialog.take().is_some() {
            let focus = page.focus.clone();
            window.focus(&focus, cx);
            cx.notify();
        }
    }

    /// 插件对话框覆盖层：安装/更新权限确认、卸载确认或源管理。
    pub(super) fn render_plugin_dialog(
        &self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let dialog = self.settings_panel.as_ref()?.plugin_dialog.as_ref()?;
        Some(match dialog {
            PluginDialog::Consent(ask) => render_consent(ask, cx),
            PluginDialog::Uninstall(ask) => render_uninstall(ask, cx),
            PluginDialog::Sources(ask) => render_sources(ask, window, cx),
        })
    }
}

/// 权限稳定名 → 本地化展示名（未知名称原样显示）。
fn permission_label(name: &str) -> SharedString {
    if let Some(host) = name.strip_prefix("net.hosts:") {
        return SharedString::from(t!("plugins.perm_net_host", host = host).into_owned());
    }
    let text = match name {
        "fs.read_selected" => t!("plugins.perm_fs_read_selected"),
        "fs.write_selected" => t!("plugins.perm_fs_write_selected"),
        "fs.create_sibling" => t!("plugins.perm_fs_create_sibling"),
        "fs.read_dir" => t!("plugins.perm_fs_read_dir"),
        "clipboard" => t!("plugins.perm_clipboard"),
        "notify" => t!("plugins.perm_notify"),
        "storage" => t!("plugins.perm_storage"),
        "high_memory" => t!("plugins.perm_high_memory"),
        _ => return SharedString::from(name.to_owned()),
    };
    SharedString::from(text.into_owned())
}

fn consent_source_label(ask: &ConsentAsk) -> SharedString {
    match ask.source {
        PluginSource::Official => {
            SharedString::from(t!("plugins.consent_source_official").into_owned())
        }
        PluginSource::ThirdParty => {
            if ask.source_url.is_empty() {
                SharedString::from(t!("plugins.consent_source_third_party").into_owned())
            } else {
                SharedString::from(format!(
                    "{} — {}",
                    t!("plugins.consent_source_third_party"),
                    ask.source_url
                ))
            }
        }
        PluginSource::Local => {
            SharedString::from(t!("plugins.consent_source_local").into_owned())
        }
    }
}

/// 对话框面板外壳：标题、焦点、Esc 关闭上下文。
fn dialog_shell(
    id: &'static str,
    title: SharedString,
    focus: &FocusHandle,
    cx: &mut Context<Workspace>,
) -> gpui::Stateful<gpui::Div> {
    div()
        .id(id)
        .debug_selector(move || id.to_owned())
        .a11y(gpui::Role::AlertDialog, title.clone())
        .key_context(CONTEXT)
        .track_focus(focus)
        .on_action(cx.listener(Workspace::cancel_plugin_dialog))
        .w(theme::scaled_px(520.))
        .max_w_full()
        .p(theme::s_20())
        .flex()
        .flex_col()
        .gap(theme::s_12())
        .rounded(theme::r_12())
        .bg(theme::overlay())
        .shadow(theme::elev_3())
        .ui_font()
        .text_size(theme::fs_13())
        .text_color(theme::text())
        .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .child(
            div()
                .text_size(theme::fs_15())
                .font_weight(theme::FW_STRONG)
                .child(title),
        )
}

/// 覆盖在设置页上的半透明幕布（点击即关闭）。
fn veil(id: &'static str, panel: gpui::Stateful<gpui::Div>, cx: &mut Context<Workspace>) -> AnyElement {
    div()
        .id(id)
        .absolute()
        .inset_0()
        .p(theme::s_16())
        .flex()
        .items_center()
        .justify_center()
        .bg(theme::veil())
        .occlude()
        .on_mouse_down(
            gpui::MouseButton::Left,
            cx.listener(|this, _, window, cx| this.close_plugin_dialog(window, cx)),
        )
        .child(panel)
        .with_animation(id, crate::motion::enter(), |el, t| {
            crate::motion::slide_in(el, t, 0., 0.)
        })
        .into_any_element()
}

/// 对话框按钮：主按钮填色（危险操作可指定 danger），次按钮描边。
fn dialog_button(
    id: &'static str,
    label: SharedString,
    primary: bool,
    danger: bool,
) -> gpui::Stateful<gpui::Div> {
    div()
        .id(id)
        .debug_selector(move || id.to_owned())
        .a11y_button(label.clone())
        .key_stop()
        .h(theme::h_ctl())
        .px(theme::s_16())
        .flex()
        .items_center()
        .rounded(theme::r_8())
        .cursor_pointer()
        .when(primary && danger, |d| {
            d.bg(theme::danger())
                .text_color(theme::on_signal())
                .hover(|s| s.opacity(0.9))
        })
        .when(primary && !danger, |d| {
            d.bg(theme::signal())
                .text_color(theme::on_signal())
                .hover(|s| s.opacity(0.9))
        })
        .when(!primary, |d| {
            d.border_1()
                .border_color(theme::line_strong())
                .hover(|s| s.bg(theme::wash()))
        })
        .child(label)
}

/// 错误提示行。
fn error_line(error: Option<&String>) -> Option<AnyElement> {
    error.map(|text| {
        div()
            .text_size(theme::fs_12())
            .text_color(theme::danger())
            .child(text.clone())
            .into_any_element()
    })
}

/// 权限确认对话框。
fn render_consent(ask: &ConsentAsk, cx: &mut Context<Workspace>) -> AnyElement {
    let items = if ask.permissions.is_empty() {
        vec![
            div()
                .text_color(theme::text_muted())
                .child(t!("plugins.perm_none").into_owned())
                .into_any_element(),
        ]
    } else {
        ask.permissions
            .iter()
            .map(|name| {
                div()
                    .flex()
                    .items_center()
                    .gap(theme::s_8())
                    .child(
                        div()
                            .flex_none()
                            .text_color(theme::text_subtle())
                            .child("•"),
                    )
                    .child(div().flex_1().min_w_0().child(permission_label(name)))
                    .into_any_element()
            })
            .collect()
    };
    let intro = if ask.first_install {
        t!("plugins.consent_first_install").into_owned()
    } else {
        t!("plugins.consent_update_note").into_owned()
    };
    let panel = dialog_shell(
        "plugin-consent-dialog",
        t!("plugins.consent_title").into_owned().into(),
        &ask.focus,
        cx,
    )
    .child(
        div()
            .text_size(theme::fs_15())
            .font_weight(theme::FW_STRONG)
            .child(
                t!(
                    "plugins.consent_heading",
                    name = ask.name.clone(),
                    version = ask.version.clone()
                )
                .into_owned(),
            ),
    )
    .child(
        div()
            .text_color(theme::text_muted())
            .child(consent_source_label(ask)),
    )
    .child(div().text_color(theme::text_muted()).child(intro))
    .child(div().flex().flex_col().gap(theme::s_6()).children(items))
    .children(error_line(ask.error.as_ref()))
    .child(
        div()
            .pt(theme::s_8())
            .flex()
            .justify_end()
            .gap(theme::s_8())
            .child(
                dialog_button(
                    "plugin-consent-cancel",
                    t!("confirm.cancel").into_owned().into(),
                    false,
                    false,
                )
                .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                    this.close_plugin_dialog(window, cx);
                })),
            )
            .child(
                dialog_button(
                    "plugin-consent-confirm",
                    t!("plugins.confirm_install").into_owned().into(),
                    true,
                    false,
                )
                .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                    this.confirm_plugin_consent(window, cx);
                })),
            ),
    );
    veil("plugin-consent-veil", panel, cx)
}

/// 卸载确认对话框。
fn render_uninstall(ask: &UninstallPluginAsk, cx: &mut Context<Workspace>) -> AnyElement {
    let workspace = cx.entity().downgrade();
    let panel = dialog_shell(
        "plugin-uninstall-dialog",
        t!("plugins.uninstall_title").into_owned().into(),
        &ask.focus,
        cx,
    )
    .child(
        div()
            .text_color(theme::text_muted())
            .child(t!("plugins.uninstall_intro", name = ask.name.clone()).into_owned()),
    )
    .child(super::report_page::check_row(
        "plugin-uninstall-keep",
        t!("plugins.uninstall_keep_data"),
        ask.keep_data,
        move |cx| {
            let _ = workspace.update(cx, Workspace::toggle_plugin_keep_data);
        },
    ))
    .children(error_line(ask.error.as_ref()))
    .child(
        div()
            .pt(theme::s_8())
            .flex()
            .justify_end()
            .gap(theme::s_8())
            .child(
                dialog_button(
                    "plugin-uninstall-cancel",
                    t!("confirm.cancel").into_owned().into(),
                    false,
                    false,
                )
                .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                    this.close_plugin_dialog(window, cx);
                })),
            )
            .child(
                dialog_button(
                    "plugin-uninstall-confirm",
                    t!("plugins.confirm_uninstall").into_owned().into(),
                    true,
                    true,
                )
                .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                    this.confirm_plugin_uninstall(window, cx);
                })),
            ),
    );
    veil("plugin-uninstall-veil", panel, cx)
}

/// 文本输入外框（聚焦时用信号色描边）。
fn field_wrap(input: &Entity<TextInput>, focused: bool) -> AnyElement {
    div()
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
        .child(input.clone())
        .into_any_element()
}

/// 源列表里的小按钮（描边）。
fn small_button(
    id: String,
    label: SharedString,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> AnyElement {
    let debug_id = id.clone();
    div()
        .id(SharedString::from(id))
        .debug_selector(move || debug_id)
        .a11y_button(label.clone())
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

/// 自定义源管理对话框。
#[allow(
    clippy::too_many_lines,
    reason = "the dialog reads top to bottom: source list, add form, notes, buttons"
)]
fn render_sources(
    ask: &SourcesAsk,
    window: &Window,
    cx: &mut Context<Workspace>,
) -> AnyElement {
    let sources = SettingsStore::global(cx)
        .read(cx)
        .settings
        .plugin_sources
        .clone();
    let mut rows: Vec<AnyElement> = Vec::new();
    if sources.is_empty() {
        rows.push(
            div()
                .text_color(theme::text_muted())
                .child(t!("plugins.sources_empty").into_owned())
                .into_any_element(),
        );
    }
    for (ix, source) in sources.iter().enumerate() {
        let enabled = source.enabled;
        let toggle = small_button(
            format!("plugin-source-toggle-{ix}"),
            if enabled {
                t!("plugins.disable").into_owned().into()
            } else {
                t!("plugins.enable").into_owned().into()
            },
            cx.listener(move |_, _: &ClickEvent, _, cx| Workspace::toggle_plugin_source(ix, cx)),
        );
        let remove = small_button(
            format!("plugin-source-remove-{ix}"),
            t!("plugins.source_remove").into_owned().into(),
            cx.listener(move |_, _: &ClickEvent, _, cx| Workspace::remove_plugin_source(ix, cx)),
        );
        rows.push(
            div()
                .flex()
                .items_center()
                .gap(theme::s_8())
                .px(theme::s_12())
                .py(theme::s_8())
                .rounded(theme::r_8())
                .border_1()
                .border_color(theme::line())
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .gap(theme::s_2())
                        .child(
                            div()
                                .font_weight(theme::FW_STRONG)
                                .when(!source.enabled, |d| d.text_color(theme::text_muted()))
                                .child(source.name.clone()),
                        )
                        .child(
                            div()
                                .text_size(theme::fs_12())
                                .text_color(theme::text_subtle())
                                .child(source.base_url.clone()),
                        )
                        .when(source.public_keys.is_empty(), |d| {
                            d.child(
                                div()
                                    .text_size(theme::fs_11())
                                    .text_color(theme::danger())
                                    .child(t!("plugins.source_unsigned").into_owned()),
                            )
                        }),
                )
                .child(toggle)
                .child(remove)
                .into_any_element(),
        );
    }
    let name_focused = ask.name.focus_handle(cx).is_focused(window);
    let url_focused = ask.url.focus_handle(cx).is_focused(window);
    let key_focused = ask.key.focus_handle(cx).is_focused(window);
    let panel = dialog_shell(
        "plugin-sources-dialog",
        t!("plugins.sources_title").into_owned().into(),
        &ask.focus,
        cx,
    )
    .child(
        div()
            .text_color(theme::text_muted())
            .child(t!("plugins.sources_intro").into_owned()),
    )
    .child(div().flex().flex_col().gap(theme::s_6()).children(rows))
    .child(
        div()
            .pt(theme::s_4())
            .flex()
            .flex_col()
            .gap(theme::s_6())
            .child(field_wrap(&ask.name, name_focused))
            .child(field_wrap(&ask.url, url_focused))
            .child(field_wrap(&ask.key, key_focused)),
    )
    .children(error_line(ask.error.as_ref()))
    .child(
        div()
            .pt(theme::s_8())
            .flex()
            .justify_end()
            .gap(theme::s_8())
            .child(
                dialog_button(
                    "plugin-sources-cancel",
                    t!("confirm.cancel").into_owned().into(),
                    false,
                    false,
                )
                .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                    this.close_plugin_dialog(window, cx);
                })),
            )
            .child(
                dialog_button(
                    "plugin-source-add",
                    t!("plugins.source_add").into_owned().into(),
                    true,
                    false,
                )
                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.add_plugin_source(cx))),
            ),
    );
    veil("plugin-sources-veil", panel, cx)
}

#[cfg(test)]
impl Workspace {
    /// 当前打开的插件对话框种类（tests）。
    pub(crate) fn plugin_dialog_kind_for_test(&self) -> Option<&'static str> {
        let page = self.settings_panel.as_ref()?;
        Some(match page.plugin_dialog.as_ref()? {
            PluginDialog::Consent(_) => "consent",
            PluginDialog::Uninstall(_) => "uninstall",
            PluginDialog::Sources(_) => "sources",
        })
    }

    /// 源管理对话框中的（名称、地址、公钥）输入框（tests）。
    pub(crate) fn plugin_source_inputs_for_test(
        &self,
    ) -> Option<(Entity<TextInput>, Entity<TextInput>, Entity<TextInput>)> {
        let page = self.settings_panel.as_ref()?;
        let Some(PluginDialog::Sources(ask)) = page.plugin_dialog.as_ref() else {
            return None;
        };
        Some((ask.name.clone(), ask.url.clone(), ask.key.clone()))
    }

    /// 以准备好的暂存包走确认/静默安装流程（tests）。
    pub(crate) fn handle_prepared_install_for_test(
        &mut self,
        prepared: PreparedInstall,
        first_install: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.handle_prepared_install(prepared, first_install, window, cx);
    }
}
