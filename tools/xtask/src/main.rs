//! Arke release tool: `cargo xtask <command>`.
//!
//! ```text
//! cargo xtask change <patch|minor|major> <text> --zh-TW <text> --zh-CN <text>
//!                                                 record a change (.changeset/*.md, knope format,
//!                                                 with the translations; see notes.rs)
//! cargo xtask status                              next version and pending changes
//! cargo xtask version                             bump version from changesets, write the three
//!                                                 changelogs (CHANGELOG.md, .zh-TW.md, .zh-CN.md)
//! cargo xtask release-version <stable|rc|nightly> [--number N]
//!                                                 print the version a build would get
//! cargo xtask i18n <status|missing|merge> ...     translation helper for the locale files (i18n.rs)
//! cargo xtask licenses                            regenerate THIRD_PARTY_LICENSES.md (cargo-about)
//! cargo xtask build <stable|rc|nightly> [--number N] [--arch x64|arm64]
//!                                                 package the exes into dist/ (exe, installer,
//!                                                 each with a .sha256, notes,
//!                                                 THIRD_PARTY_LICENSES.md)
//! cargo xtask publish <stable|rc|nightly> [--number N] [--arch x64|arm64] [--prebuilt]
//!                                                 build (or with --prebuilt take what is in dist/),
//!                                                 then upload to GitHub Releases (repo from
//!                                                 release.toml; needs GITHUB_TOKEN; curl), each
//!                                                 file Arke downloads signed with
//!                                                 MINISIGN_SECRET_KEY (.minisig)
//! cargo xtask mirror <version> [--from-github] [--bucket <name>] [--dry-run]
//!                                                 upload the update assets to the R2 update
//!                                                 mirror (needs the local cf CLI; from dist/
//!                                                 after a local publish, or --from-github after
//!                                                 the release workflow signed and published them)
//! cargo xtask sign-check                          check that MINISIGN_SECRET_KEY is the key whose
//!                                                 public half Arke has, without releasing
//! cargo xtask plugin-validate <dir>               check plugin.toml and compile plugin.wasm
//! cargo xtask plugin-pack <dir> [--out <dir>]     pack a .xarke-plugin zip (+ .sha256)
//! cargo xtask plugin-sign <pkg.xarke-plugin>      minisign-sign a plugin package (.minisig)
//! cargo xtask plugin-publish [--dry-run] [--bucket <name>]
//!                                                 build dist/plugins/v1/registry.json, sign it
//!                                                 and upload the plugin repository to R2 (cf)
//! ```
//!
//! Both architectures are built unless `--arch` picks one: `arke-<version>.exe` (x64) and
//! `arke-<version>-arm64.exe`, and with Inno Setup 6.7.4+ installed (or `ISCC` pointing at
//! `ISCC.exe`) their installers `arke-<version>[-arm64]-setup.exe` (`installer/arke.iss`).
//! `ARKE_REQUIRE_SETUP` makes a missing Inno Setup an error, as the release workflow wants. ARM64 needs the MSVC ARM64 build tools (Visual Studio component
//! "MSVC ARM64/ARM64EC build tools") and `rustup target add aarch64-pc-windows-msvc`.
//!
//! Versions: stable is the `Cargo.toml` version; RC is the version the pending changesets lead to
//! plus `-rc.N`; nightly is that version plus `-nightly.YYYYMMDD`. So 0.2.0-nightly < 0.2.0-rc.1
//! < 0.2.0, which is how the update check compares them.

#![allow(
    clippy::print_stdout,
    clippy::print_stderr,
    reason = "command-line tool: prints its output"
)]

use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};

use anyhow::{Context as _, Result, anyhow, bail, ensure};
use sha2::{Digest, Sha256};

use notes::{Bump, ChangeText, LANGS};

mod i18n;
#[allow(
    dead_code,
    reason = "the reading half is for Arke's What's new page (whats_new.rs)"
)]
mod notes;
mod plugins;

fn root() -> PathBuf {
    // tools/xtask -> workspace root
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(2)
        .map_or_else(|| PathBuf::from("."), Path::to_path_buf)
}

/// On 0.x a major change only bumps the minor version, as in Cargo.
const fn apply(bump: Bump, (major, minor, patch): (u64, u64, u64)) -> (u64, u64, u64) {
    match bump {
        Bump::Major if major == 0 => (0, minor + 1, 0),
        Bump::Major => (major + 1, 0, 0),
        Bump::Minor => (major, minor + 1, 0),
        Bump::Patch => (major, minor, patch + 1),
    }
}

/// One changeset.
struct Change {
    path: PathBuf,
    text: ChangeText,
}

fn changesets() -> Vec<Change> {
    let dir = root().join(".changeset");
    let Ok(entries) = std::fs::read_dir(&dir) else {
        return Vec::new();
    };
    let mut paths: Vec<PathBuf> = entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|e| e == "md"))
        .filter(|p| p.file_name().is_some_and(|n| n != "README.md"))
        .collect();
    paths.sort();
    paths
        .into_iter()
        .filter_map(|path| {
            let text = std::fs::read_to_string(&path).ok()?;
            ChangeText::parse(&text).map(|text| Change { path, text })
        })
        .collect()
}

/// Changesets missing a translation, as `file (languages)`.
fn untranslated(changes: &[Change]) -> Vec<String> {
    changes
        .iter()
        .filter_map(|c| {
            let missing: Vec<&str> = LANGS[1..]
                .iter()
                .copied()
                .filter(|l| !c.text.has(l))
                .collect();
            let name = c.path.file_name()?.to_string_lossy().into_owned();
            (!missing.is_empty()).then(|| format!("{name} ({})", missing.join(", ")))
        })
        .collect()
}

fn cargo_toml() -> PathBuf {
    root().join("Cargo.toml")
}

/// Workspace version (`[workspace.package] version`).
fn current_version() -> Result<(u64, u64, u64)> {
    let path = cargo_toml();
    let text =
        std::fs::read_to_string(&path).with_context(|| format!("reading {}", path.display()))?;
    let line = text
        .lines()
        .find(|l| l.trim_start().starts_with("version = \""))
        .context("no version found in Cargo.toml")?;
    parse_triple(line.split('"').nth(1).unwrap_or_default())
}

fn parse_triple(v: &str) -> Result<(u64, u64, u64)> {
    let mut parts = v.split('.').map(str::parse::<u64>);
    match (parts.next(), parts.next(), parts.next()) {
        (Some(Ok(a)), Some(Ok(b)), Some(Ok(c))) => Ok((a, b, c)),
        _ => bail!("unrecognized version: {v}"),
    }
}

fn fmt_triple((a, b, c): (u64, u64, u64)) -> String {
    format!("{a}.{b}.{c}")
}

/// Version the pending changesets lead to (patch if there are none).
fn next_version(changes: &[Change]) -> Result<(u64, u64, u64)> {
    let bump = changes
        .iter()
        .map(|c| c.text.bump)
        .max()
        .unwrap_or(Bump::Patch);
    Ok(apply(bump, current_version()?))
}

/// Today's date (UTC) as YYYYMMDD.
fn today() -> String {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let days = i64::try_from(secs / 86_400).unwrap_or(0);
    let (y, m, d) = civil(days);
    format!("{y:04}{m:02}{d:02}")
}

fn civil(days: i64) -> (i64, i64, i64) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (yoe + era * 400 + i64::from(m <= 2), m, d)
}

fn git(args: &[&str]) -> Option<String> {
    Command::new("git")
        .args(args)
        .current_dir(root())
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
}

/// `repo = "owner/name"` from `release.toml`: the GitHub repo that hosts releases.
fn releases_repo() -> String {
    std::fs::read_to_string(root().join("release.toml"))
        .unwrap_or_default()
        .lines()
        .filter(|l| !l.trim_start().starts_with('#'))
        .find_map(|l| {
            let (k, v) = l.split_once('=')?;
            (k.trim() == "repo").then(|| v.trim().trim_matches('"').to_string())
        })
        .unwrap_or_default()
}

/// Where release builds look for the update mirror (`update_mirror.rs`): the public base of the
/// R2 bucket `xarke`, which `cargo xtask mirror` fills under `releases/v<version>/`.
const RELEASES_MIRROR: &str = "https://xarke.180402.xyz/releases";

/// The mirror base baked into release builds; `ARKE_RELEASES_MIRROR` overrides it.
fn releases_mirror() -> String {
    std::env::var("ARKE_RELEASES_MIRROR")
        .ok()
        .filter(|v| !v.trim().is_empty())
        .unwrap_or_else(|| RELEASES_MIRROR.to_string())
        .trim()
        .to_string()
}

fn value_of(args: &[String], name: &str) -> Option<String> {
    args.windows(2).find(|w| w[0] == name).map(|w| w[1].clone())
}

/// Full license texts of everything in arke.exe, generated by cargo-about from `about.toml` and
/// `about.hbs`. The exe embeds it (Settings › About › Licenses) and each release carries it.
const LICENSES: &str = "THIRD_PARTY_LICENSES.md";

