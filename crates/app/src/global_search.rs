//! Global search ("this PC" scope): the index is built only when enabled in settings (off by
//! default).
//!
//! - Indexes local fixed drives (no network or removable drives), stored at
//!   `%LOCALAPPDATA%\Xarke\index.bin`.
//! - The walk runs on a background thread at lowest I/O priority (`THREAD_MODE_BACKGROUND_BEGIN`).
//! - Core logic is in `arke_core::index_service`; this module handles toggling, status and
//!   dispatching queries.
//! - With the optional background service (`arke-indexd`) installed, NTFS drives update live from
//!   the USN journal and changes made while closed are caught up on next start. Install/remove goes
//!   through UAC.
//! - Network locations (SMB, mapped drives) aren't indexed by default, since walking a NAS keeps
//!   its disks and the network busy. Each one is opted in from the sidebar context menu
//!   (`Settings::search_network`) and gets its own index and cache file, so a slow or offline share
//!   never holds up local drives. Unreachable shares use the last cache (no rebuild, results stay)
//!   and are probed again when Arke regains focus. Full rewalks happen at most daily; otherwise the
//!   watcher keeps them current. A share reached both through a mapped drive and as
//!   `\\server\share` is indexed once.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use arke_core::Fs;
use arke_core::index::IndexHit;
use arke_core::index_query::{self as iq, NameMatch};
use arke_core::index_service::{IndexOptions, IndexService, IndexStatus};
use arke_core::journal::Journal;
use gpui::{App, AppContext, Context, Entity, Global, Subscription, Task};

use crate::everything::{self, EverythingVariant, LaunchTracker, LiveIpc, Probe, ServiceInfo};
use crate::everything_query;
use crate::settings::SettingsStore;
use crate::shell::{PlaceKind, Shell};

/// Visited items at most added to one query's results.
const FRECENT_MAX: usize = 32;

/// How often the database poller asks Everything whether its index is loaded yet.
const DB_POLL_INTERVAL: Duration = Duration::from_millis(200);

/// How long the database poller waits before it leaves the answer to the next query (which then
/// reports the failure and falls back).
const DB_POLL_MAX: Duration = Duration::from_secs(30);

/// How often a started client is asked whether its IPC window is up yet.
const LAUNCH_POLL_INTERVAL: Duration = Duration::from_millis(100);

/// How long a started client gets to bring its IPC window up.
const LAUNCH_WAIT: Duration = Duration::from_secs(5);

/// What Everything on this PC is doing, as far as whole-PC search is concerned (design §4.1).
///
/// Everything indexes every volume itself, so while it answers Arke runs no index of its own.
/// These states say whether it answers, is being started, or is out of the picture — and then
/// Arke's own `global_search` index takes over, if it is enabled.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum EverythingState {
    /// No client answers and no Everything service is installed: Arke's own index only.
    Unavailable,
    /// A service is installed but no client runs: the next search starts it (`-startup`).
    InstalledOffline,
    /// A client is being started; its IPC window isn't up yet.
    Starting,
    /// A client answers and is still loading its database, so queries would come back empty.
    LoadingDb,
    /// A client answers and its database is loaded: whole-PC queries run against it.
    Ready,
    /// Starting or querying failed: Arke's own index answers until the cooldown passes.
    FailedCooldown,
}

/// What the Everything threads report to [`GlobalSearch`]. Searches report through the same
/// channel because [`GlobalSearch::search`] takes `&self` and can't change state itself.
#[derive(Clone, Debug)]
enum EverythingMsg {
    /// A probe finished.
    ProbeDone(Probe),
    /// A client answers now (the probe of an initial check, of the database poller, or of a
    /// start).
    LiveFound(LiveIpc),
    /// No client of that variant could be started.
    LaunchFailed(EverythingVariant),
    /// A search ran while no client was up and wants one started.
    TryStart,
    /// Everything stopped answering a query.
    QueryFailed,
}

/// Ranking signals: the visit history plus the profile and system folders (from the environment,
/// read once).
fn rank_signals(
    history: Option<Arc<arke_core::frecency::FrecencySnapshot>>,
) -> arke_core::rank::RankSignals {
    static FOLDERS: std::sync::OnceLock<(Option<PathBuf>, Vec<PathBuf>)> =
        std::sync::OnceLock::new();
    let (home, system) = FOLDERS.get_or_init(|| {
        let var = |name: &str| std::env::var_os(name).map(PathBuf::from);
        let home = var("USERPROFILE");
        let mut system: Vec<PathBuf> = [
            "SystemRoot",
            "ProgramFiles",
            "ProgramFiles(x86)",
            "ProgramData",
        ]
        .into_iter()
        .filter_map(var)
        .collect();
        if let Some(home) = &home {
            system.push(home.join("AppData"));
        }
        (home, system)
    });
    arke_core::rank::RankSignals::new(history, home.as_deref(), system)
}

/// Which roots to index.
#[derive(Clone)]
pub(crate) enum Roots {
    /// Local fixed drives (discovered in the background)
    LocalDrives,
    /// Explicit roots (tests)
    #[cfg_attr(not(test), allow(dead_code, reason = "only tests use fixed roots"))]
    Fixed(Vec<PathBuf>),
}

/// Most items one network location's index holds. A share can be far larger than anyone searches
/// (a NAS with years of files), and walking all of it keeps the NAS and Arke busy for hours.
const NET_MAX_ITEMS: usize = 2_000_000;
/// Folders of one network location listed at once while indexing it. Listing a folder on a share
/// is a round trip that the server answers from its disks: one at a time, a share of 1.4 million
/// items took eight minutes; eight at once (with large fetches) take a little over three.
const NET_THREADS: usize = 8;

/// The network locations' index services, for searches on background threads (see
/// [`indexed_tree`]).
static NET_SERVICES: parking_lot::RwLock<Vec<Arc<IndexService>>> =
    parking_lot::RwLock::new(Vec::new());

/// Everything below `dir` from the index of the network location it is in, so a search there
/// doesn't walk the share; `None` when no network index covers it. Background threads only.
pub(crate) fn indexed_tree(
    dir: &std::path::Path,
    show_hidden: bool,
    cancel: &AtomicBool,
) -> Option<arke_core::index::IndexedTree> {
    let services = NET_SERVICES.read().clone();
    services
        .iter()
        .find_map(|service| service.items_under(dir, show_hidden, cancel))
}

/// Index of one network location.
pub(crate) struct NetIndex {
    pub(crate) root: PathBuf,
    service: Option<Arc<IndexService>>,
    pub(crate) status: IndexStatus,
    /// Unreachable at last probe (using the cache, not updating)
    pub(crate) offline: bool,
    /// Opened during this session (the NAS is awake); only then is it watched and updated,
    /// otherwise the cache is used
    pub(crate) awake: bool,
    worker: Option<Task<()>>,
}

/// Who answers whole-PC search, and the indexes that are running.
#[allow(
    clippy::struct_excessive_bools,
    reason = "independent facts about each backend, each read on its own"
)]
pub(crate) struct GlobalSearch {
    /// Network locations added by the user (same order as settings)
    pub(crate) net: Vec<NetIndex>,
    /// Skip build and package cache folders (from settings)
    skip_build_dirs: bool,
    /// Local drives and folders excluded from the index (from settings)
    skipped_drives: Vec<PathBuf>,
    excluded: Vec<PathBuf>,
    fs: Arc<dyn Fs>,
    shell: Arc<dyn Shell>,
    roots: Roots,
    cache: Option<PathBuf>,
    /// `settings.global_search`: Arke's own `IndexService` (Everything may still answer instead).
    enabled: bool,
    /// Arke's own index is running (or starting): on exactly while `global_search` is on and
    /// Everything isn't the backend (R1: never index twice).
    builtin_on: bool,
    service: Option<Arc<IndexService>>,
    pub(crate) status: IndexStatus,
    /// `settings.search_use_everything`: ask Everything before building Arke's own index.
    use_everything: bool,
    /// What Everything is doing (see [`EverythingState`]).
    everything: EverythingState,
    /// Where a client that answers queries lives; set together with [`EverythingState::Ready`].
    everything_live: Option<LiveIpc>,
    /// The services the last probe found, in the order they are tried.
    everything_services: Vec<ServiceInfo>,
    /// Bumped on every state change: Explorer re-runs the pending query when it moves (the item
    /// count never does while Everything answers).
    everything_revision: u32,
    /// Where the Everything threads report.
    everything_tx: flume::Sender<EverythingMsg>,
    /// The task handling what they report, kept for as long as the entity lives.
    everything_worker: Option<Task<()>>,
    /// The Everything client (Win32 in the app, a script in tests).
    backend: Arc<dyn everything::Backend>,
    /// Whether Everything may answer here: whole local drives, or a test's client.
    everything_allowed: bool,
    /// Start attempts per variant, so a burst of searches starts Everything once.
    launch_tracker: LaunchTracker,
    /// The database poller is running (one at a time).
    db_polling: bool,
    /// Everything was asked about this PC at least once since it was turned on.
    probed: bool,
    /// Whether the background service is installed (`None`: not asked yet)
    pub(crate) service_installed: Option<bool>,
    /// The installed service's version when it isn't this Arke's (its program was copied at
    /// install and stays as it was when Arke updates): Settings offers to update it.
    pub(crate) service_outdated: Option<String>,
    /// Install or remove in progress (waiting for UAC consent)
    pub(crate) service_busy: bool,
    _settings: Subscription,
    worker: Option<Task<()>>,
}

