//! 插件动作的声明式参数表单弹窗（`plugin.toml` 的 `form` 字段 schema）。
//!
//! 插件动作的声明式参数表单：`Entity` + `EventEmitter` + `Render`，由 `Workspace` 在设置页之外
//! 的模态层绘制。
//! 由 `Workspace` 持有并订阅 `Submit` / `Closed`；校验走 `arke_plugins::validate_form`，
//! 通过后把 `(字段 ID, 字符串值)` 对交回工作区派发到后台 WASM 调用。

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use arke_plugins::manifest::{FormField, FormKind};
use gpui::{
    AnyElement, App, ClickEvent, Context, ElementId, Entity, EventEmitter, FocusHandle, Focusable,
    KeyDownEvent, MouseButton, Role, SharedString, Window, div, prelude::*,
};
use rust_i18n::t;

use crate::a11y::A11yExt as _;
use crate::text_input::TextInput;
use crate::theme::{self, UiFont as _};

use super::{PluginFormSlot, Workspace};

/// 构造 WIT `file-ref` 的轻量快照（元数据读失败时用 0 填充）。
fn file_ref_of(path: &std::path::Path) -> arke_plugins::FileRef {
    let meta = std::fs::metadata(path).ok();
    let name = path
        .file_name()
        .map_or_default(|n| n.to_string_lossy().into_owned());
    let size = meta.as_ref().map_or(0, |m| m.len());
    let mtime = meta
        .as_ref()
        .and_then(|m| m.modified().ok())
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_secs());
    let is_dir = meta.as_ref().is_some_and(|m| m.is_dir());
    arke_plugins::FileRef {
        path: path.to_string_lossy().into_owned(),
        name,
        size,
        mtime,
        is_dir,
    }
}

impl Workspace {
    /// 右键菜单选了插件动作：有声明式表单先弹窗收集参数，否则直接后台执行。
    pub(super) fn open_plugin_action(
        &mut self,
        source: &gpui::Entity<crate::explorer::Explorer>,
        plugin_id: String,
        action_id: String,
        files: Vec<std::path::PathBuf>,
        window: &mut gpui::Window,
        cx: &mut gpui::Context<Self>,
    ) {
        let Some(service) = crate::plugins::PluginService::global(cx) else {
            return;
        };
        let Some((label, form)) = service.action_definition(&plugin_id, &action_id) else {
            return;
        };
        if form.is_empty() {
            self.run_plugin_action(
                plugin_id,
                action_id,
                label,
                files,
                Vec::new(),
                source.downgrade(),
                cx,
            );
            return;
        }
        if self.plugin_form.is_some() {
            return;
        }
        let dialog = cx.new(|cx| PluginFormDialog::new(label.clone(), form, window, cx));
        let events = cx.subscribe_in(&dialog, window, move |this, _, event, window, cx| {
            this.on_plugin_form(event, cx);
            this.focus_active(window, cx);
        });
        let release = cx.observe_release(source, |this, _, cx| {
            this.plugin_form = None;
            cx.notify();
        });
        self.plugin_form = Some(PluginFormSlot {
            dialog,
            view: source.downgrade(),
            plugin_id,
            action_id,
            label,
            files,
            _events: events,
            _source: release,
        });
        cx.notify();
    }

    /// 表单弹窗的 `Submit` / `Closed`。
    fn on_plugin_form(&mut self, event: &PluginFormEvent, cx: &mut gpui::Context<Self>) {
        let Some(slot) = self.plugin_form.take() else {
            return;
        };
        if let PluginFormEvent::Submit(values) = event {
            self.run_plugin_action(
                slot.plugin_id,
                slot.action_id,
                slot.label,
                slot.files,
                values.clone(),
                slot.view,
                cx,
            );
        }
        cx.notify();
    }