/// Regenerates `THIRD_PARTY_LICENSES.md` for the crates in arke.exe (offline: only the license
/// files in the local registry, so the output depends on nothing but `Cargo.lock`).
fn cmd_licenses() -> Result<()> {
    let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".into());
    // cargo-about reads `cargo metadata` for every platform, so crates a Windows build never
    // downloads (macOS-only ones) must be in the registry first; a fresh CI runner lacks them.
    let fetched = Command::new(&cargo)
        .args(["fetch", "--locked"])
        .current_dir(root())
        .status()
        .with_context(|| format!("running {cargo} fetch"))?;
    ensure!(fetched.success(), "cargo fetch failed");
    let status = Command::new(&cargo)
        .args([
            "about",
            "generate",
            "--locked",
            "--offline",
            "--fail",
            "-c",
            "about.toml",
            "-m",
            "crates/app/Cargo.toml",
            "-o",
            LICENSES,
            "about.hbs",
        ])
        .current_dir(root())
        .status()
        .with_context(|| format!("running {cargo} about"))?;
    ensure!(
        status.success(),
        "cargo about failed; install it with: cargo install cargo-about --locked --features cli"
    );
    println!("wrote {LICENSES}");
    Ok(())
}

/// Full version for this build.
fn release_version(channel: &str, args: &[String]) -> Result<String> {
    let changes = changesets();
    match channel {
        "stable" => {
            ensure!(
                changes.is_empty(),
                "{} unused changesets: run cargo xtask version before a stable release",
                changes.len()
            );
            Ok(fmt_triple(current_version()?))
        }
        "rc" => {
            let next = fmt_triple(next_version(&changes)?);
            // Not given: number of local v<version>-rc.* tags plus one.
            let number = if let Some(n) = value_of(args, "--number") {
                n.parse::<u32>()
                    .with_context(|| format!("invalid --number: {n}"))?
            } else {
                let tags = git(&["tag", "-l", &format!("v{next}-rc.*")]).unwrap_or_default();
                u32::try_from(tags.lines().count()).unwrap_or(0) + 1
            };
            Ok(format!("{next}-rc.{number}"))
        }
        "nightly" => Ok(format!(
            "{}-nightly.{}",
            fmt_triple(next_version(&changes)?),
            today()
        )),
        other => bail!("unknown channel: {other} (stable, rc, nightly)"),
    }
}

/// Release notes: this version's CHANGELOG section for stable, pending changesets for RC and
/// nightly.
fn release_notes(channel: &str, version: &str) -> String {
    if channel == "stable" {
        let changelog = std::fs::read_to_string(root().join("CHANGELOG.md")).unwrap_or_default();
        let head = format!("## {version}");
        if let Some(at) = changelog.find(&head) {
            let rest = &changelog[at + head.len()..];
            let end = rest.find("\n## ").unwrap_or(rest.len());
            return rest[..end].trim().to_string();
        }
        return String::new();
    }
    let changes = changesets();
    if changes.is_empty() {
        return "(No changes recorded for this build.)".into();
    }
    section(&changes, "en")
}

/// Lists changes grouped by major, minor and patch, in `lang`.
fn section(changes: &[Change], lang: &str) -> String {
    let texts: Vec<&ChangeText> = changes.iter().map(|c| &c.text).collect();
    notes::section(&texts, lang)
}

fn cmd_change(args: &[String]) -> Result<()> {
    const USAGE: &str =
        "usage: cargo xtask change <patch|minor|major> <summary> --zh-TW <text> --zh-CN <text>";
    let bump = args.first().and_then(|b| Bump::parse(b)).context(USAGE)?;
    // English words until the first --lang option; each option takes the next argument.
    let mut english = Vec::new();
    let mut translations: Vec<(&str, String)> = Vec::new();
    let mut rest = args[1..].iter();
    while let Some(arg) = rest.next() {
        match arg.strip_prefix("--") {
            Some(lang) => {
                let lang = LANGS[1..]
                    .iter()
                    .copied()
                    .find(|l| l.eq_ignore_ascii_case(lang))
                    .with_context(|| format!("unknown option --{lang}; {USAGE}"))?;
                let text = rest
                    .next()
                    .with_context(|| format!("--{lang} needs a text"))?;
                translations.push((lang, text.trim().to_string()));
            }
            None => english.push(arg.as_str()),
        }
    }
    let summary = english.join(" ");
    ensure!(!summary.trim().is_empty(), "a summary is required");
    let dir = root().join(".changeset");
    std::fs::create_dir_all(&dir).with_context(|| format!("creating {}", dir.display()))?;
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let slug: String = summary
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .take(24)
        .collect::<String>()
        .to_lowercase();
    let name = if slug.is_empty() {
        format!("{stamp}.md")
    } else {
        format!("{stamp}-{slug}.md")
    };
    let path = dir.join(name);
    let mut texts: Vec<(&str, &str)> = vec![("en", summary.trim())];
    texts.extend(translations.iter().map(|(l, t)| (*l, t.as_str())));
    std::fs::write(&path, ChangeText::to_file(bump, &texts))
        .with_context(|| format!("writing {}", path.display()))?;
    println!("recorded: {}", path.display());
    let missing: Vec<&str> = LANGS[1..]
        .iter()
        .copied()
        .filter(|l| !translations.iter().any(|(t, _)| t == l))
        .collect();
    if !missing.is_empty() {
        println!(
            "still to add before the release: {} (a <!-- lang --> block in the file)",
            missing.join(", ")
        );
    }
    Ok(())
}

fn cmd_status() -> Result<()> {
    let changes = changesets();
    let current = fmt_triple(current_version()?);
    let next = fmt_triple(next_version(&changes)?);
    println!("current version: {current}");
    println!(
        "these changes bump to: {next} ({} changesets)",
        changes.len()
    );
    if !changes.is_empty() {
        println!("\n{}", section(&changes, "en"));
    }
    let missing = untranslated(&changes);
    if !missing.is_empty() {
        println!("\nnot translated yet:\n  {}", missing.join("\n  "));
    }
    Ok(())
}

fn cmd_version() -> Result<()> {
    let changes = changesets();
    ensure!(
        !changes.is_empty(),
        "no changesets: record what changed with cargo xtask change first"
    );
    let missing = untranslated(&changes);
    ensure!(
        missing.is_empty(),
        "every changeset needs its zh-TW and zh-CN text (Arke shows the notes in the user's \
         language); missing:\n  {}",
        missing.join("\n  ")
    );
    let current = fmt_triple(current_version()?);
    let next = fmt_triple(next_version(&changes)?);
    // Cargo.toml: replace only the [workspace.package] line.
    let path = cargo_toml();
    let text =
        std::fs::read_to_string(&path).with_context(|| format!("reading {}", path.display()))?;
    let old = format!("version = \"{current}\"");
    ensure!(text.contains(&old), "{old} not found in Cargo.toml");
    std::fs::write(
        &path,
        text.replacen(&old, &format!("version = \"{next}\""), 1),
    )
    .with_context(|| format!("writing {}", path.display()))?;
    // The changelogs: newest version on top.
    let date = today();
    for lang in LANGS {
        let entry = format!(
            "## {next} ({}-{}-{})\n\n{}\n\n",
            &date[..4],
            &date[4..6],
            &date[6..],
            section(&changes, lang)
        );
        let changelog_path = root().join(notes::changelog_file(lang));
        let changelog = std::fs::read_to_string(&changelog_path)
            .unwrap_or_else(|_| notes::changelog_header(lang).into());
        std::fs::write(&changelog_path, with_entry(&changelog, &entry, lang))
            .with_context(|| format!("writing {}", changelog_path.display()))?;
    }
    for c in &changes {
        std::fs::remove_file(&c.path).with_context(|| format!("removing {}", c.path.display()))?;
    }
    println!(
        "{current} -> {next}: updated Cargo.toml and the changelogs, used {} changesets",
        changes.len()
    );
    println!("next: git commit, git tag v{next}, cargo xtask publish stable");
    Ok(())
}

/// `changelog` with `entry` above its newest version.
fn with_entry(changelog: &str, entry: &str, lang: &str) -> String {
    let (head, rest) = changelog
        .find("\n## ")
        .map_or((changelog, ""), |at| changelog.split_at(at + 1));
    let head = if head.trim().is_empty() {
        notes::changelog_header(lang)
    } else {
        head
    };
    format!("{}\n\n{entry}{rest}", head.trim_end())
}

/// A Windows architecture Arke ships for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Arch {
    /// `--arch` value
    name: &'static str,
    /// Rust target triple
    target: &'static str,
    /// Added to the exe name; the updater looks for its own (`update::ARCH_SUFFIX`)
    suffix: &'static str,
}

/// x64 first: it is uploaded first, so older x64 builds that take the first `arke-*.exe` asset
/// keep getting theirs.
const ARCHES: [Arch; 2] = [
    Arch {
        name: "x64",
        target: "x86_64-pc-windows-msvc",
        suffix: "",
    },
    Arch {
        name: "arm64",
        target: "aarch64-pc-windows-msvc",
        suffix: "-arm64",
    },
];

/// The architectures `--arch` asks for (all by default).
fn arches(args: &[String]) -> Result<Vec<Arch>> {
    match value_of(args, "--arch").as_deref() {
        None | Some("all") => Ok(ARCHES.to_vec()),
        Some(name) => ARCHES
            .iter()
            .find(|a| a.name == name)
            .map(|a| vec![*a])
            .with_context(|| format!("unknown --arch {name} (x64, arm64 or all)")),
    }
}

/// Release asset name of the exe for `arch`.
fn exe_name(version: &str, arch: Arch) -> String {
    format!("xarke-{version}{}.exe", arch.suffix)
}

/// Release asset name of the installer for `arch`.
fn setup_name(version: &str, arch: Arch) -> String {
    format!("xarke-{version}{}-setup.exe", arch.suffix)
}

