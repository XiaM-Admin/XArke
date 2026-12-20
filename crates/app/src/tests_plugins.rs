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

// ───────────────────────── Cloud plugin platform ─────────────────────────

/// 打开设置并切到「插件」分类。
fn open_plugins_settings(ws: &Entity<Workspace>, cx: &mut VisualTestContext) {
    cx.dispatch_action(crate::workspace::OpenSettings);
    cx.run_until_parked();
    ws.update(cx, |ws, cx| {
        ws.settings_category_for_test(&t!("settings.plugins"), cx);
    });
    cx.run_until_parked();
}

/// 一个最小 `.xarke-plugin` 包（plugin.toml + 占位 plugin.wasm）。
fn plugin_package_bytes(id: &str, version: &str) -> Vec<u8> {
    use std::io::Write as _;
    let mut zip = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    let opts = zip::write::SimpleFileOptions::default()
        .compression_method(zip::CompressionMethod::Deflated);
    zip.start_file("plugin.toml", opts).unwrap();
    let manifest = format!(
        "[plugin]\nid = \"{id}\"\nname = \"Sample\"\nversion = \"{version}\"\napi_version = \"1\"\n\n[permissions]\nstorage = true\nnotify = true\n"
    );
    zip.write_all(manifest.as_bytes()).unwrap();
    zip.start_file("plugin.wasm", opts).unwrap();
    zip.write_all(b"\0asm").unwrap();
    zip.finish().unwrap().into_inner()
}

#[gpui::test]
fn settings_plugins_page_has_tabs_and_actions(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\s", vec![file("a.txt", 1)]);
    let (ws, cx) = setup_workspace(cx, fs, r"C:\s");
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &view, "load", loaded(r"C:\s"));
    cx.simulate_resize(gpui::size(gpui::px(1200.), gpui::px(700.)));
    open_plugins_settings(&ws, cx);
    for id in [
        "plugin-tab-builtin",
        "plugin-tab-installed",
        "plugin-tab-market",
        "plugin-load-local",
        "plugin-manage-sources",
    ] {
        assert!(cx.debug_bounds(id).is_some(), "{id} is drawn");
    }
    let bounds = cx
        .debug_bounds("plugin-tab-installed")
        .expect("installed tab");
    cx.simulate_click(bounds.center(), gpui::Modifiers::none());
    cx.run_until_parked();
    assert!(
        cx.debug_bounds("plugin-video_preview").is_none(),
        "built-in switches are on the built-in tab only"
    );
    let bounds = cx.debug_bounds("plugin-tab-market").expect("market tab");
    cx.simulate_click(bounds.center(), gpui::Modifiers::none());
    cx.run_until_parked();
    assert!(cx.debug_bounds("plugin-refresh").is_some());
    let bounds = cx.debug_bounds("plugin-tab-builtin").expect("builtin tab");
    cx.simulate_click(bounds.center(), gpui::Modifiers::none());
    cx.run_until_parked();
    assert!(cx.debug_bounds("plugin-video_preview").is_some());
}

