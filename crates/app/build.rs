//! Build info and Windows resources.
//!
//! - Version, channel, commit and update source come from env vars set by `cargo xtask build`;
//!   unset means a dev build. `build_info.rs` reads them with `env!`.
//!   - `ARKE_VERSION`: full version (`0.2.0`, `0.2.0-rc.1`, `0.2.0-nightly.20261110`), defaults to
//!     the Cargo version
//!   - `ARKE_CHANNEL`: `stable`, `rc`, `nightly`; defaults to `dev`
//!   - `ARKE_COMMIT`: short commit hash; defaults to asking git
//!   - `ARKE_RELEASES_REPO`: GitHub repo with releases (`owner/name`); empty disables update checks
//!   - `ARKE_RELEASES_MIRROR`: prefix of the update-asset mirror (`https://…/releases`);
//!     empty means GitHub only (`update_mirror.rs`)
//! - Icon and file version info (`arke.rc` template). The icon is generated from SVG by
//!   `cargo run -p genicon`.

#![allow(
    clippy::panic,
    reason = "A failing build script should panic; cargo shows the message and stops"
)]

use std::path::{Path, PathBuf};

fn env_or(name: &str, default: impl FnOnce() -> String) -> String {
    println!("cargo:rerun-if-env-changed={name}");
    std::env::var(name)
        .ok()
        .filter(|v| !v.trim().is_empty())
        .unwrap_or_else(default)
}