/// Whether the one bridge release should also publish the pre-rename `arke-*` names, so copies
/// installed before the rename can still update themselves.
fn legacy_assets(args: &[String]) -> bool {
    args.iter().any(|arg| arg == "--legacy-assets")
}

/// The pre-rename name of a `xarke-*` asset, or `None` for anything else.
fn legacy_name(name: &str) -> Option<String> {
    name.strip_prefix("xarke-")
        .map(|rest| format!("arke-{rest}"))
}

/// Copies every `xarke-*` file in `packaged` to its `arke-*` name and writes that alias's own
/// `.sha256` (the sidecar names the file, so it cannot be shared).
fn add_legacy_assets(packaged: &mut Vec<PathBuf>) -> Result<()> {
    let mut aliases = Vec::new();
    for file in packaged.iter() {
        let Some(name) = file.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        let Some(alias_name) = legacy_name(name) else {
            continue;
        };
        let alias = file.with_file_name(&alias_name);
        std::fs::copy(file, &alias)
            .with_context(|| format!("copying {} to {}", file.display(), alias.display()))?;
        write_sha256(&alias)?;
        aliases.push(alias);
    }
    packaged.extend(aliases);
    Ok(())
}

/// Inno Setup's compiler: `ISCC`, or where its installer puts it.
fn iscc() -> Option<PathBuf> {
    if let Some(path) = std::env::var_os("ISCC") {
        return Some(PathBuf::from(path));
    }
    ["ProgramFiles(x86)", "ProgramFiles", "LOCALAPPDATA"]
        .iter()
        .filter_map(std::env::var_os)
        .map(|base| {
            let base = PathBuf::from(base);
            if base.ends_with("Local") {
                base.join("Programs")
            } else {
                base
            }
        })
        .map(|base| base.join("Inno Setup 6").join("ISCC.exe"))
        .find(|path| path.is_file())
}

/// Writes `<file>.sha256` next to `file` and returns the hash.
fn write_sha256(file: &Path) -> Result<(String, u64)> {
    let bytes = std::fs::read(file).with_context(|| format!("reading {}", file.display()))?;
    let hash = sha256_hex(&bytes);
    let name = file
        .file_name()
        .map_or_default(|n| n.to_string_lossy().into_owned());
    let sha_path = file.with_file_name(format!("{name}.sha256"));
    std::fs::write(&sha_path, format!("{hash}  {name}\n"))
        .with_context(|| format!("writing {}", sha_path.display()))?;
    Ok((hash, bytes.len() as u64))
}

/// The update signing key from `MINISIGN_SECRET_KEY` (an unencrypted minisign secret key, as
/// `minisign -G -W` writes it; the release workflow passes the repository secret). The public half
/// is built into Arke (`update_sig.rs`).
fn signing_key() -> Result<minisign::SecretKey> {
    let text = std::env::var("MINISIGN_SECRET_KEY")
        .ok()
        .filter(|t| !t.trim().is_empty())
        .context("MINISIGN_SECRET_KEY must be set: Arke only installs signed updates")?;
    secret_key_from(&text)
}

/// An unencrypted minisign secret key from its text: the whole file or the key line alone. Read
/// as bytes, not through `SecretKeyBox::into_secret_key`: that checks a checksum the minisign
/// crate leaves empty in the unencrypted keys it makes, so it took the right key for a wrong
/// password. Whether the key is the right one is checked by signing with it ([`check_key`]).
fn secret_key_from(text: &str) -> Result<minisign::SecretKey> {
    use base64::Engine as _;
    let line = text
        .lines()
        .map(str::trim)
        .rfind(|l| !l.is_empty() && !l.starts_with("untrusted comment:"))
        .context("MINISIGN_SECRET_KEY has no key line")?;
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(line)
        .map_err(|e| anyhow!("MINISIGN_SECRET_KEY isn't base64: {e}"))?;
    minisign::SecretKey::from_bytes(&bytes).map_err(|e| anyhow!("MINISIGN_SECRET_KEY: {e}"))
}

/// What a signature vouches for besides the bytes: the release asset name and the version, so a
/// signature can't stand for another file or an older version (`update_sig.rs` checks both).
fn trusted_comment(asset: &str, version: &str) -> String {
    format!("file:{asset} version:{version}")
}

/// Signs `file`, published as `asset`, into `dist/<asset>.minisig`; returns that path.
fn sign(file: &Path, asset: &str, version: &str, key: &minisign::SecretKey) -> Result<PathBuf> {
    let data = std::fs::File::open(file).with_context(|| format!("reading {}", file.display()))?;
    let signature = minisign::sign(
        None,
        key,
        data,
        Some(&trusted_comment(asset, version)),
        Some("arke update signature"),
    )
    .map_err(|e| anyhow!("signing {}: {e}", file.display()))?;
    // A key that isn't the one built into Arke would publish a release no Arke can update to.
    let keys = arke_keys()?;
    let checks = keys.iter().any(|key| {
        std::fs::File::open(file)
            .is_ok_and(|data| minisign::verify(key, &signature, data, true, false, false).is_ok())
    });
    ensure!(
        checks,
        "the signing key doesn't match the update keys in {UPDATE_KEYS_FILE}"
    );
    let path = root().join("dist").join(format!("{asset}.minisig"));
    std::fs::write(&path, signature.to_string())
        .with_context(|| format!("writing {}", path.display()))?;
    Ok(path)
}

/// Whether `key` signs what Arke's update keys accept: signs a few bytes in memory and checks
/// them. The release checks every file it signs too ([`sign`]); this answers before a release.
fn check_key(key: &minisign::SecretKey) -> Result<()> {
    const PROBE: &[u8] = b"arke update key check";
    let signature = minisign::sign(
        None,
        key,
        std::io::Cursor::new(PROBE),
        Some("arke key check"),
        None,
    )
    .map_err(|e| anyhow!("signing: {e}"))?;
    let checks = arke_keys()?.iter().any(|public| {
        minisign::verify(
            public,
            &signature,
            std::io::Cursor::new(PROBE),
            true,
            false,
            false,
        )
        .is_ok()
    });
    ensure!(
        checks,
        "the signing key doesn't match the update keys in {UPDATE_KEYS_FILE}"
    );
    Ok(())
}

/// `cargo xtask sign-check`: the CI secret against the keys built into Arke.
fn cmd_sign_check() -> Result<()> {
    check_key(&signing_key()?)?;
    println!("MINISIGN_SECRET_KEY matches the update key built into Arke");
    Ok(())
}

/// Where Arke's update public keys are (`KEYS`).
const UPDATE_KEYS_FILE: &str = "crates/app/src/update_sig.rs";

/// The update public keys built into Arke, read from its source.
fn arke_keys() -> Result<Vec<minisign::PublicKey>> {
    let source = std::fs::read_to_string(root().join(UPDATE_KEYS_FILE))
        .with_context(|| format!("reading {UPDATE_KEYS_FILE}"))?;
    let keys: Vec<minisign::PublicKey> = source
        .split('"')
        .filter(|part| part.starts_with("RW"))
        .filter_map(|part| minisign::PublicKey::from_base64(part).ok())
        .collect();
    ensure!(
        !keys.is_empty(),
        "no update keys found in {UPDATE_KEYS_FILE}"
    );
    Ok(keys)
}

/// Release asset name of the notes in `lang`: the English release notes, or the changelog in
/// another language (Arke shows the new version's part of it before updating).
fn notes_asset(version: &str, lang: &str) -> String {
    if lang == "en" {
        format!("xarke-{version}-notes.md")
    } else {
        format!("xarke-{version}-changelog.{lang}.md")
    }
}

/// Builds the installer around `exe` with Inno Setup; returns its path.
fn build_setup(iscc: &Path, version: &str, arch: Arch, exe: &Path, dist: &Path) -> Result<PathBuf> {
    let status = Command::new(iscc)
        .arg("/Q")
        .arg(format!("/DAppVersion={version}"))
        .arg(format!("/DArch={}", arch.name))
        .arg(format!("/DSourceExe={}", exe.display()))
        .arg(format!("/O{}", dist.display()))
        .arg(root().join("installer").join("arke.iss"))
        .status()
        .with_context(|| format!("running {}", iscc.display()))?;
    ensure!(status.success(), "Inno Setup failed");
    let setup = dist.join(setup_name(version, arch));
    ensure!(setup.is_file(), "{} was not made", setup.display());
    Ok(setup)
}