    /// 后台执行一个插件动作：OpCenter 进度/取消 + 完成 Toast + 刷新目标目录。
    fn run_plugin_action(
        &mut self,
        plugin_id: String,
        action_id: String,
        label: String,
        files: Vec<std::path::PathBuf>,
        values: Vec<(String, String)>,
        view: gpui::WeakEntity<crate::explorer::Explorer>,
        cx: &mut gpui::Context<Self>,
    ) {
        let Some(service) = crate::plugins::PluginService::global(cx) else {
            return;
        };
        // 二次校验：菜单打开后插件可能被禁用或卸载（`load_for_call` 还会再查一次）。
        if service.action_definition(&plugin_id, &action_id).is_none() {
            return;
        }
        let (job, ops) = crate::op_center::OpCenter::begin(
            cx,
            "op.plugin_action",
            Some((label.clone(), files.len())),
        );
        let (tx, rx) = flume::bounded(1);
        let cancel = Arc::new(AtomicBool::new(false));
        let finished = Arc::new(AtomicBool::new(false));
        // 取消转发：OpCenter 的取消按钮置位 `ops.cancel`，桥接到 WASM 的 epoch 取消令牌。
        {
            let cancel = Arc::clone(&cancel);
            let finished = Arc::clone(&finished);
            let ops = Arc::clone(&ops);
            crate::explorer::spawn_thread("plugin-action-cancel", move || {
                while !finished.load(Ordering::Relaxed) {
                    if ops.cancel.load(Ordering::Relaxed) {
                        cancel.store(true, Ordering::Relaxed);
                        break;
                    }
                    std::thread::sleep(std::time::Duration::from_millis(20));
                }
            });
        }
        let worker = service.clone();
        let action_for_job = action_id.clone();
        let files_for_job = files.clone();
        let cancel_for_job = Arc::clone(&cancel);
        let finished_for_job = Arc::clone(&finished);
        crate::explorer::spawn_thread("plugin-action", move || {
            let file_refs: Vec<arke_plugins::FileRef> =
                files_for_job.iter().map(|path| file_ref_of(path)).collect();
            let cap = worker.capability_for(
                &plugin_id,
                files_for_job.iter().map(std::path::PathBuf::as_path),
            );
            let result = worker.run_action_blocking(
                &plugin_id,
                &action_for_job,
                &file_refs,
                &values,
                &cap,
                std::time::Duration::from_secs(300),
                &cancel_for_job,
            );
            finished_for_job.store(true, Ordering::Relaxed);
            let _ = tx.send(result);
        });
        let mut dirs: Vec<std::path::PathBuf> = files
            .iter()
            .filter_map(|p| p.parent().map(std::path::Path::to_path_buf))
            .collect();
        dirs.sort();
        dirs.dedup();
        cx.spawn(async move |this, cx| {
            let Ok(result) = rx.recv_async().await else {
                return;
            };
            let _ = this.update(cx, |_, cx| {
                let outcome: Result<crate::shell::OpOutcome, String> = match &result {
                    Ok(_) => Ok(crate::shell::OpOutcome::Done),
                    Err(arke_plugins::PluginError::Cancelled(_)) => {
                        Ok(crate::shell::OpOutcome::Cancelled)
                    }
                    Err(err) => Err(err.to_string()),
                };
                crate::op_center::OpCenter::finish(cx, job, "op.plugin_action", &outcome);
                let text = match &result {
                    Ok(message) if message.trim().is_empty() => {
                        t!("plugins.action_finished", label = label.clone()).into_owned()
                    }
                    Ok(message) => t!(
                        "plugins.action_done",
                        label = label.clone(),
                        result = message.clone()
                    )
                    .into_owned(),
                    Err(arke_plugins::PluginError::Cancelled(_)) => {
                        t!("plugins.action_cancelled", label = label.clone()).into_owned()
                    }
                    Err(err) => t!(
                        "plugins.action_failed",
                        label = label.clone(),
                        error = err.to_string()
                    )
                    .into_owned(),
                };
                let _ = view.update(cx, |explorer, cx| {
                    for dir in &dirs {
                        explorer.reload_if_showing(dir, cx);
                    }
                    explorer.show_notice(text.clone(), cx);
                });
                cx.notify();
            });
        })
        .detach();
    }
}