#[gpui::test]
fn plugin_sources_dialog_adds_toggles_and_removes_sources(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\s", vec![file("a.txt", 1)]);
    let (ws, cx) = setup_workspace(cx, fs, r"C:\s");
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &view, "load", loaded(r"C:\s"));
    cx.simulate_resize(gpui::size(gpui::px(1200.), gpui::px(700.)));
    open_plugins_settings(&ws, cx);

    let bounds = cx
        .debug_bounds("plugin-manage-sources")
        .expect("sources button");
    cx.simulate_click(bounds.center(), gpui::Modifiers::none());
    cx.run_until_parked();
    assert_eq!(
        ws.read_with(cx, |ws, _| ws.plugin_dialog_kind_for_test()),
        Some("sources")
    );
    assert!(cx.debug_bounds("plugin-sources-dialog").is_some());

    // 空名字：被拒，错误留在对话框里。
    let bounds = cx.debug_bounds("plugin-source-add").expect("add button");
    cx.simulate_click(bounds.center(), gpui::Modifiers::none());
    cx.run_until_parked();
    assert!(settings(cx).plugin_sources.is_empty());
    assert_eq!(
        ws.read_with(cx, |ws, _| ws.plugin_dialog_kind_for_test()),
        Some("sources")
    );

    let (name, url, key) = ws
        .read_with(cx, |ws, _| ws.plugin_source_inputs_for_test())
        .expect("source inputs");
    name.update(cx, |input, cx| input.set_text("Example", cx));
    url.update(cx, |input, cx| {
        input.set_text("https://plugins.example.com/v1/", cx);
    });
    // 非 minisign 公钥：被拒。
    key.update(cx, |input, cx| input.set_text("not-a-key", cx));
    let bounds = cx.debug_bounds("plugin-source-add").expect("add button");
    cx.simulate_click(bounds.center(), gpui::Modifiers::none());
    cx.run_until_parked();
    assert!(settings(cx).plugin_sources.is_empty());

    // 清空公钥（未签名源）：接受，并去掉 URL 尾部斜杠。
    key.update(cx, |input, cx| input.set_text("", cx));
    let bounds = cx.debug_bounds("plugin-source-add").expect("add button");
    cx.simulate_click(bounds.center(), gpui::Modifiers::none());
    cx.run_until_parked();
    let s = settings(cx);
    assert_eq!(s.plugin_sources.len(), 1);
    assert_eq!(s.plugin_sources[0].name, "Example");
    assert_eq!(s.plugin_sources[0].base_url, "https://plugins.example.com/v1");
    assert!(s.plugin_sources[0].enabled);
    assert!(s.plugin_sources[0].public_keys.is_empty());

    // 切换启用态，再移除。
    let bounds = cx
        .debug_bounds("plugin-source-toggle-0")
        .expect("toggle button");
    cx.simulate_click(bounds.center(), gpui::Modifiers::none());
    cx.run_until_parked();
    assert!(!settings(cx).plugin_sources[0].enabled);
    let bounds = cx
        .debug_bounds("plugin-source-remove-0")
        .expect("remove button");
    cx.simulate_click(bounds.center(), gpui::Modifiers::none());
    cx.run_until_parked();
    assert!(settings(cx).plugin_sources.is_empty());

    // Esc 关闭对话框，设置页仍在。
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    assert_eq!(
        ws.read_with(cx, |ws, _| ws.plugin_dialog_kind_for_test()),
        None
    );
    assert!(cx.debug_bounds("plugin-tab-builtin").is_some());
}