/// Packages release builds as dist/xarke-<version>[-arm64].exe and, with Inno Setup, the
/// installers, each with a .sha256, plus release notes. Returns (version, file paths).
fn cmd_build(args: &[String]) -> Result<(String, Vec<PathBuf>)> {
    let channel = args.first().map_or_default(String::as_str);
    let version = release_version(channel, args)?;
    // Before compiling: the exe embeds this file.
    cmd_licenses()?;
    let commit = git(&["rev-parse", "--short=8", "HEAD"]).unwrap_or_default();
    let repo = releases_repo();
    println!("building Arke {version} ({channel})...");
    let arches = arches(args)?;
    // Before compiling: the exe embeds the catalog for its architecture.
    for arch in &arches {
        cmd_packs(&["--arch".to_string(), arch.name.to_string()])?;
    }
    let target_dir = root().join("target").join("dist");
    let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".into());
    let mut command = Command::new(&cargo);
    command.args(["build", "--release", "-p", "arke-app", "--bin", "arke"]);
    for arch in &arches {
        command.args(["--target", arch.target]);
    }
    let status = command
        .env("CARGO_TARGET_DIR", &target_dir)
        .env("ARKE_VERSION", &version)
        .env("ARKE_CHANNEL", channel)
        .env("ARKE_COMMIT", &commit)
        .env("ARKE_RELEASES_REPO", &repo)
        .env("ARKE_RELEASES_MIRROR", releases_mirror())
        .current_dir(root())
        .status()
        .with_context(|| format!("running {cargo} build"))?;
    ensure!(status.success(), "build failed");
    let dist = root().join("dist");
    std::fs::create_dir_all(&dist).with_context(|| format!("creating {}", dist.display()))?;
    let mut packaged = Vec::new();
    for arch in arches {
        let file_name = exe_name(&version, arch);
        let exe = dist.join(&file_name);
        let built = target_dir
            .join(arch.target)
            .join("release")
            .join("arke.exe");
        std::fs::copy(&built, &exe)
            .with_context(|| format!("copying {} to {}", built.display(), exe.display()))?;
        let (hash, len) = write_sha256(&exe)?;
        println!(
            "done: {} ({:.1} MB, SHA-256 {hash})",
            exe.display(),
            len as f64 / 1_048_576.0
        );
        packaged.push(exe.clone());
        match iscc() {
            Some(iscc) => {
                let setup = build_setup(&iscc, &version, arch, &exe, &dist)?;
                let (hash, len) = write_sha256(&setup)?;
                println!(
                    "done: {} ({:.1} MB, SHA-256 {hash})",
                    setup.display(),
                    len as f64 / 1_048_576.0
                );
                packaged.push(setup);
            }
            None if std::env::var_os("ARKE_REQUIRE_SETUP").is_some() => {
                bail!("Inno Setup not found (install it or set ISCC)")
            }
            None => println!("(Inno Setup not found: no installer)"),
        }
        stage_packs(arch.name, &dist)?;
    }
    let notes_path = dist.join(format!("xarke-{version}.md"));
    std::fs::write(&notes_path, release_notes(channel, &version))
        .with_context(|| format!("writing {}", notes_path.display()))?;
    std::fs::copy(root().join(LICENSES), dist.join(LICENSES))
        .with_context(|| format!("copying {LICENSES} to {}", dist.display()))?;
    if legacy_assets(args) {
        add_legacy_assets(&mut packaged)?;
    }
    if repo.is_empty() {
        println!("(release.toml has no repo set: this build won't check for updates)");
    }
    Ok((version, packaged))
}

/// What `cargo xtask build` left in dist/ for this version: the exes `--arch` asks for. Lets CI
/// build and test without write access and publish in a separate job.
fn prebuilt(args: &[String]) -> Result<(String, Vec<PathBuf>)> {
    let channel = args.first().map_or_default(String::as_str);
    let version = release_version(channel, args)?;
    let dist = root().join("dist");
    let mut packaged = Vec::new();
    for arch in arches(args)? {
        let exe = dist.join(exe_name(&version, arch));
        ensure!(
            exe.is_file(),
            "{} not found: run cargo xtask build {channel} first",
            exe.display()
        );
        packaged.push(exe);
        let setup = dist.join(setup_name(&version, arch));
        if setup.is_file() {
            packaged.push(setup);
        } else {
            ensure!(
                std::env::var_os("ARKE_REQUIRE_SETUP").is_none(),
                "{} not found",
                setup.display()
            );
        }
    }
    ensure!(
        dist.join(LICENSES).is_file(),
        "{LICENSES} not found in {}",
        dist.display()
    );
    if legacy_assets(args) {
        add_legacy_assets(&mut packaged)?;
    }
    Ok((version, packaged))
}

/// Publishes to GitHub Releases: creates the v<version> release (RC and nightly marked as
/// pre-release) and uploads each exe with its .sha256, then the license texts.
fn cmd_publish(args: &[String]) -> Result<()> {
    let repo = releases_repo();
    ensure!(
        !repo.is_empty(),
        "release.toml has no repo set (the GitHub repo for releases, owner/name)"
    );
    let token = std::env::var("GITHUB_TOKEN")
        .ok()
        .context("GITHUB_TOKEN must be set (with write access to that repo)")?;
    let channel = args.first().cloned().unwrap_or_default();
    // Before creating the release: nothing goes out unsigned.
    let key = signing_key()?;
    let (version, packaged) = if args.iter().any(|a| a == "--prebuilt") {
        prebuilt(args)?
    } else {
        cmd_build(args)?
    };
    // The notes written with the build, so a prebuilt dist/ publishes what it was built with.
    let notes_path = root().join("dist").join(format!("xarke-{version}.md"));
    let notes = std::fs::read_to_string(&notes_path).unwrap_or_else(|_| {
        let notes = release_notes(&channel, &version);
        let _ = std::fs::write(&notes_path, &notes);
        notes
    });
    // Every file Arke downloads, with its name on the release and its signature.
    let mut uploads: Vec<(PathBuf, String)> = Vec::new();
    for file in &packaged {
        let name = file
            .file_name()
            .map_or_default(|n| n.to_string_lossy().into_owned());
        let sha = file.with_file_name(format!("{name}.sha256"));
        let sig = sign(file, &name, &version, &key)?;
        uploads.push((file.clone(), name.clone()));
        uploads.push((sha, format!("{name}.sha256")));
        uploads.push((sig, format!("{name}.minisig")));
    }
    for lang in LANGS {
        let file = if lang == "en" {
            notes_path.clone()
        } else {
            root().join(notes::changelog_file(lang))
        };
        let name = notes_asset(&version, lang);
        let sig = sign(&file, &name, &version, &key)?;
        uploads.push((file.clone(), name.clone()));
        uploads.push((sig, format!("{name}.minisig")));
        if legacy_assets(args)
            && let Some(legacy) = legacy_name(&name)
        {
            let legacy_sig = sign(&file, &legacy, &version, &key)?;
            uploads.push((file, legacy.clone()));
            uploads.push((legacy_sig, format!("{legacy}.minisig")));
        }
    }
    uploads.push((root().join("dist").join(LICENSES), LICENSES.to_owned()));
    let body = serde_json::json!({
        "tag_name": format!("v{version}"),
        "name": format!("Xarke {version}"),
        "body": notes,
        "prerelease": channel != "stable",
    });
    let created = curl(&[
        "-sS",
        "-X",
        "POST",
        "-H",
        &format!("Authorization: Bearer {token}"),
        "-H",
        "Accept: application/vnd.github+json",
        &format!("https://api.github.com/repos/{repo}/releases"),
        "-d",
        &body.to_string(),
    ])
    .with_context(|| format!("creating release v{version} on {repo}"))?;
    let release: serde_json::Value = serde_json::from_str(&created)
        .with_context(|| format!("parsing the GitHub response: {created}"))?;
    let id = release["id"]
        .as_u64()
        .with_context(|| format!("creating the release failed: {created}"))?;
    for (file, name) in uploads {
        curl(&[
            "-sS",
            "-X",
            "POST",
            "-H",
            &format!("Authorization: Bearer {token}"),
            "-H",
            "Content-Type: application/octet-stream",
            "--data-binary",
            &format!("@{}", file.display()),
            &format!("https://uploads.github.com/repos/{repo}/releases/{id}/assets?name={name}"),
        ])
        .with_context(|| format!("uploading {}", file.display()))?;
        println!("uploaded {name}");
    }
    println!(
        "published: {}",
        release["html_url"].as_str().unwrap_or_default()
    );
    println!("next: cargo xtask mirror {version} --from-github  (update assets to the R2 mirror)");
    Ok(())
}

fn curl(args: &[&str]) -> Result<String> {
    let out = Command::new("curl.exe")
        .args(args)
        .output()
        .context("curl")?;
    ensure!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr).trim_end()
    );
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let rest = args.get(1..).unwrap_or_default();
    let result = match args.first().map(String::as_str) {
        Some("change") => cmd_change(rest),
        Some("status") => cmd_status(),
        Some("version") => cmd_version(),
        Some("release-version") => {
            let channel = rest.first().map_or_default(String::as_str);
            release_version(channel, rest).map(|v| println!("{v}"))
        }
        Some("i18n") => i18n::run(&root(), rest),
        Some("licenses") => cmd_licenses(),
        Some("vlc-payload") => cmd_vlc_payload(rest),
        Some("packs") => cmd_packs(rest),
        Some("packs-publish") => cmd_packs_publish(rest),
        Some("build") => cmd_build(rest).map(|_| ()),
        Some("publish") => cmd_publish(rest),
        Some("mirror") => cmd_mirror(rest),
        Some("sign-check") => cmd_sign_check(),
        Some("plugin-validate") => plugins::cmd_validate(rest),
        Some("plugin-pack") => plugins::cmd_pack(rest),
        Some("plugin-sign") => plugins::cmd_sign(rest),
        Some("plugin-publish") => plugins::cmd_publish(rest),
        _ => Err(anyhow!(
            "usage: cargo xtask <change|status|version|release-version|i18n|licenses|vlc-payload|packs|packs-publish|build|publish|mirror|sign-check|plugin-validate|plugin-pack|plugin-sign|plugin-publish> ..."
        )),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("xtask: {e:#}");
            ExitCode::FAILURE
        }
    }
}

fn validate_vlc_inputs(runtime: &Path) -> Result<()> {
    for name in ["libvlc.dll", "libvlccore.dll", "COPYING.txt"] {
        let path = runtime.join(name);
        let meta = std::fs::symlink_metadata(&path).with_context(|| {
            format!(
                "required video runtime input is missing: {}",
                path.display()
            )
        })?;
        ensure!(
            meta.is_file() && meta.len() > 0,
            "required video runtime input is not a nonempty regular file: {}",
            path.display()
        );
    }
    ensure!(
        runtime.join("plugins").is_dir(),
        "the video runtime has no plugins directory"
    );
    Ok(())
}

