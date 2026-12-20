//! 官方云端插件（Compress Excel / Convert Image）的端到端测试：把 `plugins/` 工作区构建出的
//! 真实 `plugin.toml` + `plugin.wasm` 打成 `.xarke-plugin`，经 `PluginStore` 本地侧载并通过
//! `PluginService` 运行真实 WASM，验证与旧内置功能行为等价。

use super::*;

use std::fmt::Write as _;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::{Duration, UNIX_EPOCH};

use arke_plugins::{FileRef, PluginError, SelectionItem};
use zip::write::SimpleFileOptions;

const COMPRESS_ID: &str = "official.compress-excel";
const CONVERT_ID: &str = "official.convert-image";

/// 官方插件源码目录（其中 `plugin.wasm` 由 `cd plugins && cargo build --release --target wasm32-wasip2` 产出）。
fn official_plugin_dir(dir_name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
        .join("plugins")
        .join(dir_name)
}

/// 把插件目录里的真实清单与组件打成 `.xarke-plugin` 并经 `PluginStore` 本地安装。
fn install_official(service: &crate::plugins::PluginService, dir_name: &str, id: &str) {
    let dir = official_plugin_dir(dir_name);
    let manifest = std::fs::read_to_string(dir.join("plugin.toml")).unwrap_or_else(|e| {
        panic!(
            "读取 {} 失败：{e}（请确认官方插件产物已构建）",
            dir.display()
        )
    });
    let wasm = std::fs::read(dir.join("plugin.wasm")).unwrap_or_else(|e| {
        panic!(
            "读取 {} 失败：{e}；先运行 `cd plugins && cargo build --release --target wasm32-wasip2` 并复制 plugin.wasm",
            dir.display()
        )
    });
    let mut zip = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    let opts =
        SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated);
    zip.start_file("plugin.toml", opts).unwrap();
    zip.write_all(manifest.as_bytes()).unwrap();
    zip.start_file("plugin.wasm", opts).unwrap();
    zip.write_all(&wasm).unwrap();
    let bytes = zip.finish().unwrap().into_inner();
    let staged = service.store().stage_package(&bytes).expect("stage package");
    service
        .store()
        .with_install_lock(id, || {
            service
                .store()
                .install(staged, arke_plugins::PluginSource::Local, "")
        })
        .expect("install official plugin");
}