fn git_commit() -> String {
    std::process::Command::new("git")
        .args(["rev-parse", "--short=8", "HEAD"])
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map_or_default(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
}

/// What's new in an RC or nightly build: its changes aren't in the changelogs yet, so the
/// pending changesets go into `OUT_DIR/pending_changesets.txt` (separated by a U+001E line) for
/// `whats_new.rs`. Stable and dev builds get an empty file.
fn pending_changesets(manifest: &std::path::Path, channel: &str) {
    let dir = manifest.join("../../.changeset");
    println!("cargo:rerun-if-changed={}", dir.display());
    let mut texts: Vec<(PathBuf, String)> = Vec::new();
    if matches!(channel, "rc" | "nightly")
        && let Ok(entries) = std::fs::read_dir(&dir)
    {
        for path in entries.flatten().map(|e| e.path()) {
            let changeset = path.extension().is_some_and(|e| e == "md")
                && path.file_name().is_some_and(|n| n != "README.md");
            if changeset && let Ok(text) = std::fs::read_to_string(&path) {
                texts.push((path, text));
            }
        }
    }
    texts.sort();
    let joined: Vec<String> = texts.into_iter().map(|(_, t)| t).collect();
    let out = PathBuf::from(std::env::var("OUT_DIR").unwrap_or_default());
    if let Err(e) = std::fs::write(
        out.join("pending_changesets.txt"),
        joined.join("\n\u{1e}\n"),
    ) {
        panic!("writing pending_changesets.txt: {e}");
    }
}

/// DLLs that only the window (graphics, text, accessibility, networking, devices) needs are
/// loaded on first use instead of at start. A short-lived `arke.exe` that only hands a folder to
/// the running Arke (Win+E, opening a folder from another program, `--api`) then skips them.
/// A delayed load that fails is an exception that ends the process, so what is here must be
/// there or never called:
/// - Core DLLs every Windows has (graphics, text, window manager, common controls, crypto,
///   sockets, devices, shell properties, process and version info, multimedia): Windows can't
///   run without them.
/// - Optional ones that a stripped install can lack: `uiautomationcore.dll` (checked where GPUI
///   sets up accessibility, `third_party/gpui-pre-windows`), `winhttp.dll`, `mpr.dll`,
///   `netapi32.dll`, `cldapi.dll` and `rstrtmgr.dll`. Their callers ask
///   `win_dll::system_dll` first and turn the feature off when it is missing.
const DELAY_LOADED: &[&str] = &[
    "d3d11.dll",
    "dxgi.dll",
    "dcomp.dll",
    "dwrite.dll",
    "dwmapi.dll",
    "uiautomationcore.dll",
    "winhttp.dll",
    "winmm.dll",
    "setupapi.dll",
    "cfgmgr32.dll",
    "rstrtmgr.dll",
    "netapi32.dll",
    "mpr.dll",
    "cldapi.dll",
    "crypt32.dll",
    "secur32.dll",
    "ws2_32.dll",
    "comctl32.dll",
    "propsys.dll",
    "psapi.dll",
    "userenv.dll",
    "version.dll",
];

fn delay_load() {
    if std::env::var("CARGO_CFG_TARGET_ENV").as_deref() != Ok("msvc") {
        return;
    }
    for dll in DELAY_LOADED {
        println!("cargo:rustc-link-arg-bin=arke=/DELAYLOAD:{dll}");
    }
    println!("cargo:rustc-link-arg-bin=arke=delayimp.lib");
}

/// The checkout's git directory: `.git` itself, or in a linked worktree the folder its `.git` file
/// names (`gitdir: ...`), which holds that worktree's own HEAD. `None` outside a checkout (a source
/// archive).
fn git_dir(root: &Path) -> Option<PathBuf> {
    let dot = root.join(".git");
    if dot.is_dir() {
        return Some(dot);
    }
    let text = std::fs::read_to_string(&dot).ok()?;
    let dir = PathBuf::from(text.strip_prefix("gitdir:")?.trim());
    Some(if dir.is_absolute() {
        dir
    } else {
        root.join(dir)
    })
}

/// Where the branches are: the git directory itself, or for a linked worktree the main checkout's,
/// named by its `commondir` file.
fn common_dir(git: &Path) -> PathBuf {
    std::fs::read_to_string(git.join("commondir")).map_or_else(
        |_| git.to_path_buf(),
        |common| {
            let common = PathBuf::from(common.trim());
            if common.is_absolute() {
                common
            } else {
                git.join(common)
            }
        },
    )
}

fn main() {
    // Arke uses Windows APIs throughout: say so up front instead of failing deep in the build.
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        println!(
            "cargo::error=Arke builds for Windows only for now. See \"Will there be a Linux or \
             macOS version?\" in the README: https://github.com/XiaM-Admin/XArke#faq"
        );
        return;
    }
    let manifest = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap_or_default());
    let version = env_or("ARKE_VERSION", || {
        std::env::var("CARGO_PKG_VERSION").unwrap_or_default()
    });
    let channel = env_or("ARKE_CHANNEL", || "dev".into());
    let arch = target_arch();
    packs_catalog(arch, &channel);
    vlc_payload(&channel, arch);
    pdfium_payload(&channel, arch);
    let commit = env_or("ARKE_COMMIT", git_commit);
    let repo = env_or("ARKE_RELEASES_REPO", String::new);
    let mirror = env_or("ARKE_RELEASES_MIRROR", String::new);
    println!("cargo:rustc-env=ARKE_VERSION={version}");
    println!("cargo:rustc-env=ARKE_CHANNEL={channel}");
    println!("cargo:rustc-env=ARKE_COMMIT={commit}");
    println!("cargo:rustc-env=ARKE_RELEASES_REPO={repo}");
    println!("cargo:rustc-env=ARKE_RELEASES_MIRROR={mirror}");
    // Rerun on a new commit so dev builds don't show a stale hash. A path that doesn't exist would
    // rerun the script on every build, so outside a checkout nothing is watched.
    if let Some(git) = git_dir(&manifest.join("../..")) {
        println!("cargo:rerun-if-changed={}", git.join("HEAD").display());
        // On a branch a commit moves only that branch's ref. Watching every branch would rerun the
        // script whenever another worktree of the same repository commits.
        if let Some(branch) = std::fs::read_to_string(git.join("HEAD"))
            .ok()
            .and_then(|head| head.strip_prefix("ref:").map(|r| r.trim().to_owned()))
        {
            let common = common_dir(&git);
            let loose = common.join(&branch);
            let packed = common.join("packed-refs");
            if loose.exists() {
                println!("cargo:rerun-if-changed={}", loose.display());
            } else if packed.exists() {
                println!("cargo:rerun-if-changed={}", packed.display());
            }
        }
    }

    pending_changesets(&manifest, &channel);
    delay_load();

    println!("cargo:rerun-if-changed=arke.rc");
    println!("cargo:rerun-if-changed=assets/brand/arke.ico");
    // `rust_i18n::i18n!` reads the translations at compile time.
    println!("cargo:rerun-if-changed=locales");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    // File versions are four numbers only: 0.2.0-rc.1 -> 0,2,0,0
    let numbers: Vec<u32> = version
        .split(['-', '+'])
        .next()
        .unwrap_or_default()
        .split('.')
        .map(|n| n.parse().unwrap_or(0))
        .chain(std::iter::repeat(0))
        .take(4)
        .collect();
    let file_version = numbers
        .iter()
        .map(u32::to_string)
        .collect::<Vec<_>>()
        .join(",");
    let icon = manifest.join("assets/brand/arke.ico");
    let template = std::fs::read_to_string(manifest.join("arke.rc"))
        .unwrap_or_else(|err| panic!("cannot read arke.rc: {err}"));
    let rc = template
        .replace("@ICON@", &icon.display().to_string().replace('\\', "/"))
        .replace("@FILEVERSION@", &file_version)
        .replace("@VERSION@", &version);
    let out = PathBuf::from(std::env::var("OUT_DIR").unwrap_or_default()).join("arke.rc");
    std::fs::write(&out, rc).unwrap_or_else(|err| panic!("cannot write {}: {err}", out.display()));
    embed_resource::compile(&out, embed_resource::NONE)
        .manifest_optional()
        .unwrap_or_else(|err| panic!("cannot compile Windows resource arke.rc: {err}"));
}