fn validate_vlc_pe(bytes: &[u8], arch: &str) -> Result<()> {
    let machine = match arch {
        "x64" => 0x8664_u16,
        "arm64" => 0xaa64,
        _ => bail!("unsupported video runtime architecture: {arch}"),
    };
    ensure!(
        bytes.get(..2) == Some(b"MZ"),
        "runtime DLL has no DOS header"
    );
    let offset = bytes
        .get(60..64)
        .context("runtime DLL has a truncated DOS header")?;
    let at = u32::from_le_bytes(offset.try_into()?) as usize;
    let end = at
        .checked_add(26)
        .context("runtime DLL PE offset overflows")?;
    let header = bytes
        .get(at..end)
        .context("runtime DLL has a truncated PE header")?;
    ensure!(&header[..4] == b"PE\0\0", "runtime DLL has no PE signature");
    let actual = u16::from_le_bytes(header[4..6].try_into()?);
    ensure!(
        actual == machine,
        "runtime DLL machine {actual:#06x} does not match {arch}"
    );
    let characteristics = u16::from_le_bytes(header[22..24].try_into()?);
    ensure!(
        characteristics & 0x2000 != 0,
        "runtime file is not a PE DLL"
    );
    ensure!(
        u16::from_le_bytes(header[24..26].try_into()?) == 0x20b,
        "runtime DLL is not PE32+"
    );
    Ok(())
}

#[cfg(test)]
#[allow(
    clippy::items_after_test_module,
    reason = "release-tool tests sit next to the changeset helpers they cover; the video payload section follows"
)]
#[allow(clippy::unwrap_used, reason = "a failing test should stop right there")]
mod tests {
    use super::*;

    #[test]
    fn bumps_follow_cargo_for_zero_versions() {
        assert_eq!(apply(Bump::Patch, (0, 1, 0)), (0, 1, 1));
        assert_eq!(apply(Bump::Minor, (0, 1, 3)), (0, 2, 0));
        assert_eq!(apply(Bump::Major, (0, 1, 3)), (0, 2, 0));
        assert_eq!(apply(Bump::Major, (1, 2, 3)), (2, 0, 0));
        assert_eq!(apply(Bump::Minor, (1, 2, 3)), (1, 3, 0));
    }

    #[test]
    fn parses_version_triples() {
        assert_eq!(parse_triple("0.12.3").unwrap(), (0, 12, 3));
        let err = parse_triple("1.x").unwrap_err();
        assert_eq!(err.to_string(), "unrecognized version: 1.x");
    }

    #[test]
    fn names_an_exe_per_architecture() {
        let args = |a: &[&str]| a.iter().map(ToString::to_string).collect::<Vec<_>>();
        let all = arches(&args(&["nightly"])).unwrap();
        let names: Vec<String> = all.iter().map(|a| exe_name("0.3.0-rc.1", *a)).collect();
        assert_eq!(
            names,
            ["xarke-0.3.0-rc.1.exe", "xarke-0.3.0-rc.1-arm64.exe"]
        );
        let arm = arches(&args(&["stable", "--arch", "arm64"])).unwrap();
        let targets: Vec<&str> = arm.iter().map(|a| a.target).collect();
        assert_eq!(targets, ["aarch64-pc-windows-msvc"]);
        assert!(arches(&args(&["stable", "--arch", "x86"])).is_err());
    }

    /// The mirror takes the chosen version's exe/installer with its hash and signature, both
    /// brands, and nothing from a neighbouring version or the notes.
    #[test]
    fn mirror_takes_only_the_versions_update_assets() {
        for name in [
            "xarke-0.43.4.exe",
            "xarke-0.43.4-setup.exe",
            "xarke-0.43.4-arm64-setup.exe",
            "xarke-0.43.4-arm64.exe.sha256",
            "xarke-0.43.4.exe.sha256",
            "xarke-0.43.4-setup.exe.minisig",
            "arke-0.43.4.exe",
            "arke-0.43.4-setup.exe.sha256",
        ] {
            assert!(is_update_asset(name, "0.43.4"), "{name}");
        }
        for name in [
            "xarke-0.43.40.exe",
            "xarke-0.43.4.md",
            "xarke-0.43.4-rc.1.exe",
            "xarke-0.43.4-rc.1.exe.sha256",
            "THIRD_PARTY_LICENSES.md",
            "xarke-0.43.0.exe",
            "arke-0.43.0.exe.sha256",
            "catalog-x64.json",
        ] {
            assert!(!is_update_asset(name, "0.43.4"), "{name}");
        }
        assert_eq!(
            mirror_key("0.43.4", "xarke-0.43.4-setup.exe"),
            "releases/v0.43.4/xarke-0.43.4-setup.exe"
        );

        let candidates = candidate_update_exes("0.43.4");
        assert_eq!(candidates.len(), 8);
        assert!(candidates.contains(&"xarke-0.43.4-arm64-setup.exe".to_string()));
        assert!(candidates.contains(&"arke-0.43.4.exe".to_string()));

        assert_eq!(expected_sha("ABC123  xarke.exe\n"), "abc123");
        assert_eq!(expected_sha(""), "");
    }

    #[test]
    fn new_versions_go_on_top_of_each_changelog() {
        let entry = "## 0.4.0 (2026-11-20)

### 新功能

- 新的

";
        let old = "# 更新紀錄

說明。

## 0.3.0 (2026-11-13)

- 舊的
";
        assert_eq!(
            with_entry(old, entry, "zh-TW"),
            "# 更新紀錄

說明。

## 0.4.0 (2026-11-20)

### 新功能

- 新的

## 0.3.0 (2026-11-13)

- 舊的
"
        );
        // A missing changelog starts with its header.
        assert!(with_entry("", entry, "zh-CN").starts_with("# 更新日志"));
    }

    #[test]
    fn dates_are_civil() {
        assert_eq!(civil(0), (1970, 1, 1));
        assert_eq!(civil(20_402), (2025, 11, 10));
    }

    #[test]
    fn finds_the_update_key_built_into_arke() {
        assert_eq!(arke_keys().unwrap().len(), 1);
    }

    /// A key Arke doesn't know stops the release before anything is uploaded.
    #[test]
    fn signing_with_another_key_stops_the_release() {
        let pair = minisign::KeyPair::generate_unencrypted_keypair().unwrap();
        let file = std::env::temp_dir().join(format!("xtask-sign-{}.txt", std::process::id()));
        std::fs::write(&file, "notes").unwrap();
        let signed = sign(&file, "xarke-0.0.1-notes.md", "0.0.1", &pair.sk);
        let _ = std::fs::remove_file(&file);
        let err = signed.unwrap_err().to_string();
        assert!(err.contains("doesn't match"), "{err}");
        assert!(!root().join("dist/xarke-0.0.1-notes.md.minisig").exists());
    }

    /// An unencrypted key saved as text and read back (the repository secret) signs what its
    /// public key accepts, whole file or key line alone. Through `into_secret_key` it was
    /// refused as "Wrong password for that key".
    #[test]
    fn an_unencrypted_key_reads_back_from_its_text() {
        let pair = minisign::KeyPair::generate_unencrypted_keypair().unwrap();
        let text = pair.sk.to_box(None).unwrap().to_string();
        let line = text.lines().nth(1).unwrap().to_owned();
        for text in [text, line] {
            let key = secret_key_from(&text).unwrap();
            let signature =
                minisign::sign(None, &key, std::io::Cursor::new(b"x"), None, None).unwrap();
            minisign::verify(
                &pair.pk,
                &signature,
                std::io::Cursor::new(b"x"),
                true,
                false,
                false,
            )
            .unwrap();
        }
    }

    /// The check before a release tells a key Arke doesn't know from one it does.
    #[test]
    fn key_check_needs_the_key_arke_has() {
        let pair = minisign::KeyPair::generate_unencrypted_keypair().unwrap();
        let err = check_key(&pair.sk).unwrap_err().to_string();
        assert!(err.contains("doesn't match"), "{err}");
    }

