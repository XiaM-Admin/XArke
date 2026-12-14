//! The official update mirror (Cloudflare R2): the release assets GitHub carries, served from
//! `build_info::RELEASES_MIRROR` (`https://xarke.180402.xyz/releases`), for where GitHub is slow or
//! blocked. `update.rs` tries it first and falls back to the route/GitHub when it fails or crawls.
//!
//! The mirror is a dumb store: nothing from it is installed without Arke's update signature for
//! this file and version (`update_sig.rs`) and the release's `.sha256`. A wrong or tampered object
//! only costs the fallback, never the install.

use std::path::Path;
use std::time::{Duration, Instant};

use crate::build_info;
use crate::update::{self, Release};
use crate::win_http;

/// Where the update assets of one release are, on the mirror.
#[allow(
    clippy::struct_field_names,
    reason = "the three addresses of one asset; the _url suffix says what they are"
)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Mirror {
    /// The exe (or installer) itself.
    pub(crate) exe_url: String,
    /// Its `.minisig`.
    pub(crate) sig_url: String,
    /// Its `.sha256`, when the release publishes one.
    pub(crate) sha_url: Option<String>,
}

impl Mirror {
    /// The mirror for `version`'s asset `exe_name`; `None` in a build without a mirror.
    pub(crate) fn for_version(version: &str, exe_name: &str, has_sha: bool) -> Option<Self> {
        Self::at(build_info::RELEASES_MIRROR, version, exe_name, has_sha)
    }

    /// [`Self::for_version`] on `base` (a prefix such as `https://…/releases`; empty: no mirror).
    pub(crate) fn at(base: &str, version: &str, exe_name: &str, has_sha: bool) -> Option<Self> {
        let base = base.trim().trim_end_matches('/');
        if base.is_empty() {
            return None;
        }
        let exe_url = format!("{base}/v{version}/{exe_name}");
        let sig_url = format!("{exe_url}.minisig");
        let sha_url = has_sha.then(|| format!("{exe_url}.sha256"));
        Some(Self {
            exe_url,
            sig_url,
            sha_url,
        })
    }
}

/// How a mirror download ended when it didn't produce an installable file.
pub(crate) enum Stop {
    /// The caller's `progress` returned `false`: the user stopped it. Never fall back from this.
    Caller,
    /// Anything else, as an English technical reason for the log only.
    Failed(String),
}

/// `release`'s exe downloaded from `mirror` into `part`, verified against the mirror's `.minisig`
/// and `.sha256`. A `Stop::Failed` leaves `part` as it is (the caller deletes it before trying
/// GitHub).
pub(crate) fn download(
    release: &Release,
    mirror: &Mirror,
    part: &Path,
    progress: &mut dyn FnMut(u64, Option<u64>) -> bool,
) -> Result<(), Stop> {
    let proxy = crate::update_route::current().proxy().map(str::to_owned);
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(part)
        .map_err(|err| Stop::Failed(format!("opening {}: {err}", part.display())))?;
    let mut caller_stopped = false;
    let mut wrong_size = false;
    let mut too_slow = false;
    let mut watch = SlowWatch::default();
    let outcome = win_http::get_resumed_via(
        &mirror.exe_url,
        &mut file,
        &mut |done, total| {
            if !progress(done, total) {
                caller_stopped = true;
                return false;
            }
            // A page (an error page, a captive portal) of another size: stop before writing it
            // all. Chunked responses have no length; the signature catches those.
            if let Some(total) = total
                && release.size > 0
                && total != release.size
            {
                wrong_size = true;
                return false;
            }
            if watch.too_slow(done) {
                too_slow = true;
                return false;
            }
            true
        },
        proxy.as_deref(),
    );
    drop(file);
    if caller_stopped {
        return Err(Stop::Caller);
    }
    if wrong_size {
        return Err(Stop::Failed(format!(
            "size differs from the release ({} bytes)",
            release.size
        )));
    }
    if too_slow {
        return Err(Stop::Failed("too slow".into()));
    }
    match outcome {
        Ok(()) => {}
        Err(win_http::HttpError::Stopped) => return Err(Stop::Failed("stopped".into())),
        Err(err) => return Err(Stop::Failed(format!("network: {err}"))),
    }
    let signature = win_http::get_text_via(&mirror.sig_url, &[], proxy.as_deref())
        .map_err(|err| Stop::Failed(format!("network: {err}")))?;
    let bytes =
        std::fs::read(part).map_err(|err| Stop::Failed(format!("reading the download: {err}")))?;
    if let Err(err) =
        update::verify_signature(&bytes, &signature, &release.exe_name, &release.version)
    {
        log::warn!("{}: {err}", release.exe_name);
        return Err(Stop::Failed("signature".into()));
    }
    if let Some(sha_url) = &mirror.sha_url {
        let expected = win_http::get_text_via(sha_url, &[], proxy.as_deref())
            .map_err(|err| Stop::Failed(format!("network: {err}")))?;
        if update::sha256_hex(&bytes) != update::expected_sha256(&expected) {
            log::warn!(
                "{}: SHA-256 differs from the mirror's .sha256",
                release.exe_name
            );
            return Err(Stop::Failed("sha256".into()));
        }
    }
    Ok(())
}