struct GlobalSearchHandle(Entity<GlobalSearch>);

impl Global for GlobalSearchHandle {}

impl GlobalSearch {
    /// Create (or reuse the existing one). On/off follows the `global_search` setting, and
    /// Everything answers instead when `search_use_everything` is on and it is available.
    pub(crate) fn init(
        fs: Arc<dyn Fs>,
        shell: Arc<dyn Shell>,
        roots: Roots,
        cache: Option<PathBuf>,
        cx: &mut App,
    ) -> Entity<Self> {
        // Everything answers for whole drives, so only the real-drive setup uses it: the fake
        // roots of tests keep Arke's own index unless they inject a client.
        let allowed = matches!(roots, Roots::LocalDrives);
        Self::create(
            fs,
            shell,
            roots,
            cache,
            Arc::new(everything::WinEverything),
            allowed,
            cx,
        )
    }

    /// [`Self::init`] with the given Everything client: tests script one, and it may answer
    /// whatever the roots are.
    #[cfg(test)]
    pub(crate) fn init_with_backend(
        fs: Arc<dyn Fs>,
        shell: Arc<dyn Shell>,
        roots: Roots,
        cache: Option<PathBuf>,
        backend: Arc<dyn everything::Backend>,
        cx: &mut App,
    ) -> Entity<Self> {
        Self::create(fs, shell, roots, cache, backend, true, cx)
    }

    fn create(
        fs: Arc<dyn Fs>,
        shell: Arc<dyn Shell>,
        roots: Roots,
        cache: Option<PathBuf>,
        backend: Arc<dyn everything::Backend>,
        everything_allowed: bool,
        cx: &mut App,
    ) -> Entity<Self> {
        if let Some(handle) = cx.try_global::<GlobalSearchHandle>() {
            return handle.0.clone();
        }
        let settings = SettingsStore::global(cx);
        let (everything_tx, everything_rx) = flume::unbounded::<EverythingMsg>();
        let entity = cx.new(|cx| {
            let sub = cx.observe(&settings, |this: &mut Self, _, cx| this.sync(cx));
            let mut this = Self {
                net: Vec::new(),
                skip_build_dirs: SettingsStore::global(cx)
                    .read(cx)
                    .settings
                    .search_skip_build_dirs,
                skipped_drives: SettingsStore::global(cx)
                    .read(cx)
                    .settings
                    .search_skipped_drives
                    .clone(),
                excluded: SettingsStore::global(cx)
                    .read(cx)
                    .settings
                    .search_excluded
                    .clone(),
                fs,
                shell,
                roots,
                cache,
                enabled: false,
                builtin_on: false,
                service: None,
                status: IndexStatus::default(),
                use_everything: SettingsStore::global(cx)
                    .read(cx)
                    .settings
                    .search_use_everything,
                everything: EverythingState::Unavailable,
                everything_live: None,
                everything_services: Vec::new(),
                everything_revision: 0,
                everything_tx,
                everything_worker: None,
                backend,
                everything_allowed,
                launch_tracker: LaunchTracker::default(),
                db_polling: false,
                probed: false,
                service_installed: None,
                service_outdated: None,
                service_busy: false,
                _settings: sub,
                worker: None,
            };
            this.sync(cx);
            // Spawned here so it lives as long as the entity: the threads that report need no
            // handle on it.
            this.everything_worker = Some(cx.spawn(async move |this, cx| {
                while let Ok(msg) = everything_rx.recv_async().await {
                    if this
                        .update(cx, |this, cx| this.on_everything(msg, cx))
                        .is_err()
                    {
                        return;
                    }
                }
            }));
            this
        });
        cx.set_global(GlobalSearchHandle(entity.clone()));
        entity
    }

    pub(crate) fn global(cx: &App) -> Option<Entity<Self>> {
        cx.try_global::<GlobalSearchHandle>().map(|h| h.0.clone())
    }

    /// Whole-PC search is on: in settings, or because Everything answers instead of an index.
    pub(crate) const fn enabled(&self) -> bool {
        self.enabled || self.using_everything()
    }

    /// Whether whole-PC queries go to Everything: turned on in settings, allowed here (whole
    /// local drives), and in a state where it is the backend (installed, starting, loading or
    /// answering).
    pub(crate) const fn using_everything(&self) -> bool {
        self.use_everything
            && self.everything_allowed
            && matches!(
                self.everything,
                EverythingState::InstalledOffline
                    | EverythingState::Starting
                    | EverythingState::LoadingDb
                    | EverythingState::Ready
            )
    }

    /// What Everything is doing (Explorer shows it and re-queries when it changes).
    pub(crate) const fn everything_state(&self) -> EverythingState {
        self.everything
    }

    /// Moves on every Everything state change (see [`Self::everything_state`]).
    pub(crate) const fn everything_revision(&self) -> u32 {
        self.everything_revision
    }

    /// Turn on global search (writes the setting; `sync` then starts it).
    pub(crate) fn enable(cx: &mut App) {
        SettingsStore::global(cx).update(cx, |s, cx| s.update(|st| st.global_search = true, cx));
    }

    fn sync(&mut self, cx: &mut Context<Self>) {
        let settings = &SettingsStore::global(cx).read(cx).settings;
        let want = settings.global_search;
        let use_everything = settings.search_use_everything;
        let skip = settings.search_skip_build_dirs;
        let scope = (
            settings.search_skipped_drives.clone(),
            settings.search_excluded.clone(),
        );
        let want_net = if want {
            let real = matches!(self.roots, Roots::LocalDrives);
            let drives = if real {
                crate::win::network_drive_roots()
            } else {
                Vec::new()
            };
            // Where a mapped drive points comes from Windows' own record, no network access.
            one_walk_per_share(settings.searched_network(&drives), |root| {
                use arke_core::net::NetProbe as _;
                real.then(|| crate::win_net::WinNetProbe.unc(root))
                    .flatten()
            })
        } else {
            Vec::new()
        };
        // Build-folder skipping or excluded drives/folders changed: start over, the index scope is
        // different.
        if skip != self.skip_build_dirs
            || scope.0 != self.skipped_drives
            || scope.1 != self.excluded
        {
            self.skip_build_dirs = skip;
            (self.skipped_drives, self.excluded) = scope;
            self.net.clear();
            // The built-in index (when it runs) has another scope now: dropping it stops the walk
            // and the watcher, and `sync_service` starts it again.
            self.builtin_on = false;
            self.service = None;
            self.worker = None;
            self.status = IndexStatus::default();
        }
        self.sync_net(&want_net, cx);
        let changed = want != self.enabled || use_everything != self.use_everything;
        self.enabled = want;
        self.use_everything = use_everything;
        self.sync_everything(cx);
        self.sync_service(cx);
        if changed {
            cx.notify();
        }
    }

    /// Whether Arke's own index is the backend: `global_search` on, and Everything not answering
    /// instead.
    const fn builtin_wanted(&self) -> bool {
        self.enabled && !self.using_everything()
    }

    /// Runs Arke's own index exactly when `global_search` asks for it and Everything isn't the
    /// backend (R1: Everything indexes already, Arke must not walk the drives again).
    fn sync_service(&mut self, cx: &mut Context<Self>) {
        let want = self.builtin_wanted();
        if want == self.builtin_on {
            return;
        }
        self.builtin_on = want;
        // Dropping the service stops the walk and the watcher.
        self.service = None;
        self.worker = None;
        self.status = IndexStatus::default();
        if want {
            self.start(cx);
        }
        cx.notify();
    }

    /// Follows `search_use_everything`: asks this PC about Everything once when it comes on, and
    /// forgets the answer when it goes off (Arke's own index takes over again).
    fn sync_everything(&mut self, cx: &mut Context<Self>) {
        if !self.use_everything || !self.everything_allowed {
            if self.everything != EverythingState::Unavailable {
                self.everything = EverythingState::Unavailable;
                // Explorer drops what it showed from Everything.
                self.everything_revision = self.everything_revision.wrapping_add(1);
                cx.notify();
            }
            self.everything_live = None;
            self.everything_services.clear();
            self.db_polling = false;
            self.probed = false;
            return;
        }
        if !self.probed {
            self.probed = true;
            self.probe();
        }
    }

    /// Asks a background thread what this PC has: a `FindWindowW` per variant and the services,
    /// all quick, but not on the UI thread.
    fn probe(&self) {
        let backend = Arc::clone(&self.backend);
        let tx = self.everything_tx.clone();
        crate::explorer::spawn_thread("everything-probe", move || {
            let _ = tx.send(EverythingMsg::ProbeDone(backend.probe()));
        });
    }

    /// Handles one report from an Everything thread.
    fn on_everything(&mut self, msg: EverythingMsg, cx: &mut Context<Self>) {
        match msg {
            EverythingMsg::ProbeDone(probe) => self.apply_probe(probe, cx),
            EverythingMsg::LiveFound(live) => self.enter_live(live, cx),
            EverythingMsg::LaunchFailed(variant) => self.launch_failed(variant, cx),
            EverythingMsg::TryStart => self.start_everything(cx),
            EverythingMsg::QueryFailed => self.query_failed(cx),
        }
    }

    /// Starts from what a probe found.
    fn apply_probe(&mut self, probe: Probe, cx: &mut Context<Self>) {
        self.everything_services = probe.services;
        match probe.live {
            Some(live) => self.enter_live(live, cx),
            // Installed but not running: the first search starts it, once.
            None if !self.everything_services.is_empty() => {
                self.set_everything(EverythingState::InstalledOffline, cx);
            }
            None => {
                self.everything_live = None;
                self.set_everything(EverythingState::Unavailable, cx);
            }
        }
    }