/// 构造一个最小 `.xlsx` 包：各部分以 Stored 方式打包，重写为 Deflate(9) 后一定变小。
fn minimal_xlsx(rows: usize) -> Vec<u8> {
    const S: &str = "http://schemas.openxmlformats.org/spreadsheetml/2006/main";
    const REL: &str = "http://schemas.openxmlformats.org/officeDocument/2006/relationships";
    const PKG: &str = "http://schemas.openxmlformats.org/package/2006/relationships";
    const CT: &str = "http://schemas.openxmlformats.org/package/2006/content-types";
    let mut data = String::new();
    for row in 1..=rows {
        writeln!(
            data,
            r#"<row r="{row}"><c r="A{row}"><v>{row}</v></c></row>"#
        )
        .expect("write row");
    }
    let sheet = format!(
        r#"<?xml version="1.0" encoding="UTF-8"?><worksheet xmlns="{S}" xmlns:r="{REL}"><sheetData>{data}</sheetData></worksheet>"#
    );
    let workbook = format!(
        r#"<?xml version="1.0"?><workbook xmlns="{S}" xmlns:r="{REL}"><sheets><sheet name="S1" sheetId="1" r:id="rId1"/></sheets></workbook>"#
    );
    let workbook_rels = format!(
        r#"<?xml version="1.0"?><Relationships xmlns="{PKG}"><Relationship Id="rId1" Type="{REL}/worksheet" Target="worksheets/sheet1.xml"/></Relationships>"#
    );
    let root = format!(
        r#"<?xml version="1.0"?><Relationships xmlns="{PKG}"><Relationship Id="rId1" Type="{REL}/officeDocument" Target="xl/workbook.xml"/></Relationships>"#
    );
    let types = format!(
        r#"<?xml version="1.0"?><Types xmlns="{CT}"><Default Extension="xml" ContentType="application/xml"/><Override PartName="/xl/workbook.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.sheet.main+xml"/><Override PartName="/xl/sharedStrings.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.sharedStrings+xml"/><Override PartName="/xl/worksheets/sheet1.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.worksheet+xml"/></Types>"#
    );
    let strings = format!(r#"<?xml version="1.0"?><sst xmlns="{S}"></sst>"#);
    let styles = format!(r#"<?xml version="1.0"?><styleSheet xmlns="{S}"/>"#);
    let parts: Vec<(&str, &[u8])> = vec![
        ("_rels/.rels", root.as_bytes()),
        ("[Content_Types].xml", types.as_bytes()),
        ("xl/workbook.xml", workbook.as_bytes()),
        ("xl/_rels/workbook.xml.rels", workbook_rels.as_bytes()),
        ("xl/sharedStrings.xml", strings.as_bytes()),
        ("xl/styles.xml", styles.as_bytes()),
        ("xl/worksheets/sheet1.xml", sheet.as_bytes()),
    ];
    let mut zip = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    let opts = SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
    for (name, bytes) in parts {
        zip.start_file(name, opts).unwrap();
        zip.write_all(bytes).unwrap();
    }
    zip.finish().unwrap().into_inner()
}

/// 把磁盘上的文件包装成宿主传给插件的 `FileRef`。
fn file_ref(path: &Path) -> FileRef {
    let canonical = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let metadata = std::fs::metadata(&canonical).expect("metadata");
    let mtime = metadata
        .modified()
        .ok()
        .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_secs());
    FileRef {
        path: canonical.to_string_lossy().into_owned(),
        name: canonical
            .file_name()
            .map_or_else(String::new, |n| n.to_string_lossy().into_owned()),
        size: metadata.len(),
        mtime,
        is_dir: metadata.is_dir(),
    }
}

fn init_service(cx: &mut TestAppContext) -> (tempfile::TempDir, crate::plugins::PluginService) {
    let tmp = tempfile::tempdir().unwrap();
    cx.update(|cx| {
        crate::plugins::PluginService::init(Some(tmp.path().to_path_buf()), cx);
    });
    let service = cx
        .update(|cx| crate::plugins::PluginService::global(cx))
        .expect("plugin service");
    (tmp, service)
}

fn form_fields(
    service: &crate::plugins::PluginService,
    plugin_id: &str,
    action_id: &str,
) -> Vec<arke_plugins::manifest::FormField> {
    let (_, fields) = service
        .action_definition(plugin_id, action_id)
        .expect("action definition");
    fields
}

#[gpui::test]
#[allow(
    clippy::too_many_lines,
    reason = "one end-to-end scenario walks a real package through every compress action"
)]
fn official_compress_excel_plugin_runs_from_real_package(cx: &mut TestAppContext) {
    let (_store_tmp, service) = init_service(cx);
    install_official(&service, "compress-excel", COMPRESS_ID);

    let work = tempfile::tempdir().unwrap();
    let path = work.path().join("book.xlsx");
    let original = minimal_xlsx(40);
    std::fs::write(&path, &original).unwrap();

    // 清单匹配：只有单个 .xlsx 才出现该动作。
    let selection = [SelectionItem::new(false, &path)];
    let actions = service.matching_actions(&selection, &[]);
    assert!(
        actions
            .iter()
            .any(|a| a.plugin_id == COMPRESS_ID && a.action_id == "compress"),
        "{actions:?}"
    );
    let other = work.path().join("notes.txt");
    std::fs::write(&other, b"x").unwrap();
    assert!(service
        .matching_actions(&[SelectionItem::new(false, &other)], &[])
        .is_empty());
    assert!(service
        .matching_actions(
            &[
                SelectionItem::new(false, &path),
                SelectionItem::new(false, &other)
            ],
            &[]
        )
        .is_empty());

    // 声明式表单：档位 / 质量 / PNG 转 JPEG / 保留隐藏表 / 保留 .bak。
    let fields = form_fields(&service, COMPRESS_ID, "compress");
    let ids: Vec<&str> = fields.iter().map(|f| f.id.as_str()).collect();
    assert_eq!(
        ids,
        ["tier", "quality", "png_to_jpeg", "keep_hidden", "keep_backup"]
    );
    let form = arke_plugins::ext::validate_form(&fields, &[("tier".into(), "balanced".into())])
        .expect("form validates");
    let cap = service.capability_for(COMPRESS_ID, std::iter::once(path.as_path()));
    let cancel = Arc::new(AtomicBool::new(false));

    // 1) 变小：替换原文件，原文件留在 .bak 中，返回文本含前后体积。
    let text = service
        .run_action_blocking(
            COMPRESS_ID,
            "compress",
            &[file_ref(&path)],
            &form,
            &cap,
            Duration::from_secs(30),
            &cancel,
        )
        .expect("compression succeeds");
    assert!(text.contains("book.xlsx"), "{text}");
    assert!(text.contains("smaller"), "{text}");
    let after = std::fs::read(&path).unwrap();
    assert!(after.len() < original.len(), "{} vs {}", after.len(), original.len());
    let backup = work.path().join("book.xlsx.bak");
    assert!(backup.is_file(), "the original is kept as .bak");
    assert_eq!(std::fs::read(&backup).unwrap(), original);
    let leftovers: Vec<String> = std::fs::read_dir(work.path())
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|name| name.ends_with(".partial"))
        .collect();
    assert!(leftovers.is_empty(), "{leftovers:?}");

    // 2) 未变小（输出与输入等大）：不写回、不新增备份。
    let text = service
        .run_action_blocking(
            COMPRESS_ID,
            "compress",
            &[file_ref(&path)],
            &form,
            &cap,
            Duration::from_secs(30),
            &cancel,
        )
        .expect("second run succeeds");
    assert!(text.contains("already optimal"), "{text}");
    assert_eq!(std::fs::read(&path).unwrap(), after);
    let backups: Vec<String> = std::fs::read_dir(work.path())
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|name| name.starts_with("book.xlsx.bak"))
        .collect();
    assert_eq!(backups.len(), 1, "{backups:?}");

    // 3) 非 zip：报错且原文件不变。
    let junk = work.path().join("junk.xlsx");
    std::fs::write(&junk, b"this is not a workbook").unwrap();
    let junk_cap = service.capability_for(COMPRESS_ID, std::iter::once(junk.as_path()));
    let error = service
        .run_action_blocking(
            COMPRESS_ID,
            "compress",
            &[file_ref(&junk)],
            &form,
            &junk_cap,
            Duration::from_secs(30),
            &cancel,
        )
        .unwrap_err();
    assert!(
        matches!(error, PluginError::Guest(_)),
        "unexpected error: {error:?}"
    );
    assert!(
        error.to_string().contains("not a readable Excel workbook"),
        "{error}"
    );
    assert_eq!(std::fs::read(&junk).unwrap(), b"this is not a workbook");

    // 4) keep_backup=false：替换但不保留 .bak。
    let no_bak = work.path().join("nobak.xlsx");
    std::fs::write(&no_bak, minimal_xlsx(30)).unwrap();
    let no_bak_form =
        arke_plugins::ext::validate_form(&fields, &[("keep_backup".into(), "false".into())])
            .expect("form validates");
    let no_bak_cap = service.capability_for(COMPRESS_ID, std::iter::once(no_bak.as_path()));
    service
        .run_action_blocking(
            COMPRESS_ID,
            "compress",
            &[file_ref(&no_bak)],
            &no_bak_form,
            &no_bak_cap,
            Duration::from_secs(30),
            &cancel,
        )
        .expect("compression without backup succeeds");
    assert!(!work.path().join("nobak.xlsx.bak").exists());

    // 5) 取消：大工作簿在 epoch 心跳处被中断，文件保持原样。
    let big = work.path().join("big.xlsx");
    let big_original = minimal_xlsx(30_000);
    std::fs::write(&big, &big_original).unwrap();
    let big_cap = service.capability_for(COMPRESS_ID, std::iter::once(big.as_path()));
    let cancelled = Arc::new(AtomicBool::new(true));
    let error = service
        .run_action_blocking(
            COMPRESS_ID,
            "compress",
            &[file_ref(&big)],
            &form,
            &big_cap,
            Duration::from_secs(30),
            &cancelled,
        )
        .unwrap_err();
    assert!(
        matches!(error, PluginError::Cancelled(_)),
        "expected cancel, got {error:?}"
    );
    assert_eq!(std::fs::read(&big).unwrap(), big_original);
    assert!(!work.path().join("big.xlsx.bak").exists());
}