/// Bytes per second below which the mirror counts as crawling, after [`SLOW_AFTER`].
const MIN_RATE: u64 = 32 * 1024;
/// How long a mirror gets to show it can deliver before [`MIN_RATE`] applies.
const SLOW_AFTER: Duration = Duration::from_secs(15);

/// Whether `bytes` over `elapsed` is slower than a usable mirror.
fn too_slow(elapsed: Duration, bytes: u64) -> bool {
    elapsed >= SLOW_AFTER && bytes < MIN_RATE.saturating_mul(elapsed.as_secs())
}

/// The rate check over one download, measured from its first progress callback (so a resumed
/// `.part` doesn't count as speed).
#[derive(Default)]
struct SlowWatch {
    started: Option<(Instant, u64)>,
    slow: bool,
}

impl SlowWatch {
    fn too_slow(&mut self, done: u64) -> bool {
        if self.slow {
            return true;
        }
        let (at, base) = *self.started.get_or_insert_with(|| (Instant::now(), done));
        self.slow = too_slow(at.elapsed(), done.saturating_sub(base));
        self.slow
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The three URLs follow the asset name, the base loses its trailing slash, and a build
    /// without a mirror (or a release without a `.sha256`) says so instead of making one.
    #[test]
    fn builds_the_urls_from_the_asset_name() {
        let mirror = Mirror::at(
            "https://mirror.example.com/releases/",
            "0.43.4",
            "xarke-0.43.4-setup.exe",
            true,
        )
        .unwrap();
        assert_eq!(
            mirror.exe_url,
            "https://mirror.example.com/releases/v0.43.4/xarke-0.43.4-setup.exe"
        );
        assert_eq!(
            mirror.sig_url,
            "https://mirror.example.com/releases/v0.43.4/xarke-0.43.4-setup.exe.minisig"
        );
        assert_eq!(
            mirror.sha_url.as_deref(),
            Some("https://mirror.example.com/releases/v0.43.4/xarke-0.43.4-setup.exe.sha256")
        );

        let no_sha = Mirror::at(
            "https://mirror.example.com/releases",
            "0.43.4-rc.1",
            "xarke-0.43.4-rc.1.exe",
            false,
        )
        .unwrap();
        assert_eq!(no_sha.sha_url, None);
        assert_eq!(
            no_sha.exe_url,
            "https://mirror.example.com/releases/v0.43.4-rc.1/xarke-0.43.4-rc.1.exe"
        );

        assert!(Mirror::at("", "0.43.4", "xarke-0.43.4.exe", true).is_none());
        assert!(Mirror::at("   ", "0.43.4", "xarke-0.43.4.exe", true).is_none());
    }

    /// Short downloads aren't judged before the warm-up; after it, a crawl is a crawl.
    #[test]
    fn a_mirror_is_slow_only_after_the_warm_up() {
        assert!(!too_slow(Duration::from_secs(10), 0));
        assert!(!too_slow(SLOW_AFTER, MIN_RATE * SLOW_AFTER.as_secs()));
        assert!(too_slow(SLOW_AFTER, MIN_RATE * SLOW_AFTER.as_secs() - 1));
        assert!(too_slow(Duration::from_secs(20), 100 * 1024));
        assert!(!too_slow(Duration::from_secs(20), 1024 * 1024));
    }

    /// The watch measures from the first callback, not from the start of the task.
    #[test]
    fn the_rate_starts_at_the_first_callback() {
        let mut watch = SlowWatch::default();
        assert!(!watch.too_slow(10 * 1024 * 1024));
        assert!(!watch.too_slow(10 * 1024 * 1024 + 1024 * 1024));
    }
}