    /// A client answers: queries run now if its database is in memory, and once it is otherwise.
    fn enter_live(&mut self, live: LiveIpc, cx: &mut Context<Self>) {
        self.everything_live = Some(live);
        if live.db_loaded {
            self.set_everything(EverythingState::Ready, cx);
        } else {
            self.set_everything(EverythingState::LoadingDb, cx);
            self.poll_database();
        }
    }

    /// Waits for Everything's database in the background: its client answers before its index is
    /// in memory, and a query then would come back empty.
    fn poll_database(&mut self) {
        if self.db_polling {
            return;
        }
        self.db_polling = true;
        let backend = Arc::clone(&self.backend);
        let tx = self.everything_tx.clone();
        crate::explorer::spawn_thread("everything-db", move || {
            let deadline = Instant::now() + DB_POLL_MAX;
            while Instant::now() < deadline {
                std::thread::sleep(DB_POLL_INTERVAL);
                let Some(live) = backend.probe().live else {
                    // The client went away again: the next query reports it.
                    return;
                };
                if live.db_loaded {
                    let _ = tx.send(EverythingMsg::LiveFound(live));
                    return;
                }
            }
            log::info!("Everything's database is still loading after {DB_POLL_MAX:?}");
        });
    }

    /// Starts an installed client in the background, silently (`-startup` into the tray). One
    /// attempt per variant per cooldown window, so typing a query doesn't start it over and over.
    fn start_everything(&mut self, cx: &mut Context<Self>) {
        let now = Instant::now();
        let Some(variant) = self
            .everything_services
            .iter()
            .map(|service| service.variant)
            .find(|variant| self.launch_tracker.can_try(*variant, now))
        else {
            // Everything may not be tried again yet: a search falls back to Arke's own index.
            return;
        };
        self.launch_tracker.record(variant, now);
        self.set_everything(EverythingState::Starting, cx);
        let backend = Arc::clone(&self.backend);
        let tx = self.everything_tx.clone();
        crate::explorer::spawn_thread("everything-start", move || {
            // Its window may have appeared since the probe (Everything was already starting, or
            // another program opened it).
            if let Some(live) = backend.probe().live {
                let _ = tx.send(EverythingMsg::LiveFound(live));
                return;
            }
            if let Err(error) = backend.launch(variant) {
                log::warn!("cannot start Everything ({variant:?}): {error}");
                let _ = tx.send(EverythingMsg::LaunchFailed(variant));
                return;
            }
            let deadline = Instant::now() + LAUNCH_WAIT;
            while Instant::now() < deadline {
                std::thread::sleep(LAUNCH_POLL_INTERVAL);
                if let Some(live) = backend.probe().live {
                    let _ = tx.send(EverythingMsg::LiveFound(live));
                    return;
                }
            }
            log::info!("Everything ({variant:?}) did not answer within {LAUNCH_WAIT:?}");
            let _ = tx.send(EverythingMsg::LaunchFailed(variant));
        });
    }

    /// The other installed variant gets its own attempt (1.4 before 1.5a); after that Arke's own
    /// index answers until the cooldown passes.
    fn launch_failed(&mut self, variant: EverythingVariant, cx: &mut Context<Self>) {
        let now = Instant::now();
        let next = self.everything_services.iter().any(|service| {
            service.variant != variant && self.launch_tracker.can_try(service.variant, now)
        });
        if next {
            self.start_everything(cx);
        } else {
            self.set_everything(EverythingState::FailedCooldown, cx);
        }
    }

    /// Everything stopped answering a query (it may have been closed): the start attempts are
    /// forgotten, so the next search may start it again, and Arke's own index answers meanwhile.
    fn query_failed(&mut self, cx: &mut Context<Self>) {
        log::info!("Everything cannot answer: Arke's own index answers instead");
        self.everything_live = None;
        self.launch_tracker.reset();
        self.set_everything(EverythingState::FailedCooldown, cx);
    }

    /// Moves to `state`, telling whoever watches when the backend it sees changes.
    fn set_everything(&mut self, state: EverythingState, cx: &mut Context<Self>) {
        if self.everything == state {
            return;
        }
        self.everything = state;
        // Explorer re-runs the pending query when this moves (`total_count` doesn't).
        self.everything_revision = self.everything_revision.wrapping_add(1);
        if state != EverythingState::LoadingDb {
            self.db_polling = false;
        }
        // Whether Arke's own index runs depends on it (`sync`'s service half; the settings this
        // state machine reads can't have changed here).
        self.sync_service(cx);
        cx.notify();
    }

    /// Whether an installed Everything may be started now (its cooldown passed).
    fn can_retry_launch(&self) -> bool {
        let now = Instant::now();
        self.everything_services
            .iter()
            .any(|service| self.launch_tracker.can_try(service.variant, now))
    }

    fn start(&mut self, cx: &mut Context<Self>) {
        let fs = Arc::clone(&self.fs);
        let shell = Arc::clone(&self.shell);
        let roots = self.roots.clone();
        let real = matches!(roots, Roots::LocalDrives);
        let skip_build_dirs = self.skip_build_dirs;
        let skipped_drives = self.skipped_drives.clone();
        let excluded = self.excluded.clone();
        let cache = self.cache.clone();
        let (changed_tx, changed_rx) = flume::unbounded::<()>();
        let (service_tx, service_rx) =
            flume::bounded::<(Arc<IndexService>, bool, Option<String>)>(1);
        crate::explorer::spawn_thread("index-roots", move || {
            // The background service only applies to real drives, not the fake ones in tests.
            let installed = matches!(roots, Roots::LocalDrives) && arke_indexd::client::installed();
            let outdated = installed
                .then(|| service_outdated(arke_indexd::client::installed_version()))
                .flatten();
            let roots = match roots {
                Roots::Fixed(roots) => roots,
                Roots::LocalDrives => local_drives(shell.as_ref()),
            };
            let roots = without_skipped(roots, &skipped_drives);
            log::info!("global search index roots: {roots:?}");
            let options = local_index_options(
                roots,
                cache,
                installed.then(|| {
                    Arc::new(arke_indexd::client::ServiceJournal::new()) as Arc<dyn Journal>
                }),
                can_build(real),
                skip_build_dirs,
                excluded,
            );
            let service = IndexService::start(fs, options, move || {
                let _ = changed_tx.send(());
            });
            // Receiver already gone (turned off again): the service drops here and stops.
            let _ = service_tx.send((Arc::new(service), installed, outdated));
        });
        self.worker = Some(cx.spawn(async move |this, cx| {
            let Ok((service, installed, outdated)) = service_rx.recv_async().await else {
                return;
            };
            let stored = this.update(cx, |this, cx| {
                this.service = Some(service);
                this.service_installed = Some(installed);
                this.service_outdated = outdated;
                this.refresh_status(cx);
            });
            if stored.is_err() {
                return;
            }
            // The service notifies on status changes, and periodically while building.
            while changed_rx.recv_async().await.is_ok() {
                while changed_rx.try_recv().is_ok() {}
                if this.update(cx, Self::refresh_status).is_err() {
                    return;
                }
            }
        }));
    }

    /// Sync network locations with settings: stop removed ones (dropping the service stops
    /// watching), start new ones.
    fn sync_net(&mut self, want: &[PathBuf], cx: &mut Context<Self>) {
        let before = self.net.len();
        self.net.retain(|n| want.contains(&n.root));
        let mut changed = before != self.net.len();
        for root in want {
            if !self.net.iter().any(|n| n.root == *root) {
                self.net.push(NetIndex {
                    root: root.clone(),
                    service: None,
                    status: IndexStatus::default(),
                    offline: false,
                    // Fake test drives count as awake from the start.
                    awake: !matches!(self.roots, Roots::LocalDrives),
                    worker: None,
                });
                self.start_net(root.clone(), cx);
                changed = true;
            }
        }
        self.publish_net();
        if changed {
            cx.notify();
        }
    }

    /// Makes the network locations' indexes available to searches below them
    /// ([`indexed_tree`]).
    fn publish_net(&self) {
        *NET_SERVICES.write() = self.net.iter().filter_map(|n| n.service.clone()).collect();
    }