#[gpui::test]
#[allow(
    clippy::too_many_lines,
    reason = "one end-to-end scenario covers matching, batch conversion, collisions and errors"
)]
fn official_convert_image_plugin_converts_batches_and_avoids_collisions(cx: &mut TestAppContext) {
    let (_store_tmp, service) = init_service(cx);
    install_official(&service, "convert-image", CONVERT_ID);

    let work = tempfile::tempdir().unwrap();
    let alpha = work.path().join("alpha.png");
    let beta = work.path().join("beta.png");
    std::fs::write(&alpha, png_bytes(8, 6)).unwrap();
    std::fs::write(&beta, png_bytes(5, 5)).unwrap();
    // 同名目标已存在：alpha.jpg 不能被覆盖，新文件应避让成 `alpha (2).jpg`。
    let alpha_jpg = work.path().join("alpha.jpg");
    std::fs::write(&alpha_jpg, b"existing jpg").unwrap();

    // 清单匹配：6 个目标格式都在同一个「Convert Image」子菜单下，非图片不匹配。
    let selection = [SelectionItem::new(false, &alpha)];
    let actions = service.matching_actions(&selection, &[]);
    let ids: Vec<&str> = actions
        .iter()
        .filter(|a| a.plugin_id == CONVERT_ID)
        .map(|a| a.action_id.as_str())
        .collect();
    assert_eq!(ids, ["bmp", "ico", "jpeg", "png", "tiff", "webp"]);
    assert!(actions
        .iter()
        .all(|a| a.group.as_deref() == Some("Convert Image")));
    let notes_path = work.path().join("notes.txt");
    std::fs::write(&notes_path, b"text").unwrap();
    assert!(service
        .matching_actions(&[SelectionItem::new(false, &notes_path)], &[])
        .is_empty());

    // 无表单字段。
    let (label, fields) = service
        .action_definition(CONVERT_ID, "jpeg")
        .expect("jpeg action definition");
    assert_eq!(label, "JPEG");
    assert!(fields.is_empty());

    let cancel = Arc::new(AtomicBool::new(false));
    let files = [file_ref(&alpha), file_ref(&beta)];
    let cap = service.capability_for(CONVERT_ID, [alpha.as_path(), beta.as_path()]);
    // 多选批量转换为 JPEG。
    let text = service
        .run_action_blocking(
            CONVERT_ID,
            "jpeg",
            &files,
            &[],
            &cap,
            Duration::from_secs(30),
            &cancel,
        )
        .expect("jpeg batch succeeds");
    assert!(text.contains("Converted 2 image(s) to JPEG"), "{text}");
    assert_eq!(std::fs::read(&alpha_jpg).unwrap(), b"existing jpg");
    let renamed = work.path().join("alpha (2).jpg");
    assert!(renamed.is_file(), "collision avoided with a numbered name");
    let beta_jpg = work.path().join("beta.jpg");
    assert!(beta_jpg.is_file());
    let alpha_out = image::open(&renamed).expect("valid JPEG output");
    assert_eq!((alpha_out.width(), alpha_out.height()), (8, 6));
    let beta_out = image::open(&beta_jpg).expect("valid JPEG output");
    assert_eq!((beta_out.width(), beta_out.height()), (5, 5));

    // 多种目标格式：同一张图可转 WebP / BMP / ICO / TIFF，以及 JPEG 再转 PNG。
    for action in ["webp", "bmp", "ico", "tiff"] {
        let text = service
            .run_action_blocking(
                CONVERT_ID,
                action,
                &[file_ref(&alpha)],
                &[],
                &cap,
                Duration::from_secs(30),
                &cancel,
            )
            .expect("format conversion succeeds");
        assert!(text.contains("Converted 1 image(s)"), "{action}: {text}");
    }
    assert!(work.path().join("alpha.webp").is_file());
    assert!(work.path().join("alpha.bmp").is_file());
    assert!(work.path().join("alpha.ico").is_file());
    assert!(work.path().join("alpha.tiff").is_file());
    let jpg_cap = service.capability_for(CONVERT_ID, std::iter::once(beta_jpg.as_path()));
    service
        .run_action_blocking(
            CONVERT_ID,
            "png",
            &[file_ref(&beta_jpg)],
            &[],
            &jpg_cap,
            Duration::from_secs(30),
            &cancel,
        )
        .expect("jpeg to png succeeds");
    assert!(work.path().join("beta (2).png").is_file());

    // 已是目标格式：跳过且不写出新文件。
    let before: Vec<String> = std::fs::read_dir(work.path())
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    let text = service
        .run_action_blocking(
            CONVERT_ID,
            "jpeg",
            &[file_ref(&beta_jpg)],
            &[],
            &jpg_cap,
            Duration::from_secs(30),
            &cancel,
        )
        .expect("already converted is skipped");
    assert!(text.contains("Nothing to convert"), "{text}");
    let after: Vec<String> = std::fs::read_dir(work.path())
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(before.len(), after.len());

    // 损坏图片：报错并带上文件名，不留下半成品。
    let broken = work.path().join("broken.png");
    std::fs::write(&broken, b"not a picture").unwrap();
    let broken_cap = service.capability_for(CONVERT_ID, std::iter::once(broken.as_path()));
    let error = service
        .run_action_blocking(
            CONVERT_ID,
            "jpeg",
            &[file_ref(&broken)],
            &[],
            &broken_cap,
            Duration::from_secs(30),
            &cancel,
        )
        .unwrap_err();
    assert!(matches!(error, PluginError::Guest(_)), "{error:?}");
    assert!(error.to_string().contains("broken.png"), "{error}");
    assert!(!work.path().join("broken.jpg").exists());

    // 多选中一张损坏、一张正常：正常的仍转换成功，摘要提到失败项。
    let partial = work.path().join("partial.png");
    std::fs::write(&partial, png_bytes(3, 3)).unwrap();
    let mixed_cap = service.capability_for(
        CONVERT_ID,
        [broken.as_path(), partial.as_path()],
    );
    let text = service
        .run_action_blocking(
            CONVERT_ID,
            "bmp",
            &[file_ref(&broken), file_ref(&partial)],
            &[],
            &mixed_cap,
            Duration::from_secs(30),
            &cancel,
        )
        .expect("one failure does not stop the rest");
    assert!(text.contains("Converted 1 image(s)"), "{text}");
    assert!(text.contains("1 failed"), "{text}");
    assert!(work.path().join("partial.bmp").is_file());
    assert!(!work.path().join("broken.bmp").exists());
}