    #[test]
    fn runtime_input_requires_both_libraries_and_notices() {
        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "arke-payload-input-{}-{unique}",
            std::process::id()
        ));
        std::fs::create_dir(&dir).unwrap();
        std::fs::create_dir(dir.join("plugins")).unwrap();
        for name in ["libvlc.dll", "libvlccore.dll", "COPYING.txt"] {
            assert!(
                validate_vlc_inputs(&dir).is_err(),
                "missing {name} must fail"
            );
            std::fs::write(dir.join(name), b"").unwrap();
            assert!(validate_vlc_inputs(&dir).is_err(), "empty {name} must fail");
            std::fs::write(dir.join(name), b"fixture").unwrap();
        }
        assert!(validate_vlc_inputs(&dir).is_ok());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn runtime_pe_architecture_comes_from_bytes_not_the_argument() {
        let mut pe = vec![0_u8; 256];
        pe[..2].copy_from_slice(b"MZ");
        pe[60..64].copy_from_slice(&64_u32.to_le_bytes());
        pe[64..68].copy_from_slice(b"PE\0\0");
        pe[68..70].copy_from_slice(&0x8664_u16.to_le_bytes());
        pe[86..88].copy_from_slice(&0x2000_u16.to_le_bytes());
        pe[88..90].copy_from_slice(&0x20b_u16.to_le_bytes());
        assert!(validate_vlc_pe(&pe, "x64").is_ok());
        assert!(validate_vlc_pe(&pe, "arm64").is_err());
        pe[68..70].copy_from_slice(&0xaa64_u16.to_le_bytes());
        assert!(validate_vlc_pe(&pe, "arm64").is_ok());
        assert!(validate_vlc_pe(&pe, "x64").is_err());
        assert!(validate_vlc_pe(&pe, "unknown").is_err());
        pe[86..88].copy_from_slice(&0_u16.to_le_bytes());
        assert!(validate_vlc_pe(&pe, "arm64").is_err());
    }

    #[test]
    fn truncated_or_malformed_runtime_pe_headers_fail_without_panicking() {
        for length in 0..128 {
            assert!(validate_vlc_pe(&vec![0; length], "x64").is_err());
        }
        let mut pe = vec![0_u8; 128];
        pe[..2].copy_from_slice(b"MZ");
        pe[60..64].copy_from_slice(&u32::MAX.to_le_bytes());
        assert!(validate_vlc_pe(&pe, "x64").is_err());
    }

    #[test]
    fn notes_have_an_asset_per_language() {
        assert_eq!(notes_asset("0.9.0", "en"), "xarke-0.9.0-notes.md");
        assert_eq!(
            notes_asset("0.9.0", "zh-TW"),
            "xarke-0.9.0-changelog.zh-TW.md"
        );
        assert_eq!(
            trusted_comment("arke-0.9.0.exe", "0.9.0"),
            "file:arke-0.9.0.exe version:0.9.0"
        );
    }
}

// ───────────────────────── the private video runtime ─────────────────────────

/// Plugin folders the video engine never opens for local Quick Look playback. Everything else is
/// kept; the trimmed tree is then played against the fixture matrix before it ships, because a
/// missing module shows up as a codec failure, not as a size win.
///
/// `video_filter` is deliberately NOT skipped: its `libblend` module is what composites a subpicture
/// (any subtitle, embedded or external) over the picture. Without it the video plays and the
/// subtitle track is selected, but nothing is drawn — a silent failure, found by comparing a frame
/// with the full runtime.
const VLC_SKIPPED_DIRS: &[&str] = &[
    "access_output",
    "control",
    "gui",
    "keystore",
    "logger",
    "lua",
    "meta_engine",
    "mux",
    "services_discovery",
    "stream_extractor",
    "stream_out",
    "video_splitter",
    "visualization",
];

/// Plugins that are encoders, network protocols, or features outside Quick Look's scope. Several
/// are GPL-only; none is needed to decode, render subtitles or play audio for a local file.
const VLC_SKIPPED_PLUGINS: &[&str] = &[
    // Subtitle composition needs the blend filter; these are visual effects instead.
    "libadjust_plugin.dll",
    "libalphamask_plugin.dll",
    "libanaglyph_plugin.dll",
    "libantiflicker_plugin.dll",
    "libball_plugin.dll",
    "libblendbench_plugin.dll",
    "libbluescreen_plugin.dll",
    "libcanvas_plugin.dll",
    "libcolorthres_plugin.dll",
    "libdeinterlace_plugin.dll",
    "libedgedetection_plugin.dll",
    "liberase_plugin.dll",
    "libextract_plugin.dll",
    "libfps_plugin.dll",
    "libfreeze_plugin.dll",
    "libgaussianblur_plugin.dll",
    "libgradfun_plugin.dll",
    "libgradient_plugin.dll",
    "libgrain_plugin.dll",
    "libhqdn3d_plugin.dll",
    "libinvert_plugin.dll",
    "libmagnify_plugin.dll",
    "libmirror_plugin.dll",
    "libmotionblur_plugin.dll",
    "libmotiondetect_plugin.dll",
    "liboldmovie_plugin.dll",
    "libposterize_plugin.dll",
    "libpostproc_plugin.dll",
    "libpsychedelic_plugin.dll",
    "libpuzzle_plugin.dll",
    "libripple_plugin.dll",
    // librotate/libtransform are NOT skipped: the 3.0.24 video output inserts them to apply a
    // stream's display matrix (rotation); without them such files renegotiate forever and never
    // produce a picture through vmem.
    "libscale_plugin.dll",
    "libscene_plugin.dll",
    "libsepia_plugin.dll",
    "libsharpen_plugin.dll",
    "libvhs_plugin.dll",
    "libaom_plugin.dll",
    "libbluray_plugin.dll",
    "libcdg_plugin.dll",
    "libdsm_plugin.dll",
    "libdvdnav_plugin.dll",
    "libdvdread_plugin.dll",
    "libfluidsynth_plugin.dll",
    "libgoom_plugin.dll",
    "libkate_plugin.dll",
    "liblive555_plugin.dll",
    "libmicrodns_plugin.dll",
    "libnfs_plugin.dll",
    "libopencv_plugin.dll",
    "libprojectm_plugin.dll",
    "librist_plugin.dll",
    "libshout_plugin.dll",
    "libskins2_plugin.dll",
    "libsmb_plugin.dll",
    "libsrt_plugin.dll",
    "libtheora_plugin.dll",
    "libtwolame_plugin.dll",
    "libupnp_plugin.dll",
    "libvnc_plugin.dll",
    "libx26410b_plugin.dll",
    "libx264_plugin.dll",
    "libx265_plugin.dll",
    "libzvbi_plugin.dll",
];

/// Builds the capability catalog (`crates/app/assets/packs/<arch>/catalog.json`) a release embeds
/// in place of the payloads themselves.
fn cmd_packs(args: &[String]) -> Result<()> {
    let base_url = value_of(args, "--base-url")
        .or_else(|| std::env::var("ARKE_PACKS_BASE_URL").ok())
        .unwrap_or_else(|| "https://xarke.180402.xyz".to_string());
    let base_url = base_url.trim_end_matches('/').to_string();
    for arch in arches(args)? {
        write_catalog(arch.name, &base_url)?;
    }
    Ok(())
}

fn write_catalog(arch: &str, base_url: &str) -> Result<()> {
    use std::io::Read as _;

    let assets = root().join("crates/app/assets");
    let mut rows = Vec::new();
    for id in ["vlc", "pdfium"] {
        let zip_path = assets.join(id).join(arch).join("payload.zip");
        ensure!(
            zip_path.is_file(),
            "{} is missing: build the payload with `cargo xtask vlc-payload` first",
            zip_path.display()
        );
        let file = std::fs::File::open(&zip_path)?;
        let mut archive = zip::ZipArchive::new(file)?;
        let mut manifest_text = String::new();
        archive
            .by_name("manifest.json")?
            .read_to_string(&mut manifest_text)?;
        let manifest: serde_json::Value = serde_json::from_str(&manifest_text)?;
        let version = manifest["version"]
            .as_str()
            .with_context(|| format!("{id} manifest has no version"))?
            .to_string();
        let slot = version
            .split_whitespace()
            .next()
            .unwrap_or(&version)
            .to_string();
        let mut unpacked_len = 0_u64;
        let mut file_count = 0_usize;
        let mut unpacked = 0_u64;
        if let Some(files) = manifest["files"].as_array() {
            for file in files {
                unpacked_len += file["size"].as_u64().unwrap_or(0);
                file_count += 1;
            }
        } else {
            for index in 0..archive.len() {
                let entry = archive.by_index(index)?;
                if entry.name()? == "manifest.json" {
                    continue;
                }
                unpacked += entry.size();
                file_count += 1;
            }
            unpacked_len = unpacked;
        }
        let bytes = std::fs::read(&zip_path)?;
        let archive_sha256 = format!("{:x}", Sha256::digest(&bytes));
        let mut row = serde_json::json!({
            "id": id,
            "version": version,
            "slot": slot,
            "arch": arch,
            "url": format!("{base_url}/packs/{id}/{slot}/{arch}/payload.zip"),
            "archive_sha256": archive_sha256,
            "archive_len": bytes.len(),
            "unpacked_len": unpacked_len,
            "file_count": file_count,
            "source": manifest["source"].as_str().unwrap_or_default(),
        });
        if id == "vlc" {
            row["files"] = manifest["files"].clone();
        } else {
            row["dll_sha256"] = manifest["dll_sha256"].clone();
        }
        rows.push(row);
    }
    let catalog = serde_json::json!({ "schema": 1, "packs": rows });
    let out = assets.join("packs").join(arch).join("catalog.json");
    if let Some(parent) = out.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(&out, serde_json::to_string_pretty(&catalog)?)?;
    println!(
        "{}: {} packs",
        out.display(),
        catalog["packs"].as_array().map_or(0, Vec::len)
    );
    Ok(())
}

/// Copies the payloads into `dist/` under the exact keys they have in the R2 bucket.
fn stage_packs(arch: &str, dist: &Path) -> Result<()> {
    let catalog_path = root()
        .join("crates/app/assets/packs")
        .join(arch)
        .join("catalog.json");
    ensure!(
        catalog_path.is_file(),
        "{} is missing: run `cargo xtask packs --arch {arch}` first",
        catalog_path.display()
    );
    let catalog: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&catalog_path)?)?;
    let packs = catalog["packs"]
        .as_array()
        .context("catalog has no packs")?;
    for pack in packs {
        let id = pack["id"].as_str().context("catalog pack has no id")?;
        let slot = pack["slot"].as_str().context("catalog pack has no slot")?;
        let source = root()
            .join("crates/app/assets")
            .join(id)
            .join(arch)
            .join("payload.zip");
        let target = dist
            .join("packs")
            .join(id)
            .join(slot)
            .join(arch)
            .join("payload.zip");
        if let Some(parent) = target.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::copy(&source, &target)
            .with_context(|| format!("copying {} to {}", source.display(), target.display()))?;
        write_sha256(&target)?;
    }
    let target = dist.join("packs").join(format!("catalog-{arch}.json"));
    std::fs::copy(&catalog_path, &target)
        .with_context(|| format!("copying {} to {}", catalog_path.display(), target.display()))?;
    println!("staged: {} capability packs for {arch}", packs.len());
    Ok(())
}