/// 表单弹窗向工作区回传的事件。
pub(crate) enum PluginFormEvent {
    /// 校验通过：传给 WASM 的 `form-values`（按字段顺序）。
    Submit(Vec<(String, String)>),
    /// 取消或关闭：不执行动作。
    Closed,
}

/// 一个插件动作的参数表单。
pub(crate) struct PluginFormDialog {
    /// 标题（动作的 label）。
    title: String,
    /// 字段 schema。
    fields: Vec<FormField>,
    /// 每个字段的当前字符串值（Radio/Select/Checkbox 直接读写；文本类以输入框为准）。
    values: Vec<String>,
    /// Text / Number / Range 字段对应的输入框；其他类型为 `None`。
    inputs: Vec<Option<Entity<TextInput>>>,
    /// 校验错误提示。
    error: Option<String>,
    focus: FocusHandle,
}

impl EventEmitter<PluginFormEvent> for PluginFormDialog {}

impl Focusable for PluginFormDialog {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl PluginFormDialog {
    /// 以动作标题与 schema 构造表单（文本类控件用输入框，默认值预填）。
    pub(crate) fn new(
        title: String,
        fields: Vec<FormField>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let focus = cx.focus_handle();
        window.focus(&focus, cx);
        let mut values = Vec::with_capacity(fields.len());
        let mut inputs = Vec::with_capacity(fields.len());
        for field in &fields {
            let default = field.default.clone().unwrap_or_default();
            let value = match field.kind {
                FormKind::Checkbox => {
                    let on = matches!(
                        default.trim().to_ascii_lowercase().as_str(),
                        "true" | "1" | "on"
                    );
                    if on { "true" } else { "false" }.to_owned()
                }
                _ => default.clone(),
            };
            let input = match field.kind {
                FormKind::Text | FormKind::Number | FormKind::Range => {
                    let placeholder = field.label.clone();
                    let text = default;
                    Some(cx.new(move |cx| {
                        let mut input = TextInput::new(placeholder, cx).key_stop();
                        input.set_text(text, cx);
                        input
                    }))
                }
                FormKind::Radio | FormKind::Select | FormKind::Checkbox => None,
            };
            values.push(value);
            inputs.push(input);
        }
        Self {
            title,
            fields,
            values,
            inputs,
            error: None,
            focus,
        }
    }

    /// 选中 Radio / Select 选项或切换 Checkbox。
    fn set_value(&mut self, index: usize, value: String, cx: &mut Context<Self>) {
        if let Some(slot) = self.values.get_mut(index) {
            *slot = value;
            self.error = None;
            cx.notify();
        }
    }

    /// 切换一个 Checkbox 字段。
    fn toggle_check(&mut self, index: usize, cx: &mut Context<Self>) {
        let next = if self.values.get(index).is_some_and(|v| v == "true") {
            "false"
        } else {
            "true"
        };
        self.set_value(index, next.to_owned(), cx);
    }

    /// 汇总当前值并校验；通过则 `Submit`，否则在弹窗内显示错误。
    fn submit(&mut self, cx: &mut Context<Self>) {
        let mut submitted: Vec<(String, String)> = Vec::with_capacity(self.fields.len());
        for (index, field) in self.fields.iter().enumerate() {
            let value = if let Some(Some(input)) = self.inputs.get(index) {
                input.read(cx).text().trim().to_owned()
            } else {
                self.values.get(index).cloned().unwrap_or_default()
            };
            submitted.push((field.id.clone(), value));
        }
        match arke_plugins::validate_form(&self.fields, &submitted) {
            Ok(values) => cx.emit(PluginFormEvent::Submit(values)),
            Err(err) => {
                self.error = Some(err.to_string());
                cx.notify();
            }
        }
    }

    /// Esc、幕布与取消按钮。
    fn close(cx: &mut Context<Self>) {
        cx.emit(PluginFormEvent::Closed);
    }
}

/// 测试用入口：走与按钮相同的提交/设值路径。
#[cfg(test)]
impl PluginFormDialog {
    pub(crate) fn submit_for_test(&mut self, cx: &mut Context<Self>) {
        self.submit(cx);
    }