#[gpui::test]
fn plugin_local_package_asks_for_permissions_then_installs_and_uninstalls(
    cx: &mut TestAppContext,
) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\s", vec![file("a.txt", 1)]);
    let (ws, cx) = setup_workspace(cx, fs, r"C:\s");
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &view, "load", loaded(r"C:\s"));
    cx.simulate_resize(gpui::size(gpui::px(1200.), gpui::px(700.)));

    let tmp = tempfile::tempdir().unwrap();
    cx.update(|_, cx| {
        crate::plugins::PluginService::init(Some(tmp.path().to_path_buf()), cx);
    });
    let service = cx
        .update(|_, cx| crate::plugins::PluginService::global(cx))
        .expect("plugin service");
    let pkg = tmp.path().join("com.arke.sample-1.0.0.xarke-plugin");
    std::fs::write(&pkg, plugin_package_bytes("com.arke.sample", "1.0.0")).unwrap();
    let prepared = service.prepare_local_zip_blocking(&pkg).expect("staged");
    assert!(prepared.new_permissions.contains(&"storage".to_owned()));

    open_plugins_settings(&ws, cx);
    ws.update_in(cx, |ws, window, cx| {
        ws.handle_prepared_install_for_test(prepared, true, window, cx);
    });
    cx.run_until_parked();
    assert_eq!(
        ws.read_with(cx, |ws, _| ws.plugin_dialog_kind_for_test()),
        Some("consent")
    );
    assert!(cx.debug_bounds("plugin-consent-dialog").is_some());
    assert!(cx.debug_bounds("plugin-consent-confirm").is_some());

    // 确认安装：落盘、关闭对话框。
    let bounds = cx
        .debug_bounds("plugin-consent-confirm")
        .expect("confirm button");
    cx.simulate_click(bounds.center(), gpui::Modifiers::none());
    cx.run_until_parked();
    assert_eq!(
        ws.read_with(cx, |ws, _| ws.plugin_dialog_kind_for_test()),
        None
    );
    let installed = service.installed();
    assert_eq!(installed.len(), 1);
    assert_eq!(installed[0].id, "com.arke.sample");
    assert_eq!(installed[0].version, "1.0.0");
    assert_eq!(installed[0].source, arke_plugins::PluginSource::Local);
    assert!(installed[0].granted.contains(&"storage".to_owned()));

    // 已安装标签列出启用 / 卸载按钮。
    let bounds = cx
        .debug_bounds("plugin-tab-installed")
        .expect("installed tab");
    cx.simulate_click(bounds.center(), gpui::Modifiers::none());
    cx.run_until_parked();
    assert!(cx.debug_bounds("plugin-toggle-com.arke.sample").is_some());

    let bounds = cx
        .debug_bounds("plugin-uninstall-com.arke.sample")
        .expect("uninstall button");
    cx.simulate_click(bounds.center(), gpui::Modifiers::none());
    cx.run_until_parked();
    assert_eq!(
        ws.read_with(cx, |ws, _| ws.plugin_dialog_kind_for_test()),
        Some("uninstall")
    );
    let bounds = cx
        .debug_bounds("plugin-uninstall-confirm")
        .expect("confirm uninstall");
    cx.simulate_click(bounds.center(), gpui::Modifiers::none());
    cx.run_until_parked();
    assert!(service.installed().is_empty());
    assert_eq!(
        ws.read_with(cx, |ws, _| ws.plugin_dialog_kind_for_test()),
        None
    );
}

#[gpui::test]
fn plugin_market_tab_lists_entries_with_install_action(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\s", vec![file("a.txt", 1)]);
    let (ws, cx) = setup_workspace(cx, fs, r"C:\s");
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &view, "load", loaded(r"C:\s"));
    cx.simulate_resize(gpui::size(gpui::px(1200.), gpui::px(700.)));

    let tmp = tempfile::tempdir().unwrap();
    cx.update(|_, cx| {
        crate::plugins::PluginService::init(Some(tmp.path().to_path_buf()), cx);
    });
    let service = cx
        .update(|_, cx| crate::plugins::PluginService::global(cx))
        .expect("plugin service");
    service.set_market_for_test(vec![crate::plugins::MarketEntry {
        plugin: arke_plugins::RegistryPlugin {
            id: "com.arke.sample".to_owned(),
            name: "Sample".to_owned(),
            description: "demo".to_owned(),
            author: "arke".to_owned(),
            versions: vec![arke_plugins::RegistryVersion {
                version: "1.0.0".to_owned(),
                min_api_version: Some("1".to_owned()),
                max_api_version: Some("1".to_owned()),
                package: String::new(),
                sha256: "a".repeat(64),
                size: 4,
            }],
        },
        source: arke_plugins::Source::official(&[]),
    }]);

    open_plugins_settings(&ws, cx);
    let bounds = cx.debug_bounds("plugin-tab-market").expect("market tab");
    cx.simulate_click(bounds.center(), gpui::Modifiers::none());
    cx.run_until_parked();
    assert!(
        cx.debug_bounds("plugin-install-com.arke.sample").is_some(),
        "the market entry offers an install action"
    );
}

// ───────────────────────── Extension points: actions & previews ─────────────────────────

