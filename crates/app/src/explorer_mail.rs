//! Outlook mail previews (`.msg`) for the preview pane and Quick Look: the subject, who sent it
//! and to whom, when, the body's blocks and the attachment list.
//!
//! Parsing is `arke_core::mail` (the compound file read by hand) and runs on the preview thread;
//! Outlook, COM and shell preview handlers are never involved, and an attachment is listed only —
//! never opened or extracted.

use std::path::Path;
use std::sync::Arc;

use arke_core::filetype::{FileKind, kind_for_extension};
use arke_core::format::{format_count, format_size};
use arke_core::mail::{self, Attachment, Message};
use arke_core::{Entry, Fs};
use gpui::{AnyElement, Pixels, ScrollHandle, div, prelude::*, px};
use rust_i18n::t;

use super::kind_icon;
use super::preview::office;
use super::preview::{PreviewBody, PreviewData};
use crate::shell::Shell;
use crate::theme::{self, UiFont as _};

/// A message laid out for the preview, plus what was formatted when it was read (the title's
/// fallback and the local date).
pub(crate) struct MailView {
    /// The message
    pub(crate) mail: Arc<Message>,
    /// Subject, or the file's name when the message has none
    pub(crate) title: String,
    /// Sent time, in the system's zone and format
    pub(crate) date: Option<String>,
}

/// Reads a `.msg` for the preview; failures become [`PreviewData::Unreadable`] with a reason, so a
/// damaged file never looks like an empty one.
pub(super) fn load_mail(fs: &dyn Fs, shell: &dyn Shell, path: &Path, entry: &Entry) -> PreviewData {
    if entry.size > mail::MAX_FILE {
        return PreviewData::Unreadable(t!("preview.mail_too_large").into_owned());
    }
    let Ok(reader) = fs.open(path) else {
        return PreviewData::Nothing;
    };
    let decode = |bytes: &[u8]| shell.decode_ansi(bytes);
    match mail::read_message(reader, &decode) {
        Ok(message) => {
            let title = if message.subject.trim().is_empty() {
                Path::new(entry.name.as_ref()).file_stem().map_or_else(
                    || entry.name.to_string(),
                    |stem| stem.to_string_lossy().into_owned(),
                )
            } else {
                message.subject.clone()
            };
            let date = message.date.map(|time| shell.format_time(time));
            PreviewData::Mail(MailView {
                mail: Arc::new(message),
                title,
                date,
            })
        }
        Err(error) => {
            log::info!("mail preview of {} failed: {error}", path.display());
            PreviewData::Unreadable(t!("preview.mail_unreadable").into_owned())
        }
    }
}

/// The message in the pane, scrolled like a document.
pub(super) fn mail_body(view: &MailView, scroll: &ScrollHandle) -> AnyElement {
    mail_at(view, None, scroll)
}

/// [`mail_body`]; `zoom` is Quick Look's text scale (`None` in the pane), which puts the column on
/// a sheet over the stage like a document.
pub(super) fn mail_at(view: &MailView, zoom: Option<f32>, scroll: &ScrollHandle) -> AnyElement {
    let large = zoom.is_some();
    let zoom = zoom.unwrap_or(1.);
    div()
        .id("preview-mail")
        .size_full()
        .overflow_y_scroll()
        .track_scroll(scroll)
        .when(large, |d| d.p(theme::s_24()))
        .when(!large, |d| d.p(theme::s_12()).map(theme::preview_sheet))
        .child(
            div().w_full().flex().justify_center().child(
                div()
                    .w_full()
                    // Zoomed text keeps as many words per line, up to the stage's width.
                    .max_w(theme::read_w() * zoom)
                    .when(large, |d| {
                        d.px(theme::s_32())
                            .py(theme::s_24())
                            .map(theme::preview_sheet)
                            .rounded(theme::r_12())
                    })
                    .child(mail_column(view, large, zoom)),
            ),
        )
        .into_any_element()
}