    /// Start indexing a network location. If not opened yet this session (NAS may be asleep), read
    /// only the cache. If opened, probe the server (a few seconds max): reachable means watch and
    /// rewalk when stale (weekly, one connection); otherwise cache only.
    fn start_net(&mut self, root: PathBuf, cx: &mut Context<Self>) {
        let fs = Arc::clone(&self.fs);
        let real = matches!(self.roots, Roots::LocalDrives);
        let awake = self.net.iter().any(|n| n.root == root && n.awake);
        let skip_build_dirs = self.skip_build_dirs;
        let cache_dir = self
            .cache
            .as_ref()
            .and_then(|c| c.parent())
            .map(std::path::Path::to_path_buf);
        let (changed_tx, changed_rx) = flume::unbounded::<()>();
        let (service_tx, service_rx) = flume::bounded::<(Arc<IndexService>, bool)>(1);
        let key = root.clone();
        crate::explorer::spawn_thread("index-net", move || {
            let online = awake && (!real || reachable(&root));
            log::info!(
                "global search: network location {} ({})",
                root.display(),
                match (awake, online) {
                    (false, _) => "not opened yet, using last cache",
                    (true, true) => "reachable",
                    (true, false) => "unreachable, using last cache",
                }
            );
            // A drive letter mapped to another share gets another cache.
            let target = real
                .then(|| {
                    use arke_core::net::NetProbe as _;
                    crate::win_net::WinNetProbe.unc(&root)
                })
                .flatten();
            let cache = cache_dir.map(|dir| dir.join(net_cache_name(&root, target.as_deref())));
            let options = IndexOptions {
                roots: vec![root],
                cache,
                // Each listing waits on the server: several at once, but few enough that the NAS
                // still answers everyone else.
                threads: NET_THREADS,
                thread_init: Arc::new(crate::win::lower_io_priority),
                // The watcher keeps it current while Arke runs; changes made while it was closed come
                // in with a daily rewalk, which lists again only folders that may have changed.
                refresh_after: std::time::Duration::from_hours(24),
                journal: None,
                can_build: can_build(real),
                skip_build_dirs,
                passive: !online,
                excluded: Vec::new(),
                max_items: Some(NET_MAX_ITEMS),
                // After the first walk, folders whose contents can't have changed aren't listed again.
                incremental: true,
            };
            let service = IndexService::start(fs, options, move || {
                let _ = changed_tx.send(());
            });
            let _ = service_tx.send((Arc::new(service), awake && !online));
        });
        let slot = key.clone();
        let worker = cx.spawn(async move |this, cx| {
            let Ok((service, offline)) = service_rx.recv_async().await else {
                return;
            };
            let key2 = key.clone();
            let stored = this.update(cx, move |this, cx| {
                if let Some(net) = this.net.iter_mut().find(|n| n.root == key2) {
                    net.service = Some(service);
                    net.offline = offline;
                }
                this.refresh_status(cx);
            });
            if stored.is_err() {
                return;
            }
            while changed_rx.recv_async().await.is_ok() {
                while changed_rx.try_recv().is_ok() {}
                if this.update(cx, Self::refresh_status).is_err() {
                    return;
                }
            }
        });
        if let Some(net) = self.net.iter_mut().find(|n| n.root == slot) {
            net.worker = Some(worker);
        }
    }

    /// A path was opened: if it's inside a network location that isn't awake yet, wake its index
    /// (the NAS is up, so it can update).
    pub(crate) fn wake(path: &std::path::Path, cx: &mut App) {
        let Some(global) = Self::global(cx) else {
            return;
        };
        let lower = path.to_string_lossy().to_lowercase();
        let sleeping: Vec<PathBuf> = global
            .read(cx)
            .net
            .iter()
            .filter(|n| !n.awake && lower.starts_with(&n.root.to_string_lossy().to_lowercase()))
            .map(|n| n.root.clone())
            .collect();
        if sleeping.is_empty() {
            return;
        }
        global.update(cx, |this, cx| {
            for root in sleeping {
                if let Some(net) = this.net.iter_mut().find(|n| n.root == root) {
                    log::info!("global search: {} opened, updating index", root.display());
                    net.awake = true;
                    net.service = None;
                    net.worker = None;
                    net.offline = false;
                    this.start_net(root, cx);
                }
            }
            this.publish_net();
            cx.notify();
        });
    }

    /// Arke regained focus: probe previously unreachable network locations and restart the ones
    /// that respond.
    pub(crate) fn recheck_network(&mut self, cx: &mut Context<Self>) {
        let offline: Vec<PathBuf> = self
            .net
            .iter()
            .filter(|n| n.offline && n.service.is_some())
            .map(|n| n.root.clone())
            .collect();
        if offline.is_empty() {
            return;
        }
        let (tx, rx) = flume::bounded::<Vec<PathBuf>>(1);
        crate::explorer::spawn_thread("index-net-recheck", move || {
            let _ = tx.send(offline.into_iter().filter(|r| reachable(r)).collect());
        });
        cx.spawn(async move |this, cx| {
            let Ok(back) = rx.recv_async().await else {
                return;
            };
            let _ = this.update(cx, |this, cx| {
                for root in back {
                    if let Some(net) = this.net.iter_mut().find(|n| n.root == root) {
                        net.service = None;
                        net.worker = None;
                        net.offline = false;
                        this.start_net(root, cx);
                    }
                }
                this.publish_net();
            });
        })
        .detach();
    }

    /// Item count of local plus network indexes; `None` until the local index is built.
    pub(crate) fn total_count(&self) -> Option<usize> {
        let net: usize = self.net.iter().filter_map(|n| n.status.count).sum();
        self.status.count.map(|n| n + net)
    }

    fn refresh_status(&mut self, cx: &mut Context<Self>) {
        self.publish_net();
        for net in &mut self.net {
            let status = net.service.as_ref().map_or_default(|s| s.status());
            if status != net.status {
                net.status = status;
                cx.notify();
            }
        }
        let status = self.service.as_ref().map_or_default(|s| s.status());
        if status != self.status {
            self.status = status;
            cx.notify();
        }
    }

    /// The local drives' index service, for folder sizes (it answers only for volumes it follows
    /// live through the change journal).
    pub(crate) fn local_service(cx: &App) -> Option<Arc<IndexService>> {
        Self::global(cx).and_then(|g| g.read(cx).service.clone())
    }

    /// Query in the background; `None` when there's no index yet. Names that match as typed
    /// come first (#396); similar ones (fuzzy) are looked for when `similar` asks, or when nothing
    /// matches as typed, and only if the query can have any ([`iq::has_similar`]).
    ///
    /// Which backend answers: Everything when it is up (R1), Arke's own index otherwise. While
    /// Everything is being started or loads its database nothing answers yet — Explorer re-runs
    /// the query when [`Self::everything_revision`] moves.
    pub(crate) fn search(
        &self,
        query: String,
        limit: usize,
        similar: bool,
        cx: &App,
    ) -> Option<Task<Found>> {
        if self.use_everything && self.everything_allowed {
            match self.everything {
                EverythingState::Ready => {
                    return self.search_everything(query, limit, similar, cx);
                }
                // Installed but not running: the first search starts it (once, then the cooldown
                // holds), and the query runs when it is up.
                EverythingState::InstalledOffline => {
                    let _ = self.everything_tx.send(EverythingMsg::TryStart);
                    return None;
                }
                EverythingState::Starting | EverythingState::LoadingDb => return None,
                // Another go is due once the cooldown passed; until then Arke's own index
                // answers (AC4).
                EverythingState::FailedCooldown if self.can_retry_launch() => {
                    let _ = self.everything_tx.send(EverythingMsg::TryStart);
                    return None;
                }
                EverythingState::FailedCooldown | EverythingState::Unavailable => {}
            }
        }
        self.search_index(query, limit, similar, cx)
    }

    /// [`Self::search`] over Arke's own index (local drives and network locations).
    fn search_index(
        &self,
        query: String,
        limit: usize,
        similar: bool,
        cx: &App,
    ) -> Option<Task<Found>> {
        let service = self.service.clone()?;
        let net: Vec<Arc<IndexService>> =
            self.net.iter().filter_map(|n| n.service.clone()).collect();
        let history = crate::search_history::SearchHistory::snapshot_for_search(cx);
        let signals = rank_signals(history.clone());
        // Set when the returned task is dropped: the caller replaced it with a newer query, so
        // this one stops scanning instead of finishing for nobody.
        let cancel = Arc::new(AtomicBool::new(false));
        // Its own thread rather than the executor's pool: reading visited items from disk blocks.
        let (tx, rx) = flume::bounded(1);
        let flag = Arc::clone(&cancel);
        crate::explorer::spawn_thread("global-search", move || {
            let cancel = flag.as_ref();
            let clock = crate::win::clock();
            // Top hits from each index, merged and ordered by match quality, then by what the
            // user opens and where it is (`arke_core::rank`).
            let pass = |names: NameMatch| -> Option<Vec<IndexHit>> {
                let mut hits = service.search_until(&query, clock, names, limit, false, cancel)?;
                for service in &net {
                    hits.extend(service.search_until(&query, clock, names, limit, false, cancel)?);
                }
                if cancel.load(Ordering::Relaxed) {
                    return None;
                }
                // Visited items the local index matched but didn't rank high enough to return.
                // Not for network locations: reading an item there can hang on a sleeping NAS.
                let extra = history.as_ref().map_or_else(Vec::new, |history| {
                    service.frecent_hits(&query, clock, names, false, history, FRECENT_MAX)
                });
                let parsed = iq::Query {
                    names,
                    ..iq::Query::parse(&query, clock)
                };
                Some(arke_core::rank::merge(
                    hits, extra, &parsed, &signals, limit,
                ))
            };
            let Some(exact) = pass(NameMatch::Exact) else {
                return;
            };
            let wanted = (similar || exact.is_empty())
                && iq::has_similar(&iq::Query::parse(&query, clock).text);
            let similar = if wanted {
                let Some(similar) = pass(NameMatch::Similar) else {
                    return;
                };
                Some(similar)
            } else {
                None
            };
            let _ = tx.send(Found { exact, similar });
        });
        Some(cx.background_executor().spawn(async move {
            let _cancel_on_drop = CancelOnDrop(cancel);
            rx.recv_async().await.unwrap_or_default()
        }))
    }