/// 动作测试组件：导出 `arke:plugin/actions@1.0.0` 的 `run-action`，恒返回 ok("done")。
const fn action_ok_wat() -> &'static str {
    r#"(component
  (core module $m
    (memory (export "memory") 1)
    (data (i32.const 16) "done")
    (global $heap (mut i32) (i32.const 32768))
    (func (export "cabi_realloc") (param i32 i32 i32 i32) (result i32)
      (local $p i32)
      global.get $heap
      i32.const 7
      i32.add
      i32.const -8
      i32.and
      local.set $p
      local.get $p
      local.get 3
      i32.add
      global.set $heap
      local.get $p
    )
    (func (export "run-action") (param i32 i32 i32 i32 i32 i32) (result i32)
      (i32.store (i32.const 4096) (i32.const 0))
      (i32.store (i32.const 4100) (i32.const 16))
      (i32.store (i32.const 4104) (i32.const 4))
      (i32.const 4096)
    )
    (func (export "cabi_post_run-action") (param i32))
  )
  (core instance $i (instantiate $m))
  (alias core export $i "memory" (core memory $memory))
  (alias core export $i "cabi_realloc" (core func $realloc))
  (type $file-ref (record (field "path" string) (field "name" string) (field "size" u64) (field "mtime" u64) (field "is-dir" bool)))
  (type $pair (tuple string string))
  (type $run-return (result string (error string)))
  (type $run-func (func (param "action-id" string) (param "files" (list $file-ref)) (param "form-values" (list $pair)) (result $run-return)))
  (alias core export $i "run-action" (core func $core-run))
  (alias core export $i "cabi_post_run-action" (core func $post))
  (func $run (type $run-func) (canon lift (core func $core-run) (memory $memory) (realloc $realloc) string-encoding=utf8 (post-return $post)))
  (instance $iface
    (export "file-ref" (type $file-ref))
    (export "run-action" (func $run))
  )
  (export "arke:plugin/actions@1.0.0" (instance $iface))
)"#
}

/// 死循环动作组件：`run-action` 永不返回，用于取消中断测试。
const fn action_loop_wat() -> &'static str {
    r#"(component
  (core module $m
    (memory (export "memory") 1)
    (global $heap (mut i32) (i32.const 32768))
    (func (export "cabi_realloc") (param i32 i32 i32 i32) (result i32)
      (local $p i32)
      global.get $heap
      i32.const 7
      i32.add
      i32.const -8
      i32.and
      local.set $p
      local.get $p
      local.get 3
      i32.add
      global.set $heap
      local.get $p
    )
    (func (export "run-action") (param i32 i32 i32 i32 i32 i32) (result i32)
      (loop $l (br $l))
      (i32.const 0)
    )
    (func (export "cabi_post_run-action") (param i32))
  )
  (core instance $i (instantiate $m))
  (alias core export $i "memory" (core memory $memory))
  (alias core export $i "cabi_realloc" (core func $realloc))
  (type $file-ref (record (field "path" string) (field "name" string) (field "size" u64) (field "mtime" u64) (field "is-dir" bool)))
  (type $pair (tuple string string))
  (type $run-return (result string (error string)))
  (type $run-func (func (param "action-id" string) (param "files" (list $file-ref)) (param "form-values" (list $pair)) (result $run-return)))
  (alias core export $i "run-action" (core func $core-run))
  (alias core export $i "cabi_post_run-action" (core func $post))
  (func $run (type $run-func) (canon lift (core func $core-run) (memory $memory) (realloc $realloc) string-encoding=utf8 (post-return $post)))
  (instance $iface
    (export "file-ref" (type $file-ref))
    (export "run-action" (func $run))
  )
  (export "arke:plugin/actions@1.0.0" (instance $iface))
)"#
}