/// The header card (subject, From/To/Cc/Date), the body and the attachments.
fn mail_column(view: &MailView, large: bool, zoom: f32) -> AnyElement {
    let mail = &view.mail;
    let body = if large {
        theme::fs_15()
    } else {
        theme::fs_13()
    } * zoom;
    let small = theme::fs_12() * zoom;
    let mut rows: Vec<(String, String)> = Vec::new();
    if !mail.from.is_empty() {
        rows.push((t!("preview.mail_from").into_owned(), mail.from.clone()));
    }
    if !mail.to.is_empty() {
        rows.push((t!("preview.mail_to").into_owned(), mail.to.join(", ")));
    }
    if !mail.cc.is_empty() {
        rows.push((t!("preview.mail_cc").into_owned(), mail.cc.join(", ")));
    }
    if let Some(date) = &view.date {
        rows.push((t!("preview.mail_date").into_owned(), date.clone()));
    }
    div()
        .flex()
        .flex_col()
        .gap(theme::s_8())
        .ui_font()
        .text_size(body)
        .text_color(theme::text())
        .child(
            div()
                .text_size(theme::fs_20() * zoom)
                .font_weight(theme::FW_STRONG)
                .child(view.title.clone()),
        )
        .children(
            rows.into_iter()
                .map(|(label, value)| meta_row(label, value, small)),
        )
        .child(div().h(px(1.)).bg(theme::line()))
        .when(mail.body.blocks.is_empty(), |d| {
            d.child(
                div()
                    .text_size(small)
                    .text_color(theme::text_subtle())
                    .child(t!("preview.mail_no_body").into_owned()),
            )
        })
        .when(!mail.body.blocks.is_empty(), |d| {
            d.child(office::blocks_of(&mail.body.blocks, large, zoom))
        })
        .when(mail.body.truncated, |d| {
            d.child(
                div()
                    .text_size(small)
                    .text_color(theme::text_subtle())
                    .child(t!("preview.mail_truncated").into_owned()),
            )
        })
        .when(!mail.attachments.is_empty(), |d| {
            d.child(attachments_view(&mail.attachments, small))
        })
        .into_any_element()
}

/// One `label  value` line of the header card.
fn meta_row(label: String, value: String, text: Pixels) -> AnyElement {
    div()
        .flex()
        .items_start()
        .gap(theme::s_8())
        .child(
            div()
                .w(px(56.))
                .flex_none()
                .text_size(text)
                .text_color(theme::text_subtle())
                .child(label),
        )
        .child(div().flex_1().min_w_0().text_size(text).child(value))
        .into_any_element()
}

/// The attachment list: one row per file, with its kind's icon and size.
fn attachments_view(attachments: &[Attachment], text: Pixels) -> AnyElement {
    div()
        .flex()
        .flex_col()
        .gap(theme::s_4())
        .pt(theme::s_4())
        .child(
            div()
                .text_size(text)
                .text_color(theme::text_subtle())
                .child(t!("preview.mail_attachments").into_owned()),
        )
        .children(
            attachments
                .iter()
                .map(|attachment| attachment_row(attachment, text)),
        )
        .into_any_element()
}

fn attachment_row(attachment: &Attachment, text: Pixels) -> AnyElement {
    let kind = attachment
        .name
        .rsplit_once('.')
        .map_or(FileKind::Other, |(_, extension)| {
            kind_for_extension(&extension.to_ascii_lowercase())
        });
    div()
        .flex()
        .items_center()
        .gap(theme::s_6())
        .child(kind_icon(kind, crate::theme::scaled_px(14.)))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .text_size(text)
                .child(attachment.name.clone()),
        )
        .when_some(attachment.size, |d, bytes| {
            d.child(
                div()
                    .flex_none()
                    .text_size(text)
                    .text_color(theme::text_subtle())
                    .child(format_size(bytes)),
            )
        })
        .into_any_element()
}

/// Extra detail rows for the pane: who sent it, when, and how many files came with it.
pub(super) fn details(body: &PreviewBody) -> Vec<(String, String)> {
    let PreviewBody::Mail(view) = body else {
        return Vec::new();
    };
    let mut rows = Vec::new();
    if !view.mail.from.is_empty() {
        rows.push((t!("preview.mail_from").into_owned(), view.mail.from.clone()));
    }
    if let Some(date) = &view.date {
        rows.push((t!("preview.mail_date").into_owned(), date.clone()));
    }
    if !view.mail.attachments.is_empty() {
        rows.push((
            t!("preview.mail_attachments").into_owned(),
            format_count(view.mail.attachments.len()),
        ));
    }
    rows
}