/// Uploads everything under `dist/packs` with the local Cloudflare CLI, keyed by its relative path.
fn cmd_packs_publish(args: &[String]) -> Result<()> {
    let dry_run = args.iter().any(|arg| arg == "--dry-run");
    let bucket = value_of(args, "--bucket").unwrap_or_else(|| "xarke".to_string());
    let base = root().join("dist").join("packs");
    ensure!(
        base.is_dir(),
        "{} is missing: run `cargo xtask build` first",
        base.display()
    );
    let mut files = Vec::new();
    collect_files(&base, &mut files)?;
    files.sort();
    ensure!(!files.is_empty(), "no pack files in {}", base.display());
    for file in files {
        let relative = file
            .strip_prefix(&base)?
            .to_string_lossy()
            .replace('\\', "/");
        // The app asks for `https://<host>/packs/<id>/<slot>/<arch>/payload.zip`.
        let key = format!("packs/{relative}");
        let mime = match file.extension().and_then(|e| e.to_str()) {
            Some("zip") => "application/zip",
            Some("json") => "application/json",
            _ => "text/plain",
        };
        if dry_run {
            println!(
                "cf r2 objects put {key} --bucket-name {bucket} --file {} --content-type {mime}",
                file.display()
            );
            continue;
        }
        let status = Command::new("cmd")
            .args([
                "/C",
                "cf",
                "r2",
                "objects",
                "put",
                &key,
                "--bucket-name",
                &bucket,
                "--file",
            ])
            .arg(&file)
            .args(["--content-type", mime])
            .status()
            .context("running cf (Cloudflare CLI): is it installed and logged in?")?;
        ensure!(status.success(), "cf failed for {key}");
        println!("uploaded: {key}");
    }
    Ok(())
}

/// Uploads the update assets of `version` to the R2 update mirror,
/// `releases/v<version>/<asset>`, where `update_mirror.rs` asks for them. The files come from
/// `dist/` (after a local `cargo xtask publish`, which writes the `.minisig` files) or, with
/// `--from-github`, from the signed release the workflow published. `--dry-run` prints the `cf`
/// commands and uploads nothing.
fn cmd_mirror(args: &[String]) -> Result<()> {
    const USAGE: &str =
        "usage: cargo xtask mirror <version> [--from-github] [--bucket <name>] [--dry-run]";
    let version = args
        .first()
        .filter(|arg| !arg.starts_with("--"))
        .context(USAGE)?;
    let dry_run = args.iter().any(|arg| arg == "--dry-run");
    let from_github = args.iter().any(|arg| arg == "--from-github");
    let bucket = value_of(args, "--bucket").unwrap_or_else(|| "xarke".to_string());
    let (source, mut names) = if from_github {
        fetch_update_assets(version, dry_run)?
    } else {
        let dist = root().join("dist");
        ensure!(
            dist.is_dir(),
            "{} is missing: run `cargo xtask build` first",
            dist.display()
        );
        let mut names = Vec::new();
        for entry in std::fs::read_dir(&dist)? {
            let entry = entry?;
            let name = entry.file_name().to_string_lossy().into_owned();
            if entry.file_type()?.is_file() && is_update_asset(&name, version) {
                names.push(name);
            }
        }
        (dist, names)
    };
    names.sort();
    ensure!(
        !names.is_empty(),
        "no update assets for {version} in {}: run `cargo xtask build` first",
        source.display()
    );
    ensure!(
        names.iter().any(|name| has_exe_extension(name)),
        "no update exe for {version} in {}: run `cargo xtask build` first",
        source.display()
    );
    // A mirror object is useless without its signature and hash: the app asks for the three
    // together and won't install the exe alone. A `--from-github` run checked this with its HEAD
    // requests already.
    if !from_github {
        for name in &names {
            if !has_exe_extension(name) {
                continue;
            }
            for suffix in [".sha256", ".minisig"] {
                let signed = source.join(format!("{name}{suffix}"));
                if signed.is_file() {
                    continue;
                }
                ensure!(
                    dry_run,
                    "{} is missing: run `cargo xtask publish` or pass --from-github",
                    signed.display()
                );
                println!("missing (not uploaded): {}", signed.display());
            }
        }
    }
    for name in names {
        let path = source.join(&name);
        let key = mirror_key(version, &name);
        let mime = if has_exe_extension(&name) {
            "application/octet-stream"
        } else {
            "text/plain"
        };
        if dry_run {
            println!(
                "cf r2 objects put {key} --bucket-name {bucket} --file {} --content-type {mime}",
                path.display()
            );
            continue;
        }
        let status = Command::new("cmd")
            .args([
                "/C",
                "cf",
                "r2",
                "objects",
                "put",
                &key,
                "--bucket-name",
                &bucket,
                "--file",
            ])
            .arg(&path)
            .args(["--content-type", mime])
            .status()
            .context("running cf (Cloudflare CLI): is it installed and logged in?")?;
        ensure!(status.success(), "cf failed for {key}");
        println!("uploaded: {key}");
    }
    Ok(())
}

/// Resolves the update assets of the signed GitHub release `v<version>` and, unless `dry_run`,
/// downloads them (exe/installer, `.sha256`, `.minisig`) into `dist/mirror-v<version>/`, checking
/// each exe against its `.sha256`. This is how a release the workflow published gets its R2 mirror
/// objects without a local `cargo xtask publish` run.
fn fetch_update_assets(version: &str, dry_run: bool) -> Result<(PathBuf, Vec<String>)> {
    let repo = releases_repo();
    ensure!(
        !repo.is_empty(),
        "release.toml has no repo set (owner/name)"
    );
    let dir = root().join("dist").join(format!("mirror-v{version}"));
    let mut names = Vec::new();
    for exe in candidate_update_exes(version) {
        if !url_exists(&github_asset(&repo, version, &exe))? {
            continue;
        }
        // Signing happens in the publish job: an exe without either file can't go to the mirror.
        for suffix in ["", ".sha256", ".minisig"] {
            let name = format!("{exe}{suffix}");
            ensure!(
                url_exists(&github_asset(&repo, version, &name))?,
                "release v{version} on {repo} has {exe} without {suffix}: was it published signed?"
            );
            names.push(name);
        }
    }
    ensure!(
        !names.is_empty(),
        "no update assets for v{version} on {repo}"
    );
    if !dry_run {
        std::fs::create_dir_all(&dir).with_context(|| format!("creating {}", dir.display()))?;
        for name in &names {
            let path = dir.join(name);
            curl_download(&github_asset(&repo, version, name), &path)?;
        }
        for name in names.iter().filter(|name| has_exe_extension(name)) {
            let expected = std::fs::read_to_string(dir.join(format!("{name}.sha256")))
                .with_context(|| format!("reading {name}.sha256"))?;
            let bytes = std::fs::read(dir.join(name)).with_context(|| format!("reading {name}"))?;
            ensure!(
                sha256_hex(&bytes) == expected_sha(&expected),
                "{name}: SHA-256 differs from its .sha256 on the release"
            );
        }
    }
    Ok((dir, names))
}

/// The exe/installer names a release can carry, current and legacy brands, both architectures.
fn candidate_update_exes(version: &str) -> Vec<String> {
    let mut names = Vec::new();
    for prefix in ["xarke", "arke"] {
        for suffix in ["", "-arm64", "-setup", "-arm64-setup"] {
            names.push(format!("{prefix}-{version}{suffix}.exe"));
        }
    }
    names
}

/// The GitHub download address of one release asset.
fn github_asset(repo: &str, version: &str, name: &str) -> String {
    format!("https://github.com/{repo}/releases/download/v{version}/{name}")
}

/// Whether a GitHub asset exists (a HEAD request after its redirect). GitHub's asset host drops
/// TLS handshakes now and then; a release has two dozen URLs, so one clean pass without retries is
/// rare on a flaky link. A 404 is an answer and isn't retried.
fn url_exists(url: &str) -> Result<bool> {
    let mut last = None;
    for attempt in 1..=3 {
        match curl(&["-sS", "-L", "-I", "-o", "NUL", "-w", "%{http_code}", url]) {
            Ok(code) => return Ok(code.trim() == "200"),
            Err(err) => {
                last = Some(err);
                if attempt < 3 {
                    std::thread::sleep(std::time::Duration::from_millis(700));
                }
            }
        }
    }
    Err(last.unwrap_or_else(|| anyhow!("curl failed for {url}")))
}

/// Downloads `url` to `path`; `--fail` makes an HTTP error a failure instead of a saved page.
/// The TLS retry is the one [`url_exists`] has, restarted from zero and without the half file.
fn curl_download(url: &str, path: &Path) -> Result<()> {
    let mut last = None;
    for attempt in 1..=3 {
        let _ = std::fs::remove_file(path);
        match Command::new("curl.exe")
            .args(["-sS", "-L", "--fail", "-o"])
            .arg(path)
            .arg(url)
            .status()
        {
            Ok(status) if status.success() => return Ok(()),
            Ok(status) => last = Some(anyhow!("curl failed for {url} ({status})")),
            Err(err) => last = Some(err.into()),
        }
        if attempt < 3 {
            std::thread::sleep(std::time::Duration::from_millis(700));
        }
    }
    Err(last.unwrap_or_else(|| anyhow!("curl failed for {url}")))
}