/// 预览测试组件：导出 `arke:plugin/preview@1.0.0`，返回文本预览（text "hi"）。
const fn preview_text_wat() -> &'static str {
    r#"(component
  (core module $m
    (memory (export "memory") 1)
    (data (i32.const 16) "text")
    (data (i32.const 32) "T")
    (data (i32.const 48) "hi")
    (global $heap (mut i32) (i32.const 32768))
    (func (export "cabi_realloc") (param i32 i32 i32 i32) (result i32)
      (local $p i32)
      global.get $heap
      i32.const 7
      i32.add
      i32.const -8
      i32.and
      local.set $p
      local.get $p
      local.get 3
      i32.add
      global.set $heap
      local.get $p
    )
    (func (export "render-preview") (param i32 i32 i32 i32 i64 i64 i32 i32 i32) (result i32)
      (i32.store (i32.const 4096) (i32.const 0))
      (i32.store (i32.const 4100) (i32.const 16))
      (i32.store (i32.const 4104) (i32.const 4))
      (i32.store (i32.const 4108) (i32.const 32))
      (i32.store (i32.const 4112) (i32.const 1))
      (i32.store8 (i32.const 4116) (i32.const 1))
      (i32.store (i32.const 4120) (i32.const 48))
      (i32.store (i32.const 4124) (i32.const 2))
      (i32.store8 (i32.const 4128) (i32.const 0))
      (i32.store8 (i32.const 4140) (i32.const 0))
      (i32.const 4096)
    )
    (func (export "cabi_post_render-preview") (param i32))
  )
  (core instance $i (instantiate $m))
  (alias core export $i "memory" (core memory $memory))
  (alias core export $i "cabi_realloc" (core func $realloc))
  (type $file-ref (record (field "path" string) (field "name" string) (field "size" u64) (field "mtime" u64) (field "is-dir" bool)))
  (type $preview-output (record (field "kind" string) (field "title" string) (field "text" (option string)) (field "svg" (option string)) (field "png" (option (list u8)))))
  (type $preview-return (result $preview-output (error string)))
  (type $preview-func (func (param "file" $file-ref) (param "width" u32) (param "height" u32) (result $preview-return)))
  (alias core export $i "render-preview" (core func $core-preview))
  (alias core export $i "cabi_post_render-preview" (core func $post))
  (func $preview (type $preview-func) (canon lift (core func $core-preview) (memory $memory) (realloc $realloc) string-encoding=utf8 (post-return $post)))
  (instance $iface
    (export "file-ref" (type $file-ref))
    (export "preview-output" (type $preview-output))
    (export "render-preview" (func $preview))
  )
  (export "arke:plugin/preview@1.0.0" (instance $iface))
)"#
}

/// 动作插件清单：子菜单分组动作（Optimize）与带声明式表单的单选动作（Greet）。
fn action_manifest() -> &'static str {
    r#"[plugin]
id = "com.arke.act"
name = "Act"
version = "1.0.0"
api_version = "1"

[permissions]
fs_read_selected = true
notify = true

[contributions.actions.optimize]
label = "Optimize txt"
group = "Plugin Tools"
extensions = ["txt"]

[contributions.actions.greet]
label = "Greet"
extensions = ["txt"]
min_selection = 1
max_selection = 1

[[contributions.actions.greet.form]]
id = "who"
label = "Who"
kind = "text"
required = true
"#
}

/// 预览插件清单：`fallback` 兜底 `.foo`。
fn preview_manifest() -> &'static str {
    r#"[plugin]
id = "com.arke.prev"
name = "Prev"
version = "1.0.0"
api_version = "1"

[contributions.preview]
label = "Sample preview"
extensions = ["foo"]
priority = "fallback"
"#
}

/// 以临时目录初始化插件服务并返回句柄（保持 tempdir 存活）。
fn init_plugin_service(
    cx: &mut VisualTestContext,
) -> (tempfile::TempDir, crate::plugins::PluginService) {
    let tmp = tempfile::tempdir().unwrap();
    cx.update(|_, cx| {
        crate::plugins::PluginService::init(Some(tmp.path().to_path_buf()), cx);
    });
    let service = cx
        .update(|_, cx| crate::plugins::PluginService::global(cx))
        .expect("plugin service");
    (tmp, service)
}

/// 把 `manifest + wasm` 打成 `.xarke-plugin` 并以本地来源安装。
fn install_plugin(
    service: &crate::plugins::PluginService,
    id: &str,
    manifest: &str,
    wasm: &[u8],
) {
    use std::io::Write as _;
    let mut zip = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    let opts = zip::write::SimpleFileOptions::default()
        .compression_method(zip::CompressionMethod::Deflated);
    zip.start_file("plugin.toml", opts).unwrap();
    zip.write_all(manifest.as_bytes()).unwrap();
    zip.start_file("plugin.wasm", opts).unwrap();
    zip.write_all(wasm).unwrap();
    let bytes = zip.finish().unwrap().into_inner();
    let staged = service.store().stage_package(&bytes).expect("stage");
    service
        .store()
        .with_install_lock(id, || {
            service
                .store()
                .install(staged, arke_plugins::PluginSource::Local, "")
        })
        .expect("install");
}