    /// [`Self::search`] through Everything: one IPC query per pass on its own thread, and the
    /// network locations' indexes merged in when `global_search` has some.
    fn search_everything(
        &self,
        query: String,
        limit: usize,
        similar: bool,
        cx: &App,
    ) -> Option<Task<Found>> {
        let live = self.everything_live?;
        let backend = Arc::clone(&self.backend);
        let fs = Arc::clone(&self.fs);
        let net: Vec<Arc<IndexService>> =
            self.net.iter().filter_map(|n| n.service.clone()).collect();
        let rules = everything_query::Rules {
            skipped_drives: self.skipped_drives.clone(),
            excluded: self.excluded.clone(),
            skip_build_dirs: self.skip_build_dirs,
            // The index lists no hidden items in a whole-PC query either.
            show_hidden: false,
        };
        let history = crate::search_history::SearchHistory::snapshot_for_search(cx);
        let signals = rank_signals(history.clone());
        let cancel = Arc::new(AtomicBool::new(false));
        let (tx, rx) = flume::bounded(1);
        let flag = Arc::clone(&cancel);
        let everything_tx = self.everything_tx.clone();
        crate::explorer::spawn_thread("everything-search", move || {
            let cancel = flag.as_ref();
            let clock = crate::win::clock();
            let Some(mut found) = everything_query::search(
                backend.as_ref(),
                live,
                &query,
                limit,
                similar,
                &rules,
                history.as_deref(),
                &signals,
                fs.as_ref(),
                clock,
                cancel,
            ) else {
                // A replaced query sends nothing; otherwise Everything stopped answering, and
                // the worker falls back to Arke's own index.
                if !cancel.load(Ordering::Relaxed) {
                    let _ = everything_tx.send(EverythingMsg::QueryFailed);
                    let _ = tx.send(Found::default());
                }
                return;
            };
            if !net.is_empty() && !cancel.load(Ordering::Relaxed) {
                // Network shares keep their own index (`global_search`): their hits join
                // Everything's, ranked together as with the built-in index.
                let merge = |hits: Vec<IndexHit>, names: NameMatch| -> Option<Vec<IndexHit>> {
                    let mut net_hits: Vec<IndexHit> = Vec::new();
                    for service in &net {
                        net_hits.extend(
                            service.search_until(&query, clock, names, limit, false, cancel)?,
                        );
                    }
                    let matching = iq::Query {
                        names,
                        ..iq::Query::parse(&iq::without_content(&query), clock)
                    };
                    Some(arke_core::rank::merge(
                        hits, net_hits, &matching, &signals, limit,
                    ))
                };
                let Some(exact) = merge(std::mem::take(&mut found.exact), NameMatch::Exact) else {
                    return;
                };
                found.exact = exact;
                if let Some(similar) = found.similar.take() {
                    let Some(similar) = merge(similar, NameMatch::Similar) else {
                        return;
                    };
                    found.similar = Some(similar);
                }
            }
            let _ = tx.send(Found {
                exact: found.exact,
                similar: found.similar,
            });
        });
        Some(cx.background_executor().spawn(async move {
            let _cancel_on_drop = CancelOnDrop(cancel);
            rx.recv_async().await.unwrap_or_default()
        }))
    }