    pub(crate) fn set_value_for_test(&mut self, index: usize, value: &str, cx: &mut Context<Self>) {
        self.set_value(index, value.to_owned(), cx);
    }

    pub(crate) fn input_for_test(&self, index: usize) -> Option<Entity<TextInput>> {
        self.inputs.get(index).cloned().flatten()
    }

    pub(crate) fn error_for_test(&self) -> Option<&str> {
        self.error.as_deref()
    }

    pub(crate) fn title_for_test(&self) -> &str {
        &self.title
    }
}

/// 当前打开的插件表单弹窗（tests）。
#[cfg(test)]
impl Workspace {
    pub(crate) fn plugin_form_for_test(&self) -> Option<gpui::Entity<PluginFormDialog>> {
        self.plugin_form.as_ref().map(|slot| slot.dialog.clone())
    }
}

impl Render for PluginFormDialog {
    #[allow(
        clippy::too_many_lines,
        reason = "each field kind renders its own control in this one panel layout"
    )]
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let title = self.title.clone();
        let focus = self.focus.clone();
        let fields: Vec<AnyElement> = self
            .fields
            .iter()
            .enumerate()
            .map(|(index, field)| {
                let mut label = field.label.clone();
                if field.required {
                    label.push_str(" *");
                }
                let control: AnyElement = match field.kind {
                    FormKind::Radio | FormKind::Select => {
                        let current = self.values.get(index).cloned().unwrap_or_default();
                        let chips = field.options.iter().enumerate().map(|(opt_ix, option)| {
                            let text = if option.label.is_empty() {
                                option.value.clone()
                            } else {
                                option.label.clone()
                            };
                            let value = option.value.clone();
                            let on = current == value;
                            let elem = chip(
                                ("plugin-form-option", index * 100 + opt_ix),
                                SharedString::from(text),
                                on,
                                cx.listener(move |this, _: &ClickEvent, _, cx| {
                                    this.set_value(index, value.clone(), cx);
                                }),
                            );
                            if index == 0 && opt_ix == 0 {
                                elem.track_focus(&focus).into_any_element()
                            } else {
                                elem.into_any_element()
                            }
                        });
                        div()
                            .flex()
                            .flex_wrap()
                            .gap(theme::s_8())
                            .children(chips)
                            .into_any_element()
                    }
                    FormKind::Checkbox => {
                        let on = self.values.get(index).is_some_and(|v| v == "true");
                        chip(
                            ("plugin-form-check", index),
                            SharedString::from(label.clone()),
                            on,
                            cx.listener(move |this, _: &ClickEvent, _, cx| {
                                this.toggle_check(index, cx);
                            }),
                        )
                        .into_any_element()
                    }
                    FormKind::Text | FormKind::Number | FormKind::Range => {
                        let focused = self
                            .inputs
                            .get(index)
                            .and_then(Option::as_ref)
                            .is_some_and(|input| input.focus_handle(cx).is_focused(window));
                        let mut wrap = div()
                            .h(theme::h_ctl())
                            .px(theme::s_8())
                            .flex()
                            .items_center()
                            .rounded(theme::r_8())
                            .border_1()
                            .when(focused, |d| {
                                d.bg(theme::surface()).border_color(theme::signal_line())
                            })
                            .when(!focused, |d| d.bg(theme::wash()).border_color(theme::line()));
                        if let Some(Some(input)) = self.inputs.get(index) {
                            wrap = wrap.child(input.clone());
                        }
                        wrap.into_any_element()
                    }
                };
                let is_checkbox = field.kind == FormKind::Checkbox;
                div()
                    .flex()
                    .flex_col()
                    .gap(theme::s_4())
                    .when(!is_checkbox, |d| {
                        d.child(
                            div()
                                .text_size(theme::fs_12())
                                .text_color(theme::text_muted())
                                .child(label),
                        )
                    })
                    .child(control)
                    .when(!field.description.is_empty(), |d| {
                        d.child(
                            div()
                                .text_size(theme::fs_12())
                                .text_color(theme::text_subtle())
                                .child(field.description.clone()),
                        )
                    })
                    .into_any_element()
            })
            .collect();

        let panel = div()
            .id("plugin-form-dialog")
            .debug_selector(|| "plugin-form-dialog".to_owned())
            .a11y(Role::Dialog, title.clone())
            .on_key_down(cx.listener(|_, event: &KeyDownEvent, _, cx| {
                if event.keystroke.key == "escape" {
                    Self::close(cx);
                }
            }))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .w(theme::scaled_px(480.))
            .max_w_full()
            .p(theme::s_16())
            .flex()
            .flex_col()
            .gap(theme::s_12())
            .rounded(theme::r_12())
            .bg(theme::overlay())
            .shadow(theme::elev_3())
            .ui_font()
            .text_size(theme::fs_14())
            .text_color(theme::text())
            .child(
                div()
                    .text_size(theme::fs_15())
                    .font_weight(theme::FW_STRONG)
                    .child(title),
            )
            .children(fields)
            .children(self.error.as_ref().map(|error| {
                div()
                    .text_size(theme::fs_12())
                    .text_color(theme::danger())
                    .child(error.clone())
            }))
            .child(
                div()
                    .pt(theme::s_4())
                    .flex()
                    .items_center()
                    .justify_end()
                    .gap(theme::s_8())
                    .child(text_button(
                        "plugin-form-cancel",
                        t!("confirm.cancel").into_owned(),
                        cx.listener(|_, _: &ClickEvent, _, cx| Self::close(cx)),
                    ))
                    .child(primary_button(
                        "plugin-form-submit",
                        t!("plugins.form_submit").into_owned(),
                        cx.listener(|this, _: &ClickEvent, _, cx| this.submit(cx)),
                    )),
            );

        div()
            .id("plugin-form-veil")
            .absolute()
            .inset_0()
            .flex()
            .items_center()
            .justify_center()
            .bg(theme::veil())
            .occlude()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|_, _, _, cx| Self::close(cx)),
            )
            .child(panel)
    }
}

