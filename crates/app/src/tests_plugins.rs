//! Built-in plugins (`plugins.rs`): defaults, settings persistence, the Plugins settings page,
//! and the effect of each switch on the feature it owns.

use super::*;
use crate::compress_excel::CompressExcelDialog;
use crate::explorer::{MenuCommand, PreviewBody};
use crate::plugins::{self, PluginId};
use crate::settings::{Settings, SettingsStore};
use arke_core::image_convert::ConvertFormat;

/// Selects `names`, opens their menu and returns its labels (if it opened).
fn menu_for(
    view: &Entity<Explorer>,
    cx: &mut VisualTestContext,
    names: &[&str],
) -> Option<Vec<String>> {
    let row = view.update(cx, |v, _| {
        v.selection
            .select_names(names.iter().map(|n| Arc::<str>::from(*n)));
        view_names(v).iter().position(|n| n == names[0])
    })?;
    right_click(view, cx, Some(row));
    menu_labels(view, cx)
}

/// Sets one plugin switch through the settings store, as the Settings page and settings import do.
fn set_plugin(cx: &mut VisualTestContext, id: PluginId, on: bool) {
    cx.update(|_, cx| {
        SettingsStore::global(cx).update(cx, |s, cx| {
            s.update(|st| plugins::set_enabled(id, on, st), cx);
        });
    });
    cx.run_until_parked();
}

fn body_of(v: &Explorer) -> Option<&PreviewBody> {
    v.preview.as_ref().map(|p| &p.body)
}

fn is_nothing(v: &Explorer) -> bool {
    matches!(body_of(v), Some(PreviewBody::Nothing))
}

/// The details under the icon still name the file's type and size.
fn has_type_and_size_details(view: &Entity<Explorer>, cx: &mut VisualTestContext) -> bool {
    let rows = view.update(cx, |v, _| v.preview_info_for_test());
    let type_label = t!("col.type").into_owned();
    let size_label = t!("col.size").into_owned();
    let has = |wanted: &str| rows.iter().any(|(label, _)| label == wanted);
    has(&type_label) && has(&size_label)
}

fn frames(cx: &mut VisualTestContext) {
    for _ in 0..3 {
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();
    }
}

/// A folder with one video, with the preview pane on.
fn video_folder(
    cx: &mut TestAppContext,
) -> (Entity<Explorer>, &mut VisualTestContext, Arc<FakeShell>) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\clips", vec![file("clip.mp4", 4096)]);
    let shell = Arc::new(FakeShell::default());
    let (view, cx) = setup(cx, fs, Arc::clone(&shell), r"C:\clips");
    cx.simulate_resize(gpui::size(gpui::px(1200.), gpui::px(800.)));
    wait_until(cx, &view, "load", loaded(r"C:\clips"));
    set_preview_pane(cx, true);
    (view, cx, shell)
}

fn set_preview_pane(cx: &mut VisualTestContext, on: bool) {
    cx.update(|_, cx| {
        SettingsStore::global(cx).update(cx, |s, cx| s.update(|st| st.preview_pane = on, cx));
    });
    cx.run_until_parked();
}

// ───────────────────────── Registry and settings ─────────────────────────