    /// Install or remove the background service (UAC prompt). Restarts indexing afterwards to use
    /// (or stop using) the journal.
    pub(crate) fn set_service(&mut self, install: bool, cx: &mut Context<Self>) {
        if self.service_busy {
            return;
        }
        // Single binary: the service is `arke.exe --indexd …` (copied to Program Files on install).
        let Ok(exe) = std::env::current_exe() else {
            return;
        };
        self.service_busy = true;
        cx.notify();
        let (tx, rx) = flume::bounded::<bool>(1);
        crate::explorer::spawn_thread("index-service-setup", move || {
            let args = if install {
                let Some(sid) = arke_indexd::sec::current_user_sid() else {
                    let _ = tx.send(false);
                    return;
                };
                format!("--indexd install --user {sid}")
            } else {
                "--indexd uninstall".to_string()
            };
            let ok = match crate::win::run_elevated(&exe, &args) {
                Ok(0) => true,
                Ok(code) => {
                    log::warn!(
                        "background service {} failed (exit code {code})",
                        if install { "install" } else { "removal" }
                    );
                    false
                }
                // e.g. the user declined the UAC prompt
                Err(err) => {
                    log::info!(
                        "background service {} not done: {err}",
                        if install { "install" } else { "removal" }
                    );
                    false
                }
            };
            let _ = tx.send(ok);
        });
        cx.spawn(async move |this, cx| {
            let ok = rx.recv_async().await.unwrap_or(false);
            let _ = this.update(cx, |this, cx| {
                this.service_busy = false;
                if ok && this.builtin_on {
                    // Restart: query the service and choose journal or watcher.
                    this.service = None;
                    this.worker = None;
                    this.status = IndexStatus::default();
                    this.start(cx);
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Rewalk everything ("Rebuild").
    pub(crate) fn rebuild(&self) {
        if let Some(service) = &self.service {
            service.rebuild();
        }
    }
}

/// The installed service's version if it isn't this Arke's (`installed`: what its program says;
/// `None` when that can't be read, e.g. the file is gone, which an update repairs too).
fn service_outdated(installed: Option<String>) -> Option<String> {
    match installed {
        Some(v) if v == crate::build_info::VERSION => None,
        Some(v) => {
            log::info!(
                "search service is version {v}, Arke is {}: Settings › Search offers to update it",
                crate::build_info::VERSION
            );
            Some(v)
        }
        None => {
            log::info!(
                "search service program has no readable version; Settings offers to update it"
            );
            Some(String::from("?"))
        }
    }
}

/// What a "this PC" query found: the names that match as typed and, when looked for, the similar
/// ones (fuzzy, the exact ones left out).
#[derive(Default)]
pub(crate) struct Found {
    pub(crate) exact: Vec<IndexHit>,
    /// `None` when similar names weren't looked for.
    pub(crate) similar: Option<Vec<IndexHit>>,
}

/// Sets the flag when dropped (a search task dropped before its result arrived).
struct CancelOnDrop(Arc<AtomicBool>);

impl Drop for CancelOnDrop {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Relaxed);
    }
}

/// Options for the local drives index. Shared with `--bench index` (see `bench_index.rs`) so the
/// benchmark builds exactly what the app builds.
pub(crate) fn local_index_options(
    roots: Vec<PathBuf>,
    cache: Option<PathBuf>,
    journal: Option<Arc<dyn Journal>>,
    can_build: Arc<dyn Fn() -> bool + Send + Sync>,
    skip_build_dirs: bool,
    excluded: Vec<PathBuf>,
) -> IndexOptions {
    // Half the cores (max 8) so indexing doesn't saturate small machines.
    let threads =
        (std::thread::available_parallelism().map_or(4, std::num::NonZero::get) / 2).clamp(1, 8);
    IndexOptions {
        roots,
        cache,
        threads,
        thread_init: Arc::new(crate::win::lower_io_priority),
        // An index under a day old is used as is, no rescan at startup (changes while closed wait
        // for the scheduled rebuild).
        refresh_after: std::time::Duration::from_hours(24),
        journal,
        can_build,
        skip_build_dirs,
        passive: false,
        excluded,
        max_items: None,
        incremental: false,
    }
}

/// Drops the drives the user excluded in settings.
pub(crate) fn without_skipped(roots: Vec<PathBuf>, skipped: &[PathBuf]) -> Vec<PathBuf> {
    roots
        .into_iter()
        .filter(|r| !skipped.iter().any(|s| same_path(s, r)))
        .collect()
}

/// When a walk may run: real drives check system resources (defer under memory pressure or battery
/// saver); fake test drives always can.
fn can_build(real: bool) -> Arc<dyn Fn() -> bool + Send + Sync> {
    if real {
        Arc::new(crate::win::background_work_ok)
    } else {
        Arc::new(|| true)
    }
}

/// Whether the server is reachable (network locations; local is always reachable). Takes a few
/// seconds at most; call from a background thread.
fn reachable(root: &std::path::Path) -> bool {
    use arke_core::net::{NetProbe, Reach};
    let probe = crate::win_net::WinNetProbe;
    let Some(server) = probe
        .unc(root)
        .and_then(|unc| arke_core::net::server_of(&unc))
    else {
        return true;
    };
    !matches!(probe.reach(&server), Reach::Down | Reach::NoSuchHost)
}

/// Cache file name of a network location's index. A mapped drive's name also covers the share it
/// points to (`target`), so remapping the letter to another share starts a new index instead of
/// using the old share's; a `\\server\share` location keeps the name it always had.
fn net_cache_name(root: &std::path::Path, target: Option<&std::path::Path>) -> String {
    let hash = match target.filter(|t| !same_path(t, root)) {
        Some(target) => fnv(&PathBuf::from(format!(
            "{}|{}",
            root.display(),
            target.display()
        ))),
        None => fnv(root),
    };
    format!("index-net-{hash:016x}.bin")
}

/// Hash for network cache file names (FNV-1a, case-insensitive, stable across versions).
fn fnv(path: &std::path::Path) -> u64 {
    path.to_string_lossy()
        .to_lowercase()
        .bytes()
        .fold(0xcbf2_9ce4_8422_2325, |h, b| {
            (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3)
        })
}

/// Network locations to index, each part of a share once: a mapped drive and the same
/// `\\server\share` (both added automatically when the share was opened both ways), or a folder
/// inside another location, would walk the same files twice and list them twice. The first of two
/// equal ones stays. `unc` gives where a mapped drive points.
fn one_walk_per_share(
    roots: Vec<PathBuf>,
    unc: impl Fn(&std::path::Path) -> Option<PathBuf>,
) -> Vec<PathBuf> {
    let keys: Vec<String> = roots
        .iter()
        .map(|root| {
            unc(root)
                .unwrap_or_else(|| root.clone())
                .to_string_lossy()
                .trim_end_matches(['\\', '/'])
                .to_lowercase()
        })
        .collect();
    let covered = |i: usize| {
        keys.iter().enumerate().any(|(j, other)| {
            j != i
                && ((other == &keys[i] && j < i)
                    || keys[i]
                        .strip_prefix(other.as_str())
                        .is_some_and(|rest| rest.starts_with('\\')))
        })
    };
    roots
        .into_iter()
        .enumerate()
        .filter(|&(i, ref root)| {
            let keep = !covered(i);
            if !keep {
                log::info!(
                    "global search: {} is already indexed through another location",
                    root.display()
                );
            }
            keep
        })
        .map(|(_, root)| root)
        .collect()
}

/// Same path, ignoring case and trailing `\`
pub(crate) fn same_path(a: &std::path::Path, b: &std::path::Path) -> bool {
    let key = |p: &std::path::Path| {
        p.to_string_lossy()
            .trim_end_matches(['\\', '/'])
            .to_lowercase()
    };
    key(a) == key(b)
}

/// Whether a local folder is in whole-PC search scope: `Some(true)` searched, `Some(false)`
/// excluded itself. `None` when not applicable (not a whole-PC search at all: network, or no
/// backend answers; or a parent or whole drive excluded; change it there or in settings). Reads
/// settings only; `pc_search` is [`GlobalSearch::enabled`], so the caller decides which backend
/// makes whole-PC search real on this PC.
pub(crate) fn local_search_state(
    st: &crate::settings::Settings,
    path: &std::path::Path,
    pc_search: bool,
) -> Option<bool> {
    if !pc_search || is_network_path(path) {
        return None;
    }
    let within = |root: &std::path::Path| {
        let (p, r) = (
            path.to_string_lossy().to_lowercase(),
            root.to_string_lossy()
                .trim_end_matches(['\\', '/'])
                .to_lowercase(),
        );
        p == r
            || p.strip_prefix(&r)
                .is_some_and(|rest| rest.starts_with('\\'))
    };
    if st.search_excluded.iter().any(|e| same_path(e, path)) {
        return Some(false);
    }
    let skipped = st.search_skipped_drives.iter().any(|d| within(d))
        || st.search_excluded.iter().any(|e| within(e));
    (!skipped).then_some(true)
}

/// Folder context menu "Exclude from this PC search" / "Include in this PC search". Removes the
/// exclusion when it's on this folder; an excluded parent can't be overridden here (use settings).
pub(crate) fn toggle_local_exclusion(path: PathBuf, cx: &mut App) {
    SettingsStore::global(cx).update(cx, |s, cx| {
        s.update(
            |st| {
                let before = st.search_excluded.len();
                st.search_excluded.retain(|e| !same_path(e, &path));
                if st.search_excluded.len() == before {
                    st.search_excluded.push(path);
                }
            },
            cx,
        );
    });
}

/// Roots of local fixed drives (no network or removable drives), each volume once: `subst`
/// drives and extra letters for an already listed volume are left out. Call from a background
/// thread.
pub(crate) fn local_drives(shell: &dyn Shell) -> Vec<PathBuf> {
    let roots = shell
        .load_places()
        .into_iter()
        .filter(|p| matches!(p.kind, PlaceKind::Drive { remote: false, .. }))
        .map(|p| p.path)
        .filter(|p| shell.is_fixed_disk(p))
        .collect();
    distinct_volumes(roots, |root| {
        drive_of(root)
            .and_then(crate::win::dos_device)
            .map(|device| DriveTarget::parse(&device))
    })
}

/// What a drive letter points at, from the DOS device table.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum DriveTarget {
    /// A volume (`\Device\HarddiskVolume3`).
    Volume(String),
    /// A folder on another drive (`subst S: C:\Users\me\Demo` maps S: to `\??\C:\Users\me\Demo`).
    Folder(PathBuf),
}

impl DriveTarget {
    pub(crate) fn parse(device: &str) -> Self {
        match device.strip_prefix(r"\??\") {
            Some(folder) => Self::Folder(PathBuf::from(folder)),
            None => Self::Volume(device.to_ascii_lowercase()),
        }
    }
}

/// Drive letter of a path (`C:\Users` to `C`).
fn drive_of(path: &std::path::Path) -> Option<char> {
    use std::path::{Component, Prefix};
    let Some(Component::Prefix(prefix)) = path.components().next() else {
        return None;
    };
    match prefix.kind() {
        Prefix::Disk(l) | Prefix::VerbatimDisk(l) => Some(char::from(l).to_ascii_uppercase()),
        _ => None,
    }
}

/// Drops roots that would index a volume a second time: a `subst` drive whose folder lies on
/// another root (followed through chained `subst`s), and a second letter for a volume already
/// listed. Roots whose target is unknown are kept.
pub(crate) fn distinct_volumes(
    roots: Vec<PathBuf>,
    target: impl Fn(&std::path::Path) -> Option<DriveTarget>,
) -> Vec<PathBuf> {
    let targets: Vec<Option<DriveTarget>> = roots.iter().map(|r| target(r)).collect();
    let folder_of = |letter: char| {
        roots.iter().zip(&targets).find_map(|(r, t)| match t {
            Some(DriveTarget::Folder(f)) if drive_of(r) == Some(letter) => Some(f.clone()),
            _ => None,
        })
    };
    // Where a subst folder really is: rewrite the drive while it is itself a subst drive.
    let resolve = |folder: &std::path::Path| {
        let mut folder = folder.to_path_buf();
        for _ in 0..8 {
            let Some(base) = drive_of(&folder).and_then(folder_of) else {
                break;
            };
            // Past `C:` and `\`.
            let rest: PathBuf = folder.components().skip(2).collect();
            folder = base.join(rest);
        }
        folder
    };
    let mut volumes: Vec<&str> = Vec::new();
    let mut kept = Vec::with_capacity(roots.len());
    for (root, t) in roots.iter().zip(&targets) {
        match t {
            Some(DriveTarget::Folder(folder)) => {
                let real = resolve(folder);
                let covered = roots.iter().zip(&targets).find(|(r, t)| {
                    !matches!(t, Some(DriveTarget::Folder(_))) && is_within(&real, r.as_path())
                });
                if let Some((other, _)) = covered {
                    log::info!(
                        "global search: {} is {} on {}, not indexed twice",
                        root.display(),
                        real.display(),
                        other.display()
                    );
                    continue;
                }
            }
            Some(DriveTarget::Volume(volume)) => {
                if volumes.contains(&volume.as_str()) {
                    log::info!(
                        "global search: {} is a volume already indexed, skipped",
                        root.display()
                    );
                    continue;
                }
                volumes.push(volume);
            }
            None => {}
        }
        kept.push(root.clone());
    }
    kept
}

/// Whether `path` is `root` or inside it (any letter case).
fn is_within(path: &std::path::Path, root: &std::path::Path) -> bool {
    let p = path.to_string_lossy().to_lowercase();
    let r = root
        .to_string_lossy()
        .trim_end_matches(['\\', '/'])
        .to_lowercase();
    p == r
        || p.strip_prefix(&r)
            .is_some_and(|rest| rest.starts_with('\\'))
}

/// `%LOCALAPPDATA%\Xarke\index.bin` (string handling only).
pub(crate) fn default_cache_path() -> Option<PathBuf> {
    crate::paths::index_cache_file()
}

/// Whether a path is on the network (`\\server\share\…` or a mapped drive). Uses the path and the
/// drive type Windows records, no network access.
pub(crate) fn is_network_path(path: &std::path::Path) -> bool {
    let text = path.to_string_lossy();
    if text.starts_with(r"\\") && !text.starts_with(r"\\?\") && !text.starts_with(r"\\.\") {
        return true;
    }
    path.components().next().is_some_and(|first| {
        let root = PathBuf::from(format!("{}\\", first.as_os_str().to_string_lossy()));
        crate::win::network_drive_roots().contains(&root)
    })
}

/// Whether a network location is in "this PC" search: added explicitly, or (in auto mode) a mapped
/// drive or recent share that isn't excluded.
pub(crate) fn is_searched(st: &crate::settings::Settings, path: &std::path::Path) -> bool {
    st.search_network.iter().any(|p| p == path)
        || (auto_covered(st, path) && !st.search_network_excluded.iter().any(|p| p == path))
}

fn auto_covered(st: &crate::settings::Settings, path: &std::path::Path) -> bool {
    st.search_network_auto
        && (st.net_places.iter().any(|p| p == path)
            || crate::win::network_drive_roots().iter().any(|p| p == path))
}

/// Add to or remove from "this PC" search (sidebar and folder context menus). Auto-added locations
/// use the exclusion list; adding also turns on global search.
pub(crate) fn toggle_network(path: PathBuf, cx: &mut App) {
    SettingsStore::global(cx).update(cx, |s, cx| {
        s.update(
            |st| {
                let auto = auto_covered(st, &path);
                if is_searched(st, &path) {
                    st.search_network.retain(|p| *p != path);
                    if auto && !st.search_network_excluded.contains(&path) {
                        st.search_network_excluded.push(path);
                    }
                } else {
                    st.search_network_excluded.retain(|p| *p != path);
                    if !auto && !st.search_network.contains(&path) {
                        st.search_network.push(path);
                    }
                    st.global_search = true;
                }
            },
            cx,
        );
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The service is outdated when its program reports another version, or none at all.
    #[test]
    fn a_service_from_another_version_is_outdated() {
        assert_eq!(
            service_outdated(Some(crate::build_info::VERSION.to_owned())),
            None
        );
        assert_eq!(
            service_outdated(Some("0.0.1-test".to_owned())),
            Some("0.0.1-test".to_owned())
        );
        assert_eq!(service_outdated(None), Some("?".to_owned()));
    }
    use std::path::Path;

    /// A drive letter mapped to another share gets another cache (its old index is another
    /// share's); a `\\server\share` location keeps the name it always had.
    #[test]
    fn a_remapped_drive_letter_gets_its_own_cache() {
        let p = PathBuf::from;
        let x = p(r"X:\");
        let first = net_cache_name(&x, Some(&p(r"\\10.0.0.1\dad")));
        assert_ne!(first, net_cache_name(&x, Some(&p(r"\\10.0.0.2\other"))));
        assert_eq!(first, net_cache_name(&x, Some(&p(r"\\10.0.0.1\DAD"))));
        let share = p(r"\\nas\share");
        assert_eq!(
            net_cache_name(&share, Some(&share)),
            format!("index-net-{:016x}.bin", fnv(&share))
        );
    }

    /// A share opened both through its mapped drive and as `\\server\share` (both added
    /// automatically) is walked once; so is a folder inside another location.
    #[test]
    fn each_share_is_indexed_once() {
        let p = PathBuf::from;
        let unc = |root: &Path| {
            root.to_string_lossy()
                .starts_with("X:")
                .then(|| p(r"\\10.0.0.1\dad"))
        };
        let roots = vec![
            p(r"X:\"),
            p(r"\\10.0.0.1\DAD"),
            p(r"\\10.0.0.1\dad\Projects"),
            p(r"\\nas\other"),
            p(r"\\nas\other\"),
            p(r"\\nas\other2"),
        ];
        assert_eq!(
            one_walk_per_share(roots, unc),
            [p(r"X:\"), p(r"\\nas\other"), p(r"\\nas\other2")]
        );
        // A folder listed before its share still goes: the share covers it.
        assert_eq!(
            one_walk_per_share(vec![p(r"\\nas\s\sub"), p(r"\\nas\s")], |_| None),
            [p(r"\\nas\s")]
        );
    }

    #[test]
    fn local_folders_can_be_excluded_only_where_they_were_excluded() {
        let p = PathBuf::from;
        let mut st = crate::settings::Settings {
            global_search: true,
            search_excluded: vec![p(r"C:\Games")],
            search_skipped_drives: vec![p(r"D:\")],
            ..crate::settings::Settings::default()
        };
        let on = true;
        assert_eq!(
            local_search_state(&st, Path::new(r"C:\Work"), on),
            Some(true)
        );
        assert_eq!(
            local_search_state(&st, Path::new(r"c:\games"), on),
            Some(false)
        );
        // Parent excluded or whole drive not indexed: can't change it here.
        assert_eq!(
            local_search_state(&st, Path::new(r"C:\Games\Steam"), on),
            None
        );
        assert_eq!(local_search_state(&st, Path::new(r"D:\Media"), on), None);
        assert_eq!(
            local_search_state(&st, Path::new(r"C:\GamesBackup"), on),
            Some(true)
        );
        // Whole-PC search off: the menu item isn't offered at all, whatever settings say.
        assert_eq!(local_search_state(&st, Path::new(r"C:\Work"), false), None);
        assert_eq!(local_search_state(&st, Path::new(r"C:\Games"), false), None);
        // The flag is the backend state, not the built-in setting: Everything answers even with
        // `global_search` off.
        st.global_search = false;
        assert_eq!(
            local_search_state(&st, Path::new(r"C:\Work"), on),
            Some(true)
        );
        assert_eq!(local_search_state(&st, Path::new(r"C:\Work"), false), None);
        assert!(same_path(Path::new(r"C:\Games\"), Path::new(r"c:\GAMES")));
    }

    /// A `subst` drive is a folder of another drive, and a volume can have more than one letter:
    /// each volume is indexed once (a `subst` drive used to be walked a second time).
    #[test]
    fn each_volume_is_indexed_once() {
        let p = PathBuf::from;
        let table = |root: &Path| {
            let device = match root.to_str()? {
                r"C:\" => r"\Device\HarddiskVolume3",
                r"D:\" => r"\Device\HarddiskVolume5",
                // Same volume as D: under a second letter.
                r"E:\" => r"\Device\HARDDISKVOLUME5",
                r"S:\" => r"\??\C:\Users\me\AppData\Local\Temp\Arke Demo",
                // subst of a subst: still on C:.
                r"T:\" => r"\??\S:\nested",
                // subst of a folder on a drive that isn't indexed (skipped in settings).
                r"U:\" => r"\??\F:\Media",
                _ => return None,
            };
            Some(DriveTarget::parse(device))
        };
        let roots = ["C:\\", "D:\\", "E:\\", "S:\\", "T:\\", "U:\\", "V:\\"].map(p);
        assert_eq!(
            distinct_volumes(roots.to_vec(), table),
            ["C:\\", "D:\\", "U:\\", "V:\\"].map(p),
            "S: and T: are folders on C:, E: is D: again; U: and the unknown V: stay"
        );
        // Order doesn't matter: a subst drive listed before its drive is still dropped.
        assert_eq!(
            distinct_volumes(["S:\\", "C:\\"].map(p).to_vec(), table),
            [p("C:\\")]
        );
        assert_eq!(
            DriveTarget::parse(r"\??\C:\Users"),
            DriveTarget::Folder(p(r"C:\Users"))
        );
    }

    /// The real DOS device table: a fixed drive maps to a volume device, never to a folder.
    #[test]
    fn the_system_drive_is_a_volume() {
        let device = crate::win::dos_device('C').expect("C: exists");
        assert!(
            matches!(DriveTarget::parse(&device), DriveTarget::Volume(v) if v.starts_with(r"\device\")),
            "{device}"
        );
    }

    // ───────────── Everything as the whole-PC backend ─────────────

    // A scripted client (`everything::fake`) stands in for the PC's Everything, so these run where
    // none is installed.

    use arke_core::fake::FakeFs;
    use arke_core::{Entry, EntryKind};
    use gpui::TestAppContext;

    use crate::everything::EverythingVariant::{V14, V15a};
    use crate::everything::LaunchError;
    use crate::everything::fake::FakeEverything;

    /// A `GlobalSearch` whose Everything is `fake`: no probe, start or query reaches the PC.
    /// `C:\` holds one file, for the built-in index.
    fn everything_search(
        cx: &TestAppContext,
        fake: FakeEverything,
    ) -> (Entity<GlobalSearch>, Arc<FakeEverything>) {
        // The Everything threads report through flume, which wakes tasks from those threads: the
        // test scheduler has to allow that.
        cx.executor().allow_parking();
        let fake = Arc::new(fake);
        let fs = FakeFs::new();
        fs.insert_dir(
            r"C:\",
            vec![Entry::new("a.txt", EntryKind::File, 1, None, 0)],
        );
        let global = cx.update(|cx| {
            GlobalSearch::init_with_backend(
                fs,
                Arc::new(crate::win::WinShell),
                Roots::Fixed(vec![PathBuf::from(r"C:\")]),
                None,
                Arc::clone(&fake) as Arc<dyn everything::Backend>,
                cx,
            )
        });
        (global, fake)
    }

    /// Reads the state machine's own fields.
    fn read<T>(
        cx: &TestAppContext,
        global: &Entity<GlobalSearch>,
        f: impl FnOnce(&GlobalSearch) -> T,
    ) -> T {
        cx.read_entity(global, |g, _| f(g))
    }

    /// What Everything is doing.
    fn state(cx: &TestAppContext, global: &Entity<GlobalSearch>) -> EverythingState {
        read(cx, global, GlobalSearch::everything_state)
    }

    /// Waits (ten seconds at most) for `done`, handling what the Everything threads report on the
    /// way: they are real threads, so this has to let them run.
    fn wait_for(cx: &mut TestAppContext, what: &str, done: impl Fn(&TestAppContext) -> bool) {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            cx.run_until_parked();
            if done(cx) {
                return;
            }
            assert!(Instant::now() < deadline, "timed out waiting for {what}");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    /// Handles the messages already sent that the UI thread has not picked up yet.
    fn settle(cx: &mut TestAppContext) {
        for _ in 0..20 {
            cx.run_until_parked();
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    /// Runs a whole-PC query, keeping its task alive while it runs (dropping it cancels the
    /// query); `false` when nothing answers the query.
    fn whole_pc_search(cx: &TestAppContext, global: &Entity<GlobalSearch>, query: &str) -> bool {
        let task = cx.update(|cx| global.read(cx).search(query.to_owned(), 10, false, cx));
        task.map(Task::detach).is_some()
    }

    /// No service and no client: this PC is asked once, and Arke's own index answers when
    /// whole-PC search is on (AC4).
    #[gpui::test]
    fn without_everything_the_built_in_index_answers(cx: &mut TestAppContext) {
        let (global, fake) = everything_search(cx, FakeEverything::new(&[]));
        wait_for(cx, "the probe", |_| fake.probes() >= 1);
        settle(cx);
        assert_eq!(state(cx, &global), EverythingState::Unavailable);
        assert!(read(cx, &global, |g| g.everything_services.is_empty()));
        assert!(!read(cx, &global, GlobalSearch::using_everything));
        // Nothing answers yet: no Everything, and no index before it is asked for.
        assert!(!whole_pc_search(cx, &global, "a"));
        cx.update(GlobalSearch::enable);
        wait_for(cx, "the built-in index", |cx| {
            read(cx, &global, |g| g.total_count().is_some())
        });
        assert!(whole_pc_search(cx, &global, "a"));
        assert!(fake.launched().is_empty());
        assert!(fake.queries().is_empty());
        assert_eq!(fake.probes(), 1, "asked once, not on every search");
    }
    /// Everything installed but not running: the first search starts it once, and the query after
    /// that is asked of it.
    #[gpui::test]
    fn a_search_starts_everything_once_and_then_asks_it(cx: &mut TestAppContext) {
        let (global, fake) = everything_search(cx, FakeEverything::new(&[V14]));
        wait_for(cx, "installed but not running", |cx| {
            state(cx, &global) == EverythingState::InstalledOffline
        });
        assert!(
            read(cx, &global, |g| g.using_everything() && g.enabled()),
            "it answers whole-PC search even with `global_search` off"
        );
        // The first search starts a client, and gets no results yet.
        assert!(!whole_pc_search(cx, &global, "report"));
        wait_for(cx, "Everything started", |cx| {
            state(cx, &global) == EverythingState::Ready
        });
        assert_eq!(fake.launched(), [V14]);
        assert!(fake.queries().is_empty(), "the first query waits for it");
        // The next one is asked of Everything, which isn't started again.
        assert!(whole_pc_search(cx, &global, "report"));
        wait_for(cx, "the query", |_| !fake.queries().is_empty());
        let queries = fake.queries();
        // As typed, and similar ones too (its reply matched nothing as typed).
        assert!(queries[0].query.contains("report"), "{}", queries[0].query);
        assert!(queries.iter().all(|query| query.live
            == LiveIpc {
                variant: V14,
                db_loaded: true
            }));
        assert_eq!(fake.launched(), [V14], "not started again");
    }

    /// A client that is still reading its volumes answers no query yet: the poller waits for its
    /// database, and the state moves on when it is loaded.
    #[gpui::test]
    fn everything_answers_once_its_database_loads(cx: &mut TestAppContext) {
        let (global, fake) = everything_search(
            cx,
            FakeEverything::new(&[V14])
                // Still loading when the first probe looks, loaded at the poller's.
                .next_probe(V14, false)
                .next_probe(V14, true),
        );
        wait_for(cx, "the database loading", |cx| {
            state(cx, &global) == EverythingState::LoadingDb
        });
        assert!(!whole_pc_search(cx, &global, "report"));
        assert!(fake.queries().is_empty(), "nothing is asked while it loads");
        assert!(
            fake.launched().is_empty(),
            "a client answers: none to start"
        );
        let revision = read(cx, &global, GlobalSearch::everything_revision);
        wait_for(cx, "the database loaded", |cx| {
            state(cx, &global) == EverythingState::Ready
        });
        assert_eq!(
            read(cx, &global, |g| g.everything_live),
            Some(LiveIpc {
                variant: V14,
                db_loaded: true
            })
        );
        assert!(read(cx, &global, GlobalSearch::everything_revision) > revision);
        assert!(fake.probes() >= 2, "the poller looked again");
        // Queries run now.
        assert!(whole_pc_search(cx, &global, "report"));
        wait_for(cx, "the query", |_| !fake.queries().is_empty());
    }

    /// A start that fails tries the other installed version once, then Arke's own index answers
    /// until the cooldown passes.
    #[gpui::test]
    fn a_failed_start_tries_the_other_version_then_waits(cx: &mut TestAppContext) {
        let (global, fake) = everything_search(
            cx,
            FakeEverything::new(&[V14, V15a]).launch_fails(LaunchError::Spawn(2)),
        );
        wait_for(cx, "installed", |cx| {
            state(cx, &global) == EverythingState::InstalledOffline
        });
        assert_eq!(
            read(cx, &global, |g| g.everything_services.len()),
            2,
            "both versions are offered"
        );
        assert!(!whole_pc_search(cx, &global, "report"));
        wait_for(cx, "the cooldown", |cx| {
            state(cx, &global) == EverythingState::FailedCooldown
        });
        assert_eq!(fake.launched(), [V14, V15a], "each version once");
        assert!(!read(cx, &global, GlobalSearch::using_everything));
        // Inside the cooldown nothing is started, and Arke's own index answers.
        assert!(!whole_pc_search(cx, &global, "report"));
        settle(cx);
        assert_eq!(fake.launched(), [V14, V15a], "no third start inside it");
    }

    /// Everything stops answering a query: the state falls back, and the start attempts it
    /// forgot let the next search start it again.
    #[gpui::test]
    fn a_failed_query_forgets_the_start_attempts(cx: &mut TestAppContext) {
        let (global, fake) = everything_search(cx, FakeEverything::new(&[V14]).query_fails());
        wait_for(cx, "installed", |cx| {
            state(cx, &global) == EverythingState::InstalledOffline
        });
        assert!(!whole_pc_search(cx, &global, "report"));
        wait_for(cx, "Everything started", |cx| {
            state(cx, &global) == EverythingState::Ready
        });
        assert_eq!(fake.launched(), [V14]);
        assert!(whole_pc_search(cx, &global, "report"));
        wait_for(cx, "the failure", |cx| {
            state(cx, &global) == EverythingState::FailedCooldown
        });
        assert_eq!(read(cx, &global, |g| g.everything_live), None);
        assert!(!read(cx, &global, GlobalSearch::using_everything));
        // The cooldown forgot the start attempts: the next search starts it again.
        assert!(!whole_pc_search(cx, &global, "again"));
        wait_for(cx, "a second start", |_| fake.launched().len() == 2);
        assert_eq!(fake.launched(), [V14, V14]);
    }

    /// While Everything answers, Arke runs no index of its own (R1); taking the choice away from
    /// Everything starts it.
    #[gpui::test]
    fn everything_answers_before_any_index_of_arkes_own(cx: &mut TestAppContext) {
        let (global, fake) = everything_search(cx, FakeEverything::new(&[V14]).live(V14, true));
        wait_for(cx, "Everything ready", |cx| {
            state(cx, &global) == EverythingState::Ready
        });
        cx.update(GlobalSearch::enable);
        settle(cx);
        assert!(read(cx, &global, |g| g.enabled() && g.using_everything()));
        assert_eq!(
            read(cx, &global, GlobalSearch::total_count),
            None,
            "no index of Arke's own while Everything answers"
        );
        assert!(whole_pc_search(cx, &global, "report"));
        wait_for(cx, "the query", |_| !fake.queries().is_empty());
        // Turning Everything off in settings puts Arke's own index back in charge.
        cx.update(|cx| {
            SettingsStore::global(cx).update(cx, |s, cx| {
                s.update(|st| st.search_use_everything = false, cx);
            });
        });
        wait_for(cx, "the built-in index", |cx| {
            read(cx, &global, |g| g.total_count().is_some())
        });
        assert_eq!(state(cx, &global), EverythingState::Unavailable);
        assert!(!read(cx, &global, GlobalSearch::using_everything));
        assert!(
            read(cx, &global, GlobalSearch::enabled),
            "the setting is still on"
        );
    }

    /// What answers whole-PC search follows the setting, scope and client state: Everything when
    /// it is usable there, Arke's own index when it isn't.
    #[gpui::test]
    fn everything_decides_what_answers_whole_pc_search(cx: &mut TestAppContext) {
        // Off in settings before it is created: this PC is never asked.
        cx.update(|cx| {
            SettingsStore::global(cx).update(cx, |s, cx| {
                s.update(|st| st.search_use_everything = false, cx);
            });
        });
        let (global, fake) = everything_search(cx, FakeEverything::new(&[V14]).live(V14, true));
        assert_eq!(fake.probes(), 0, "off in settings: never asked");
        // (state, use_everything in settings, allowed here, global_search) -> (enabled, uses it)
        let answers = |cx: &TestAppContext,
                       state: EverythingState,
                       use_everything: bool,
                       allowed: bool,
                       global_search: bool| {
            cx.update(|cx| {
                global.update(cx, |g, _| {
                    g.everything = state;
                    g.use_everything = use_everything;
                    g.everything_allowed = allowed;
                    g.enabled = global_search;
                });
            });
            read(cx, &global, |g| (g.enabled(), g.using_everything()))
        };
        // Everything answering is whole-PC search, whatever the setting says.
        assert_eq!(
            answers(cx, EverythingState::Ready, true, true, false),
            (true, true)
        );
        assert_eq!(
            answers(cx, EverythingState::InstalledOffline, true, true, false),
            (true, true)
        );
        // Being started or loading is also the moment to answer from it, not from an index.
        assert_eq!(
            answers(cx, EverythingState::Starting, true, true, false),
            (true, true)
        );
        assert_eq!(
            answers(cx, EverythingState::LoadingDb, true, true, false),
            (true, true)
        );
        // Out of the running: only the setting decides.
        assert_eq!(
            answers(cx, EverythingState::FailedCooldown, true, true, false),
            (false, false)
        );
        assert_eq!(
            answers(cx, EverythingState::Unavailable, true, true, false),
            (false, false)
        );
        assert_eq!(
            answers(cx, EverythingState::Unavailable, true, true, true),
            (true, false)
        );
        // Off in settings, or a scope that isn't a whole PC (a test's fixed roots).
        assert_eq!(
            answers(cx, EverythingState::Ready, false, true, true),
            (true, false)
        );
        assert_eq!(
            answers(cx, EverythingState::Ready, true, false, false),
            (false, false)
        );
    }
}