/// 等待 OpCenter 里出现指定状态的 `op.plugin_action` 任务。
fn wait_for_action_job(
    cx: &mut VisualTestContext,
    what: &str,
    pred: impl Fn(&crate::op_center::JobState) -> bool,
) {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    loop {
        cx.run_until_parked();
        let hit = cx.update(|_, cx| {
            crate::op_center::OpCenter::jobs(cx)
                .iter()
                .any(|job| job.verb == "op.plugin_action" && pred(&job.state))
        });
        if hit {
            return;
        }
        assert!(std::time::Instant::now() < deadline, "timed out: {what}");
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
}

#[gpui::test]
fn plugin_action_menu_item_follows_selection_and_enabled_state(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\s", vec![file("a.txt", 1), file("b.png", 1)]);
    let (ws, cx) = setup_workspace(cx, fs, r"C:\s");
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &view, "load", loaded(r"C:\s"));
    let (_tmp, service) = init_plugin_service(cx);
    install_plugin(
        &service,
        "com.arke.act",
        action_manifest(),
        &wat::parse_str(action_ok_wat()).expect("wat"),
    );

    // 匹配文件：出现子菜单分组与一级动作（子菜单标签带 ` ›` 后缀）。
    let labels = menu_for(&view, cx, &["a.txt"]).expect("menu opens");
    assert!(
        labels.iter().any(|l| l.starts_with("Plugin Tools")),
        "{labels:?}"
    );
    assert!(labels.iter().any(|l| l == "Greet"), "{labels:?}");
    // 不匹配文件：插件项不出现。
    let labels = menu_for(&view, cx, &["b.png"]).expect("menu opens");
    assert!(
        !labels
            .iter()
            .any(|l| l == "Greet" || l.starts_with("Plugin Tools")),
        "{labels:?}"
    );

    // 禁用插件：菜单项立即消失；重新启用后恢复。
    service.store().set_enabled("com.arke.act", false).unwrap();
    let labels = menu_for(&view, cx, &["a.txt"]).expect("menu opens");
    assert!(!labels.iter().any(|l| l == "Greet"), "{labels:?}");
    service.store().set_enabled("com.arke.act", true).unwrap();
    let labels = menu_for(&view, cx, &["a.txt"]).expect("menu opens");
    assert!(labels.iter().any(|l| l == "Greet"), "{labels:?}");
}

#[gpui::test]
fn plugin_action_form_validates_and_runs_in_background(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\s", vec![file("a.txt", 1)]);
    let (ws, cx) = setup_workspace(cx, fs, r"C:\s");
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &view, "load", loaded(r"C:\s"));
    let (_tmp, service) = init_plugin_service(cx);
    install_plugin(
        &service,
        "com.arke.act",
        action_manifest(),
        &wat::parse_str(action_ok_wat()).expect("wat"),
    );

    // 动作按 ID 排序：0 = greet（带表单），1 = optimize。
    let _ = menu_for(&view, cx, &["a.txt"]).expect("menu opens");
    run_command(&view, cx, MenuCommand::PluginAction(0));
    cx.run_until_parked();
    assert!(
        cx.debug_bounds("plugin-form-dialog").is_some(),
        "the declarative form dialog opens"
    );
    let dialog = ws
        .update(cx, |ws, _| ws.plugin_form_for_test())
        .expect("form dialog entity");
    assert_eq!(dialog.read_with(cx, |d, _| d.title_for_test().to_owned()), "Greet");

    // 必填为空：提交被拒，错误留在弹窗内。
    let bounds = cx.debug_bounds("plugin-form-submit").expect("submit");
    cx.simulate_click(bounds.center(), gpui::Modifiers::none());
    cx.run_until_parked();
    assert!(dialog.read_with(cx, |d, _| d.error_for_test().is_some()));
    assert!(cx.debug_bounds("plugin-form-dialog").is_some());

    // 填上值后提交：弹窗关闭，后台执行完成写入 OpCenter。
    let input = dialog
        .read_with(cx, |d, _| d.input_for_test(0))
        .expect("text input");
    input.update(cx, |input, cx| input.set_text("world", cx));
    let bounds = cx.debug_bounds("plugin-form-submit").expect("submit");
    cx.simulate_click(bounds.center(), gpui::Modifiers::none());
    cx.run_until_parked();
    assert!(
        cx.debug_bounds("plugin-form-dialog").is_none(),
        "dialog closes on submit"
    );
    wait_for_action_job(cx, "action job done", |state| {
        matches!(state, crate::op_center::JobState::Done { .. })
    });
}