/// The four built-in plugins are all on by default; a settings file without the new field keeps
/// loading with them on, and a round trip keeps the disabled keys and unknown ones untouched.
#[test]
fn defaults_enable_every_plugin_and_settings_round_trip() {
    let keys: Vec<&str> = plugins::PLUGINS.iter().map(|p| p.id.key()).collect();
    assert_eq!(
        keys,
        [
            "video_preview",
            "pdf_preview",
            "compress_excel",
            "convert_image"
        ]
    );
    let defaults = Settings::default();
    assert!(defaults.plugins_disabled.is_empty());
    for id in [
        PluginId::VideoPreview,
        PluginId::PdfPreview,
        PluginId::CompressExcel,
        PluginId::ConvertImage,
    ] {
        assert!(plugins::enabled(id, &defaults), "{id:?} is on by default");
    }

    // An older settings.json has no `plugins_disabled` key: it loads with every plugin on.
    let mut value = serde_json::to_value(&defaults).unwrap();
    value.as_object_mut().unwrap().remove("plugins_disabled");
    let old: Settings = serde_json::from_value(value).unwrap();
    assert!(old.plugins_disabled.is_empty());
    assert!(plugins::enabled(PluginId::VideoPreview, &old));

    // Disabling keeps other plugins on; an unknown key from a newer version is kept.
    let mut settings = defaults.clone();
    plugins::set_enabled(PluginId::ConvertImage, false, &mut settings);
    settings.plugins_disabled.push("future_plugin".to_owned());
    assert!(plugins::enabled(PluginId::VideoPreview, &settings));
    assert!(plugins::enabled(PluginId::PdfPreview, &settings));
    assert!(plugins::enabled(PluginId::CompressExcel, &settings));
    assert!(!plugins::enabled(PluginId::ConvertImage, &settings));

    let saved = serde_json::to_vec(&settings).unwrap();
    let loaded: Settings = serde_json::from_slice(&saved).unwrap();
    assert_eq!(
        loaded.plugins_disabled,
        ["convert_image".to_owned(), "future_plugin".to_owned()]
    );
    assert!(!plugins::enabled(PluginId::ConvertImage, &loaded));

    // Turning a plugin back on removes only its own key.
    let mut toggled = loaded;
    plugins::set_enabled(PluginId::ConvertImage, true, &mut toggled);
    assert_eq!(toggled.plugins_disabled, ["future_plugin".to_owned()]);
    assert!(plugins::enabled(PluginId::ConvertImage, &toggled));

    // Export and import carry the switches: import keeps the disabled keys, and the local
    // session fields are the only thing taken from the current settings.
    let exported = crate::settings::export_json(&settings).unwrap();
    let imported = crate::settings::parse_export(&exported).unwrap();
    assert_eq!(
        imported.plugins_disabled,
        ["convert_image".to_owned(), "future_plugin".to_owned()]
    );
    let merged = defaults.imported(imported);
    assert_eq!(
        merged.plugins_disabled,
        ["convert_image".to_owned(), "future_plugin".to_owned()]
    );
    assert!(!plugins::enabled(PluginId::ConvertImage, &merged));
}

// ───────────────────────── Settings › Plugins ─────────────────────────

/// The Plugins category sits in Settings with one switch per plugin; clicking a switch turns
/// just that plugin off and back on, saved in the settings store.
#[gpui::test]
fn settings_plugins_page_has_a_switch_for_each_plugin(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\s", vec![file("a.txt", 1)]);
    let (ws, cx) = setup_workspace(cx, fs, r"C:\s");
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &view, "load", loaded(r"C:\s"));
    cx.simulate_resize(gpui::size(gpui::px(1200.), gpui::px(700.)));
    cx.dispatch_action(crate::workspace::OpenSettings);
    cx.run_until_parked();
    ws.update(cx, |ws, cx| {
        ws.settings_category_for_test(&t!("settings.plugins"), cx);
    });
    cx.run_until_parked();

    for plugin in plugins::PLUGINS {
        let id = plugin.id.switch_id();
        assert!(
            cx.debug_bounds(id).is_some(),
            "the switch for {} is drawn",
            plugin.id.key()
        );
    }

    // Click the video preview switch: only that plugin turns off.
    let bounds = cx.debug_bounds("plugin-video_preview").expect("drawn");
    cx.simulate_click(bounds.center(), gpui::Modifiers::none());
    cx.run_until_parked();
    let s = settings(cx);
    assert!(!plugins::enabled(PluginId::VideoPreview, &s));
    assert_eq!(s.plugins_disabled, ["video_preview".to_owned()]);
    assert!(plugins::enabled(PluginId::PdfPreview, &s));
    assert!(plugins::enabled(PluginId::CompressExcel, &s));
    assert!(plugins::enabled(PluginId::ConvertImage, &s));

    // Click again: back on, and no disabled key is left behind.
    let bounds = cx
        .debug_bounds("plugin-video_preview")
        .expect("still drawn");
    cx.simulate_click(bounds.center(), gpui::Modifiers::none());
    cx.run_until_parked();
    let s = settings(cx);
    assert!(plugins::enabled(PluginId::VideoPreview, &s));
    assert!(s.plugins_disabled.is_empty());
}

// ───────────────────────── Video preview ─────────────────────────