/// The hash a `.sha256` file holds: its first word, lowercased.
fn expected_sha(text: &str) -> String {
    text.split_whitespace()
        .next()
        .unwrap_or_default()
        .to_lowercase()
}

/// The hex SHA-256 of `bytes`.
fn sha256_hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .fold(String::new(), |mut s, b| {
            let _ = write!(s, "{b:02x}");
            s
        })
}

/// Whether `name` is one of `version`'s update assets: the exe or installer, its `.sha256` and
/// `.minisig`, under the current `xarke-` name or the one release's legacy `arke-` name. The
/// character after the version must start an asset suffix, and the name after it must be exactly
/// an exe/installer (plus hash or signature), so `0.43.4` doesn't take `0.43.40`'s or `-rc.1`'s.
fn is_update_asset(name: &str, version: &str) -> bool {
    ["xarke", "arke"].iter().any(|prefix| {
        let start = format!("{prefix}-{version}");
        name.strip_prefix(&start).is_some_and(|rest| {
            let asset = rest
                .strip_suffix(".sha256")
                .or_else(|| rest.strip_suffix(".minisig"))
                .unwrap_or(rest);
            matches!(
                asset,
                ".exe" | "-arm64.exe" | "-setup.exe" | "-arm64-setup.exe"
            )
        })
    })
}

/// Whether `name` ends in `.exe`, case-insensitively (the mirror puts the installer's MIME).
fn has_exe_extension(name: &str) -> bool {
    Path::new(name)
        .extension()
        .is_some_and(|extension| extension.eq_ignore_ascii_case("exe"))
}

/// The R2 key of one update asset.
fn mirror_key(version: &str, name: &str) -> String {
    format!("releases/v{version}/{name}")
}

fn collect_files(dir: &Path, out: &mut Vec<PathBuf>) -> Result<()> {
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        if entry.file_type()?.is_dir() {
            collect_files(&path, out)?;
        } else {
            out.push(path);
        }
    }
    Ok(())
}

/// `cargo xtask vlc-payload --runtime <extracted vlc> [--arch x64|arm64] [--version <libvlc>]
/// [--out <dir>]`: writes the payload (`payload.zip`, with `manifest.json` first) that
/// `cargo xtask packs` turns into a downloadable capability pack.
///
/// The input is a runtime whose upstream archive was verified by hand (the SHA-256 of
/// `vlc-<version>-win<arch>.7z` from `download.videolan.org`); nothing is downloaded here.
#[allow(
    clippy::too_many_lines,
    reason = "one inventory pass: validate, measure, manifest, zip and inventory in order"
)]
fn cmd_vlc_payload(args: &[String]) -> Result<()> {
    let runtime = args
        .windows(2)
        .find(|w| w[0] == "--runtime")
        .map(|w| PathBuf::from(&w[1]))
        .context("--runtime <extracted vlc directory> is required")?;
    let version = args
        .windows(2)
        .find(|w| w[0] == "--version")
        .map_or_else(|| "3.0.24 Vetinari".to_string(), |w| w[1].clone());
    let arch = args
        .windows(2)
        .find(|w| w[0] == "--arch")
        .map_or_else(|| "x64".to_string(), |w| w[1].clone());
    if arch != "x64" && arch != "arm64" {
        bail!("--arch must be x64 or arm64");
    }
    ensure!(
        version == "3.0.24 Vetinari",
        "the video runtime is pinned to 3.0.24 Vetinari"
    );
    validate_vlc_inputs(&runtime)?;
    let out = args.windows(2).find(|w| w[0] == "--out").map_or_else(
        || root().join("crates/app/assets/vlc").join(&arch),
        |w| PathBuf::from(&w[1]),
    );
    std::fs::create_dir_all(&out).with_context(|| format!("creating {}", out.display()))?;

    // What goes in: the two libraries, the runtime's own notices, and the plugin folders above.
    let mut files: Vec<(String, PathBuf)> = Vec::new();
    for name in [
        "libvlc.dll",
        "libvlccore.dll",
        "COPYING.txt",
        "AUTHORS.txt",
        "NEWS.txt",
        "THANKS.txt",
    ] {
        let path = runtime.join(name);
        if path.is_file() {
            files.push((name.to_string(), path));
        }
    }
    for entry in std::fs::read_dir(runtime.join("plugins"))? {
        let entry = entry?;
        if !entry.file_type()?.is_dir() {
            continue;
        }
        let folder = entry.file_name().to_string_lossy().into_owned();
        if VLC_SKIPPED_DIRS.contains(&folder.as_str()) {
            continue;
        }
        for plugin in std::fs::read_dir(entry.path())? {
            let plugin = plugin?;
            let name = plugin.file_name().to_string_lossy().into_owned();
            let is_dll = plugin
                .path()
                .extension()
                .is_some_and(|extension| extension.eq_ignore_ascii_case("dll"));
            if !is_dll || VLC_SKIPPED_PLUGINS.contains(&name.as_str()) {
                continue;
            }
            files.push((format!("plugins/{folder}/{name}"), plugin.path()));
        }
    }
    files.sort_by(|a, b| a.0.cmp(&b.0));

    // The manifest: version, architecture, provenance, the native licenses, and each file's size
    // and hash. Both the application and this tool derive the cache identity from it.
    let mut manifest_files = Vec::new();
    let mut total: u64 = 0;
    let mut rows: Vec<(String, Vec<u8>, u64, String)> = Vec::new();
    for (relative, path) in &files {
        let bytes = std::fs::read(path).with_context(|| format!("reading {}", path.display()))?;
        if path
            .extension()
            .is_some_and(|extension| extension.eq_ignore_ascii_case("dll"))
        {
            validate_vlc_pe(&bytes, &arch)
                .with_context(|| format!("checking {}", path.display()))?;
        }
        let size = bytes.len() as u64;
        total = total
            .checked_add(size)
            .context("the runtime inventory is too large")?;
        let hash = format!("{:x}", Sha256::digest(&bytes));
        manifest_files.push(serde_json::json!({
            "path": relative,
            "size": size,
            "sha256": hash,
        }));
        rows.push((relative.clone(), bytes, size, hash));
    }
    let manifest = serde_json::json!({
        "version": version,
        "arch": arch,
        "source": format!(
            "VideoLAN VLC {version} official Windows {arch} build (download.videolan.org/pub/videolan/vlc/3.0.24/win{}/)",
            if arch == "arm64" { "arm64" } else { "64" }
        ),
        "licenses": [
            {"component": "VLC core (libvlc, libvlccore)", "license": "LGPL-2.1-or-later",
             "notice": "source: https://download.videolan.org/pub/videolan/vlc/3.0.24/; the COPYING.txt in this payload is the GPLv2 text, not the LGPL text"},
            {"component": "VLC plugins (demux, codec wrappers, audio/video output, text renderer)",
             "license": "mixed, audit pending: some modules and their linked dependencies are GPL-2.0-or-later (e.g. FAAD2 via libfaad_plugin)",
             "notice": "exact component/source/build audit is a distribution gate; see THIRD_PARTY_NOTICES.md"},
            {"component": "FFmpeg libavcodec/libavformat/libavutil", "license": "as compiled into the VLC 3.0.24 plugins (audit pending)",
             "notice": "source: https://ffmpeg.org/download.html"},
            {"component": "libass", "license": "ISC", "notice": "styled subtitle rendering"},
            {"component": "FreeType", "license": "FreeType License (BSD-style)",
             "notice": "text renderer and attached fonts"},
            {"component": "fribidi, harfbuzz, fontconfig, freetype dependencies",
             "license": "as compiled into the VLC 3.0.24 Windows build (audit pending)",
             "notice": "shipped as part of the VLC 3.0.24 Windows build"}
        ],
        "files": manifest_files,
    });
    let manifest_text = serde_json::to_string_pretty(&manifest)?;

    let zip_path = out.join("payload.zip");
    {
        use std::io::Write as _;
        use zip::write::SimpleFileOptions;
        let file = std::fs::File::create(&zip_path)
            .with_context(|| format!("creating {}", zip_path.display()))?;
        let mut zip = zip::ZipWriter::new(file);
        let options =
            SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated);
        zip.start_file("manifest.json", options)?;
        zip.write_all(manifest_text.as_bytes())?;
        for (relative, bytes, _, _) in &rows {
            zip.start_file(relative.clone(), options)?;
            zip.write_all(bytes)?;
        }
        zip.finish()?;
    }
    let payload_len = std::fs::metadata(&zip_path)?.len();
    let (payload_hash, _) = write_sha256(&zip_path)?;
    let mut inventory = String::new();
    for (relative, _, size, hash) in &rows {
        let _ = writeln!(inventory, "{hash}  {size:>10}  {relative}");
    }
    std::fs::write(out.join("inventory.txt"), &inventory)?;
    println!(
        "{}: {} files, {:.1} MB extracted, {:.1} MB payload (SHA-256 {payload_hash})",
        zip_path.display(),
        rows.len(),
        total as f64 / (1024.0 * 1024.0),
        payload_len as f64 / (1024.0 * 1024.0),
    );
    Ok(())
}