/// 可点击的胶囊（选中高亮）。
fn chip(
    id: impl Into<ElementId>,
    label: SharedString,
    on: bool,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> gpui::Stateful<gpui::Div> {
    div()
        .id(id)
        .debug_selector({
            let id = label.clone();
            move || format!("plugin-form-chip-{}", id.as_ref())
        })
        .a11y_toggle(label.clone(), on)
        .h(theme::h_ctl_sm())
        .px(theme::s_8())
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .rounded(theme::r_8())
        .text_size(theme::fs_12())
        .cursor_pointer()
        .hover(|s| s.bg(theme::wash_strong()))
        .when(on, |d| {
            d.bg(theme::signal_wash())
                .text_color(theme::signal())
                .font_weight(theme::FW_STRONG)
        })
        .when(!on, |d| d.bg(theme::wash()).text_color(theme::text_muted()))
        .child(label)
        .on_click(on_click)
}

fn text_button(
    id: &'static str,
    label: String,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> AnyElement {
    let label = SharedString::from(label);
    div()
        .id(id)
        .debug_selector(move || id.to_owned())
        .a11y_button(label.clone())
        .h(theme::h_ctl())
        .px(theme::s_16())
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .rounded(theme::r_8())
        .cursor_pointer()
        .text_size(theme::fs_12())
        .bg(theme::wash())
        .text_color(theme::text())
        .border_1()
        .border_color(theme::line())
        .hover(|s| s.bg(theme::wash_strong()))
        .on_click(on_click)
        .child(label)
        .into_any_element()
}

fn primary_button(
    id: &'static str,
    label: String,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> AnyElement {
    let label = SharedString::from(label);
    div()
        .id(id)
        .debug_selector(move || id.to_owned())
        .a11y_button(label.clone())
        .h(theme::h_ctl())
        .px(theme::s_16())
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .rounded(theme::r_8())
        .cursor_pointer()
        .text_size(theme::fs_12())
        .bg(theme::signal())
        .text_color(theme::on_signal())
        .hover(|s| s.bg(theme::signal_line()))
        .on_click(on_click)
        .child(label)
        .into_any_element()
}