/// Video preview off: the side pane and Quick Look show the large icon and details, no poster is
/// requested and no player starts. Back on: the video shows again and Quick Look plays it;
/// turning it off while playing stops the player.
#[gpui::test]
fn video_plugin_off_shows_icon_and_details_and_never_starts_the_player(cx: &mut TestAppContext) {
    let (view, cx, shell) = video_folder(cx);
    set_plugin(cx, PluginId::VideoPreview, false);

    cx.simulate_keystrokes("down");
    wait_until(cx, &view, "icon and details", is_nothing);
    frames(cx);
    assert!(
        shell.video_thumbs.lock().is_empty(),
        "no still frame was asked for"
    );
    assert!(shell.video_opens.lock().is_empty(), "no player started");
    assert!(view.update(cx, |v, _| v.video_session.is_none()));
    assert!(has_type_and_size_details(&view, cx), "the details stay");

    // Quick Look on the same video: the empty look (icon, type and size, Open), no player.
    cx.simulate_keystrokes("space");
    assert!(view.update(cx, |v, _| v.quick_look), "Quick Look opened");
    wait_until(cx, &view, "quick look icon and details", |v| {
        v.quick_look && is_nothing(v)
    });
    frames(cx);
    assert!(cx.debug_bounds("ql-empty-open").is_some());
    assert!(
        shell.video_thumbs.lock().is_empty(),
        "Quick Look did not ask for a still either"
    );
    assert!(
        shell.video_opens.lock().is_empty(),
        "Quick Look did not start a player"
    );
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    assert!(!view.update(cx, |v, _| v.quick_look));

    // On again: the still frame comes back, then Quick Look starts a player.
    set_plugin(cx, PluginId::VideoPreview, true);
    wait_until(cx, &view, "video preview back", |v| {
        matches!(body_of(v), Some(PreviewBody::Video(_)))
    });
    assert!(!shell.video_thumbs.lock().is_empty());
    cx.simulate_keystrokes("space");
    wait_until(
        cx,
        &view,
        "the player",
        Explorer::video_player_ready_for_test,
    );
    assert_eq!(shell.video_opens.lock().len(), 1);
    assert!(view.update(cx, |v, _| v.video_session.is_some()));

    // Off while Quick Look is playing: the player stops and the icon and details show.
    set_plugin(cx, PluginId::VideoPreview, false);
    wait_until(cx, &view, "the player stopped", |v| {
        is_nothing(v) && v.video_session.is_none()
    });
    frames(cx);
    assert_eq!(
        shell.video_opens.lock().len(),
        1,
        "no new player was started"
    );
    assert!(cx.debug_bounds("ql-empty-open").is_some());
}

// ───────────────────────── PDF preview ─────────────────────────

/// A folder with one PDF, with the preview pane on.
fn pdf_folder(
    cx: &mut TestAppContext,
) -> (Entity<Explorer>, &mut VisualTestContext, Arc<FakeShell>) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\docs", vec![file("a.pdf", 100)]);
    let shell = Arc::new(FakeShell::default());
    let (view, cx) = setup(cx, fs, Arc::clone(&shell), r"C:\docs");
    cx.simulate_resize(gpui::size(gpui::px(1200.), gpui::px(800.)));
    wait_until(cx, &view, "load", loaded(r"C:\docs"));
    set_preview_pane(cx, true);
    (view, cx, shell)
}