#[gpui::test]
fn plugin_action_cancel_interrupts_running_wasm(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\s", vec![file("a.txt", 1)]);
    let (ws, cx) = setup_workspace(cx, fs, r"C:\s");
    let view = ws.update(cx, |ws, _| ws.active_view().clone());
    wait_until(cx, &view, "load", loaded(r"C:\s"));
    let (_tmp, service) = init_plugin_service(cx);
    let manifest = r#"[plugin]
id = "com.arke.spin"
name = "Spin"
version = "1.0.0"
api_version = "1"

[contributions.actions.spin]
label = "Spin forever"
extensions = ["txt"]
"#;
    install_plugin(
        &service,
        "com.arke.spin",
        manifest,
        &wat::parse_str(action_loop_wat()).expect("wat"),
    );

    // 无表单动作：点击即后台执行。
    let _ = menu_for(&view, cx, &["a.txt"]).expect("menu opens");
    run_command(&view, cx, MenuCommand::PluginAction(0));
    cx.run_until_parked();
    // 等任务登记到 OpCenter 后点取消：WASM 在下个 epoch 被中断，任务以 Cancelled 结束。
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    loop {
        cx.run_until_parked();
        let started = cx.update(|_, cx| {
            crate::op_center::OpCenter::jobs(cx)
                .iter()
                .find(|job| job.verb == "op.plugin_action")
                .map(|job| {
                    job.progress
                        .cancel
                        .store(true, std::sync::atomic::Ordering::Relaxed);
                })
                .is_some()
        });
        if started {
            break;
        }
        assert!(std::time::Instant::now() < deadline, "job did not start");
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    wait_for_action_job(cx, "action job cancelled", |state| {
        matches!(state, crate::op_center::JobState::Cancelled)
    });
}

#[gpui::test]
fn plugin_preview_renders_text_for_matching_files_and_falls_back(cx: &mut TestAppContext) {
    let fs = FakeFs::new();
    fs.insert_dir(r"C:\s", vec![file("a.foo", 1), file("b.bar", 1)]);
    let shell = Arc::new(FakeShell::default());
    let (view, cx) = setup(cx, fs, Arc::clone(&shell), r"C:\s");
    cx.simulate_resize(gpui::size(gpui::px(1200.), gpui::px(800.)));
    wait_until(cx, &view, "load", loaded(r"C:\s"));
    set_preview_pane(cx, true);
    let (_tmp, service) = init_plugin_service(cx);
    install_plugin(
        &service,
        "com.arke.prev",
        preview_manifest(),
        &wat::parse_str(preview_text_wat()).expect("wat"),
    );

    // 匹配 `.foo`：原生无预览（Nothing）→ fallback 插件预览（Text）。
    cx.simulate_keystrokes("down");
    wait_until(cx, &view, "plugin text preview", |v| {
        matches!(body_of(v), Some(PreviewBody::Text { .. }))
    });
    // 不匹配 `.bar`：仍走默认预览。
    cx.simulate_keystrokes("down");
    wait_until(cx, &view, "native default preview", is_nothing);

    // 禁用插件后，`.foo` 回到默认预览。
    service.store().set_enabled("com.arke.prev", false).unwrap();
    cx.simulate_keystrokes("up");
    wait_until(cx, &view, "native default after disable", is_nothing);
}