fn target_arch() -> &'static str {
    match std::env::var("CARGO_CFG_TARGET_ARCH").as_deref() {
        Ok("aarch64") => "arm64",
        Ok("x86_64") => "x64",
        other => panic!("unsupported engine architecture: {other:?}"),
    }
}

/// Embeds the capability catalog (`crates/app/assets/packs/<arch>/catalog.json`): the packs a
/// release expects, with their URLs and archive hashes. The payloads themselves are no longer
/// pulled into the executable unless `ARKE_EMBED_PAYLOADS` asks for the old full build.
fn packs_catalog(arch: &str, channel: &str) {
    println!("cargo::rustc-check-cfg=cfg(arke_pack_catalog)");
    let manifest =
        std::path::PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap_or_default());
    let catalog = manifest
        .join("assets")
        .join("packs")
        .join(arch)
        .join("catalog.json");
    println!("cargo:rerun-if-changed={}", catalog.display());
    let ready = catalog
        .metadata()
        .is_ok_and(|meta| meta.is_file() && meta.len() > 0);
    let distribution = channel != "dev" || std::env::var("PROFILE").as_deref() == Ok("release");
    assert!(
        ready || !distribution,
        "distribution requires a capability catalog at {}; run `cargo xtask packs`",
        catalog.display()
    );
    if ready {
        println!("cargo:rustc-env=ARKE_PACKS_CATALOG={}", catalog.display());
        println!("cargo:rustc-cfg=arke_pack_catalog");
    }
}

fn embeds_payloads(channel: &str) -> bool {
    channel == "dev" || std::env::var_os("ARKE_EMBED_PAYLOADS").is_some()
}

fn vlc_payload(channel: &str, arch: &str) {
    println!("cargo::rustc-check-cfg=cfg(arke_vlc_payload)");
    println!("cargo:rustc-env=ARKE_VLC_ARCH={arch}");
    let manifest =
        std::path::PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap_or_default());
    let payload = manifest
        .join("assets")
        .join("vlc")
        .join(arch)
        .join("payload.zip");
    println!("cargo:rerun-if-changed={}", payload.display());
    let bundled = payload
        .metadata()
        .is_ok_and(|meta| meta.is_file() && meta.len() > 0);
    // A release without the old full build downloads this pack on first use; only an explicit
    // `ARKE_EMBED_PAYLOADS` (or a development build) keeps it in the exe.
    if bundled && embeds_payloads(channel) {
        println!("cargo:rustc-cfg=arke_vlc_payload");
    }
}

fn pdfium_payload(channel: &str, arch: &str) {
    println!("cargo::rustc-check-cfg=cfg(arke_pdfium_payload)");
    println!("cargo:rustc-env=ARKE_PDFIUM_ARCH={arch}");
    let manifest =
        std::path::PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap_or_default());
    let payload = manifest
        .join("assets")
        .join("pdfium")
        .join(arch)
        .join("payload.zip");
    println!("cargo:rerun-if-changed={}", payload.display());
    let bundled = payload
        .metadata()
        .is_ok_and(|meta| meta.is_file() && meta.len() > 0);
    if bundled && embeds_payloads(channel) {
        println!("cargo:rustc-cfg=arke_pdfium_payload");
    }
}