/// PDF preview off: neither the pane nor Quick Look renders the PDF; both show the large icon
/// and details. Back on: the page renders again, and turning it off mid-render stops it.
#[gpui::test]
fn pdf_plugin_off_shows_icon_and_details_without_rendering(cx: &mut TestAppContext) {
    let (view, cx, shell) = pdf_folder(cx);
    cx.simulate_keystrokes("down");
    wait_until(cx, &view, "the PDF page", |v| {
        matches!(body_of(v), Some(PreviewBody::Pdf(_)))
    });
    frames(cx);
    assert!(
        !shell.pdf_renders.lock().is_empty(),
        "the pane rendered a page while the plugin was on"
    );

    set_plugin(cx, PluginId::PdfPreview, false);
    wait_until(cx, &view, "icon and details", is_nothing);
    frames(cx);
    let rendered = shell.pdf_renders.lock().len();
    frames(cx);
    assert_eq!(
        shell.pdf_renders.lock().len(),
        rendered,
        "no page was rendered after switching the plugin off"
    );
    assert!(has_type_and_size_details(&view, cx), "the details stay");

    // On again: the pane renders the page again.
    set_plugin(cx, PluginId::PdfPreview, true);
    wait_until(cx, &view, "the PDF page back", |v| {
        matches!(body_of(v), Some(PreviewBody::Pdf(_)))
    });
    frames(cx);
    assert!(shell.pdf_renders.lock().len() > rendered);

    // Quick Look renders the PDF until the plugin goes off, then shows icon and details.
    cx.simulate_keystrokes("space");
    wait_until(cx, &view, "quick look PDF", |v| {
        v.quick_look && matches!(body_of(v), Some(PreviewBody::Pdf(_)))
    });
    frames(cx);
    set_plugin(cx, PluginId::PdfPreview, false);
    wait_until(cx, &view, "quick look icon and details", |v| {
        v.quick_look && is_nothing(v)
    });
    frames(cx);
    assert!(cx.debug_bounds("ql-empty-open").is_some());
    let rendered = shell.pdf_renders.lock().len();
    frames(cx);
    assert_eq!(
        shell.pdf_renders.lock().len(),
        rendered,
        "no page was rendered for the disabled PDF preview"
    );

    // Turning it back on re-reads the item in Quick Look.
    set_plugin(cx, PluginId::PdfPreview, true);
    wait_until(cx, &view, "quick look PDF back", |v| {
        v.quick_look && matches!(body_of(v), Some(PreviewBody::Pdf(_)))
    });
}

/// Turning the video and PDF plugins off leaves a text file's preview working.
#[gpui::test]
fn other_previews_still_work_with_video_and_pdf_off(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\mix", vec![file("a.pdf", 100), file("b.txt", 5)]);
    fs.set_content(Path::new(r"C:\mix\b.txt"), b"hello".to_vec());
    let shell = Arc::new(FakeShell::default());
    let (view, cx) = setup(cx, fs, Arc::clone(&shell), r"C:\mix");
    cx.simulate_resize(gpui::size(gpui::px(1200.), gpui::px(800.)));
    wait_until(cx, &view, "load", loaded(r"C:\mix"));
    set_preview_pane(cx, true);
    set_plugin(cx, PluginId::VideoPreview, false);
    set_plugin(cx, PluginId::PdfPreview, false);

    cx.simulate_keystrokes("down");
    wait_until(cx, &view, "pdf icon", is_nothing);
    cx.simulate_keystrokes("down");
    wait_until(cx, &view, "text preview", |v| {
        matches!(body_of(v), Some(PreviewBody::Text { .. }))
    });
    assert!(shell.pdf_renders.lock().is_empty());
}

// ───────────────────────── Compress Excel ─────────────────────────

fn xlsx_folder(cx: &mut TestAppContext) -> (Entity<Explorer>, &mut VisualTestContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\books", vec![file("report.xlsx", 1000)]);
    let (view, cx) = setup(cx, fs, Arc::new(FakeShell::default()), r"C:\books");
    cx.simulate_resize(gpui::size(gpui::px(1200.), gpui::px(800.)));
    wait_until(cx, &view, "load", loaded(r"C:\books"));
    (view, cx)
}

/// "Compress Excel" follows the plugin switch; the right-click menu hide switch still applies
/// when the plugin is on.
#[gpui::test]
fn compress_excel_menu_follows_the_plugin_and_the_menu_hide_switch(cx: &mut TestAppContext) {
    let (view, cx) = xlsx_folder(cx);
    let label = t!("menu.compress_excel").into_owned();
    let shows = |cx: &mut VisualTestContext| {
        let labels = menu_for(&view, cx, &["report.xlsx"]).expect("the item menu opens");
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        labels.contains(&label)
    };
    assert!(shows(cx), "on by default");

    set_plugin(cx, PluginId::CompressExcel, false);
    assert!(!shows(cx), "the plugin switch hides the entry");

    set_plugin(cx, PluginId::CompressExcel, true);
    cx.update(|_, cx| {
        SettingsStore::global(cx).update(cx, |s, cx| {
            s.update(|st| st.menu_hidden = vec!["compress_excel".into()], cx);
        });
    });
    cx.run_until_parked();
    assert!(
        !shows(cx),
        "the right-click menu hide switch still hides the entry"
    );

    cx.update(|_, cx| {
        SettingsStore::global(cx).update(cx, |s, cx| {
            s.update(|st| st.menu_hidden.clear(), cx);
        });
    });
    cx.run_until_parked();
    assert!(shows(cx), "shown again once the hide switch is off");
}

/// With the plugin off, the menu command does nothing even if called; a panel opened while the
/// plugin was on submits nothing once it is off.
#[gpui::test]
fn compress_excel_does_not_run_when_the_plugin_is_off(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\books", vec![file("report.xlsx", 1000)]);
    let (ws, cx) = setup_workspace(cx, Arc::clone(&fs), r"C:\books");
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &view, "load", loaded(r"C:\books"));

    // The panel opens while the plugin is on.
    right_click(&view, cx, Some(0));
    run_command(&view, cx, MenuCommand::CompressExcel);
    frames(cx);
    let dialog = ws
        .update(cx, |ws, _| ws.compress_excel_for_test())
        .expect("the options panel opens");

    // Turning the plugin off while the panel is open: its submit runs nothing and closes.
    set_plugin(cx, PluginId::CompressExcel, false);
    dialog.update(cx, CompressExcelDialog::submit_for_test);
    cx.run_until_parked();
    assert!(
        ws.update(cx, |ws, _| ws.compress_excel_for_test())
            .is_none(),
        "the panel closes with the choice"
    );
    assert!(
        view.update(cx, |v, _| v.extract_jobs.is_empty()),
        "no compression job started"
    );

    // The menu command itself does nothing while the plugin is off.
    right_click(&view, cx, Some(0));
    run_command(&view, cx, MenuCommand::CompressExcel);
    frames(cx);
    assert!(
        ws.update(cx, |ws, _| ws.compress_excel_for_test())
            .is_none(),
        "no panel opens with the plugin off"
    );
    assert!(view.update(cx, |v, _| v.extract_jobs.is_empty()));
}

// ───────────────────────── Convert image ─────────────────────────

/// "Convert format" follows the plugin switch; the right-click menu hide switch still applies
/// when the plugin is on; the command runs nothing while the plugin is off.
#[gpui::test]
fn convert_image_menu_and_command_follow_the_plugin(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\pics", vec![file("a.png", 100)]);
    let (view, cx) = setup(cx, fs, Arc::new(FakeShell::default()), r"C:\pics");
    cx.simulate_resize(gpui::size(gpui::px(1200.), gpui::px(800.)));
    wait_until(cx, &view, "load", loaded(r"C:\pics"));

    let submenu_label = t!("menu.convert_image").into_owned();
    let shows = |cx: &mut VisualTestContext| {
        let labels = menu_for(&view, cx, &["a.png"]).expect("the item menu opens");
        let has_entry = labels.iter().any(|l| l.starts_with(submenu_label.as_str()));
        let has_submenu = view.update(cx, |v, _| {
            v.context_menu
                .as_ref()
                .and_then(|m| m.own_submenu_for_test(&submenu_label))
                .is_some()
        });
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        assert_eq!(has_entry, has_submenu, "entry and submenu agree");
        has_entry
    };
    assert!(shows(cx), "on by default");

    set_plugin(cx, PluginId::ConvertImage, false);
    assert!(!shows(cx), "the plugin switch hides the submenu");

    // The command does nothing while the plugin is off.
    let _ = menu_for(&view, cx, &["a.png"]);
    run_command(&view, cx, MenuCommand::ConvertImage(ConvertFormat::Jpeg));
    frames(cx);
    assert!(view.update(cx, |v, _| v.extract_jobs.is_empty()));
    assert_eq!(view.update(cx, |v, _| v.error.clone()), None);
    assert_eq!(
        view.update(cx, |v, _| view_names(v)),
        ["a.png"],
        "nothing was written"
    );
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();

    set_plugin(cx, PluginId::ConvertImage, true);
    cx.update(|_, cx| {
        SettingsStore::global(cx).update(cx, |s, cx| {
            s.update(|st| st.menu_hidden = vec!["convert_image".into()], cx);
        });
    });
    cx.run_until_parked();
    assert!(
        !shows(cx),
        "the right-click menu hide switch still hides the entry"
    );

    cx.update(|_, cx| {
        SettingsStore::global(cx).update(cx, |s, cx| {
            s.update(|st| st.menu_hidden.clear(), cx);
        });
    });
    cx.run_until_parked();
    assert!(shows(cx), "shown again once the hide switch is off");
}
