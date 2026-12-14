//! Segmented update downloads: one URL fetched over several `Range` requests at once, each
//! written straight into its offset of the `.part` file, plus the speed the UI shows.
//!
//! Why: one connection to GitHub measured 241-301 KB/s on a line where four reached 536 KB/s and
//! eight 1.06 MB/s, and the portable exe is 57 MB. Checking for updates still uses one connection.
//!
//! Nothing here decides whether a download is trusted: the caller verifies `.minisig`/`.sha256`
//! over the finished file (`update_mirror.rs`, `update.rs`). A server without `Range` support, or
//! a segmented attempt that fails, falls back to the plain single-connection download.

use std::collections::VecDeque;
use std::fs::{File, OpenOptions};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::win_http;

/// How a download ended when it didn't produce an installable file.
#[derive(Debug)]
pub(crate) enum Stop {
    /// The caller's `progress` returned `false`: the user stopped it. Never fall back from this.
    Caller,
    /// Anything else, as an English technical reason for the log only.
    Failed(String),
}

impl std::fmt::Display for Stop {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Caller => f.write_str("stopped"),
            Self::Failed(reason) => f.write_str(reason),
        }
    }
}

/// One download's progress: bytes in place, bytes expected, and the rate now (when it is known).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Download {
    pub(crate) done: u64,
    pub(crate) total: u64,
    /// Bytes per second over the last couple of seconds; `None` before enough has been measured.
    pub(crate) rate: Option<u64>,
}

impl Download {
    /// Progress with no rate measured yet: the state before the first tick, and in tests.
    pub(crate) const fn at(done: u64, total: u64) -> Self {
        Self {
            done,
            total,
            rate: None,
        }
    }
}

/// Downloads `url` into `part` (resuming what a `.part.map` says is already there), calling
/// `progress` about every 100 ms; `false` stops it. Through the HTTP proxy `proxy` when given.
pub(crate) fn download(
    url: &str,
    size: u64,
    part: &Path,
    progress: &mut dyn FnMut(Download) -> bool,
    proxy: Option<&str>,
) -> Result<(), Stop> {
    let Plan { total, parts } = plan(url, size, proxy);
    if parts <= 1 {
        return single(url, part, progress, proxy);
    }
    match parallel(url, total, part, parts, progress, proxy) {
        Ok(()) => Ok(()),
        Err(Stop::Caller) => Err(Stop::Caller),
        Err(Stop::Failed(reason)) => {
            log::info!("segmented download failed ({reason}), trying one connection");
            discard(part);
            single(url, part, progress, proxy)
        }
    }
}

/// How the download will run: bytes expected, and in how many pieces.
struct Plan {
    total: u64,
    parts: u64,
}

/// The plan for `size` bytes from `url`: segmented only when the server serves ranges and the
/// file is big enough for the pieces to pay for themselves. A server holding a different-sized
/// file than the release names is downloaded on one connection instead: the pieces must fit
/// `size`, and the signature check is what says whether the bytes are the right ones.
fn plan(url: &str, size: u64, proxy: Option<&str>) -> Plan {
    let single = Plan {
        total: size,
        parts: 1,
    };
    if size == 0 {
        return single;
    }
    match win_http::probe_range(url, proxy) {
        Ok(win_http::RangeProbe::Ranged(Some(total))) if total != size => {
            log::warn!(
                "the server's file is {total} bytes, the release's is {size}: one connection"
            );
            single
        }
        Ok(win_http::RangeProbe::Ranged(total)) => {
            let total = total.unwrap_or(size);
            Plan {
                total,
                parts: parts_for(total),
            }
        }
        Ok(win_http::RangeProbe::Whole) => single,
        Err(err) => {
            // No answer to the probe is not a reason to skip the download; one connection may
            // still work.
            log::debug!("range probe failed ({err}), one connection");
            single
        }
    }
}

/// Eight pieces from 16 MB up, four from 8 MB, two from 4 MB, one below: a piece under 2 MB
/// costs more in requests than it saves in parallelism.
const fn parts_for(total: u64) -> u64 {
    const MB: u64 = 1024 * 1024;
    if total >= 16 * MB {
        8
    } else if total >= 8 * MB {
        4
    } else if total >= 4 * MB {
        2
    } else {
        1
    }
}

/// `[0, total)` cut into `parts` closed ranges, the last one taking the remainder.
fn segments(total: u64, parts: u64) -> Vec<(u64, u64)> {
    if total == 0 {
        return Vec::new();
    }
    let parts = parts.clamp(1, total);
    let step = total / parts;
    let mut ranges = Vec::with_capacity(parts as usize);
    let mut start = 0;
    for index in 0..parts {
        let end = if index + 1 == parts {
            total - 1
        } else {
            start + step - 1
        };
        ranges.push((start, end));
        start = end + 1;
    }
    ranges
}

/// The segments a `.part.map` doesn't list as finished.
fn missing(segments: &[(u64, u64)], finished: &[(u64, u64)]) -> Vec<(u64, u64)> {
    segments
        .iter()
        .copied()
        .filter(|range| !finished.contains(range))
        .collect()
}

/// What a `.part.map` holds: the total it belongs to, then one `start-end` per finished segment.
/// A map for another total (a new version) is ignored.
struct PartMap {
    path: PathBuf,
    total: u64,
}

impl PartMap {
    fn load(part: &Path, total: u64) -> (Self, Vec<(u64, u64)>) {
        let path = map_path(part);
        let mut finished = Vec::new();
        if let Ok(text) = std::fs::read_to_string(&path) {
            let mut lines = text.lines();
            let ours = lines
                .next()
                .is_some_and(|header| header.trim() == format!("v1 {total}"));
            if ours {
                for line in lines {
                    let Some((start, end)) = line.trim().split_once('-') else {
                        continue;
                    };
                    if let (Ok(start), Ok(end)) = (start.parse(), end.parse()) {
                        finished.push((start, end));
                    }
                }
            }
        }
        (Self { path, total }, finished)
    }

    /// Notes a segment as in place. Written as it arrives, so a quit keeps the finished ones.
    fn record(&self, range: (u64, u64)) {
        let new = !self.path.is_file();
        let Ok(mut file) = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.path)
        else {
            return;
        };
        let header = if new {
            format!("v1 {}\n", self.total)
        } else {
            String::new()
        };
        let _ = io::Write::write_all(
            &mut file,
            format!("{header}{}-{}\n", range.0, range.1).as_bytes(),
        );
    }
}

/// `<asset>.part` → `<asset>.part.map`.
fn map_path(part: &Path) -> PathBuf {
    part.with_extension("part.map")
}

/// Removes `part` and its map (a different source, a failed check, a finished install).
pub(crate) fn discard(part: &Path) {
    let _ = std::fs::remove_file(part);
    let _ = std::fs::remove_file(map_path(part));
}

/// One connection, resuming what `part` holds (`win_http::get_resumed_via`).
fn single(
    url: &str,
    part: &Path,
    progress: &mut dyn FnMut(Download) -> bool,
    proxy: Option<&str>,
) -> Result<(), Stop> {
    // The map belongs to a segmented file; a plain download starts from what the file holds.
    let _ = std::fs::remove_file(map_path(part));
    let mut file = open_for_write(part)?;
    let mut meter = RateMeter::default();
    let mut stopped = false;
    let outcome = win_http::get_resumed_via(
        url,
        &mut file,
        &mut |done, total| {
            let go = progress(Download {
                done,
                total: total.unwrap_or(0),
                rate: meter.sample(done),
            });
            if !go {
                stopped = true;
            }
            go
        },
        proxy,
    );
    drop(file);
    if stopped {
        return Err(Stop::Caller);
    }
    outcome.map_err(network_error)
}

/// Several connections, each writing its range into `part` at that offset.
fn parallel(
    url: &str,
    total: u64,
    part: &Path,
    parts: u64,
    progress: &mut dyn FnMut(Download) -> bool,
    proxy: Option<&str>,
) -> Result<(), Stop> {
    {
        let file = open_for_write(part)?;
        // Offsets are written out of order: the file must already be its final length.
        if file.metadata().map_err(write_error)?.len() != total {
            file.set_len(total).map_err(write_error)?;
        }
    }
    let (map, finished) = PartMap::load(part, total);
    let plan = segments(total, parts);
    let todo = missing(&plan, &finished);
    let base = total.saturating_sub(todo.iter().map(|(a, b)| b - a + 1).sum::<u64>());
    log::info!(
        "update download: {parts} connections, {} of {} segments left",
        todo.len(),
        plan.len()
    );
    let done = Arc::new(AtomicU64::new(base));
    let stop = Arc::new(AtomicBool::new(false));
    let ended = Arc::new(AtomicUsize::new(0));
    let failure: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));
    let (finished_tx, finished_rx) = std::sync::mpsc::channel();
    let workers = todo.len();
    let mut caller_stopped = false;
    let mut meter = RateMeter::default();
    std::thread::scope(|scope| {
        for (start, end) in &todo {
            let (start, end) = (*start, *end);
            let stop = Arc::clone(&stop);
            let done = Arc::clone(&done);
            let ended = Arc::clone(&ended);
            let failure = Arc::clone(&failure);
            let finished_tx = finished_tx.clone();
            scope.spawn(move || {
                match segment(url, part, start, end, proxy, &stop, &done) {
                    Ok(()) => {
                        let _ = finished_tx.send((start, end));
                    }
                    // A stop we asked for is not a failure.
                    Err(err) if stop.load(Ordering::Relaxed) => {
                        log::debug!("segment {start}-{end}: {err}");
                    }
                    Err(err) => {
                        if let Ok(mut slot) = failure.lock() {
                            slot.get_or_insert(format!("segment {start}-{end}: {err}"));
                        }
                        stop.store(true, Ordering::Relaxed);
                    }
                }
                ended.fetch_add(1, Ordering::Relaxed);
            });
        }
        drop(finished_tx);
        loop {
            let now = done.load(Ordering::Relaxed);
            let shown = Download {
                done: now.min(total),
                total,
                rate: meter.sample(now),
            };
            if !progress(shown) {
                caller_stopped = true;
                stop.store(true, Ordering::Relaxed);
            }
            while let Ok(range) = finished_rx.try_recv() {
                map.record(range);
            }
            if ended.load(Ordering::Relaxed) >= workers {
                break;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    });
    // Segments that ended between the last tick and the join still count.
    while let Ok(range) = finished_rx.try_recv() {
        map.record(range);
    }
    if caller_stopped {
        return Err(Stop::Caller);
    }
    if let Ok(slot) = failure.lock()
        && let Some(reason) = slot.clone()
    {
        return Err(Stop::Failed(reason));
    }
    if done.load(Ordering::Relaxed) < total {
        return Err(Stop::Failed(format!(
            "the segments ended at {} of {total} bytes",
            done.load(Ordering::Relaxed)
        )));
    }
    Ok(())
}

/// One range of the file, written at its offset. Fails when the server sends a different number
/// of bytes than asked.
fn segment(
    url: &str,
    part: &Path,
    start: u64,
    end: u64,
    proxy: Option<&str>,
    stop: &AtomicBool,
    done: &AtomicU64,
) -> Result<(), win_http::HttpError> {
    let file = OpenOptions::new()
        .write(true)
        .open(part)
        .map_err(win_http::HttpError::Write)?;
    let mut writer = SegmentWriter {
        file: &file,
        offset: start,
    };
    let mut seen = 0u64;
    win_http::get_range_via(
        url,
        &mut writer,
        start,
        end,
        &mut |got, _total| {
            if stop.load(Ordering::Relaxed) {
                return false;
            }
            done.fetch_add(got.saturating_sub(seen), Ordering::Relaxed);
            seen = got;
            true
        },
        proxy,
    )?;
    let want = end - start + 1;
    if seen != want {
        return Err(win_http::HttpError::Write(io::Error::new(
            io::ErrorKind::UnexpectedEof,
            format!("{seen} of {want} bytes"),
        )));
    }
    Ok(())
}

/// Writes each chunk at the range's offset: several threads share the file, so no seek cursor.
struct SegmentWriter<'a> {
    file: &'a File,
    offset: u64,
}

impl io::Write for SegmentWriter<'_> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        use std::os::windows::fs::FileExt as _;
        let written = self.file.seek_write(buf, self.offset)?;
        self.offset += written as u64;
        Ok(written)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn open_for_write(part: &Path) -> Result<File, Stop> {
    OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(part)
        .map_err(|err| Stop::Failed(format!("opening {}: {err}", part.display())))
}

fn write_error(err: io::Error) -> Stop {
    Stop::Failed(format!("the download file: {err}"))
}

fn network_error(err: win_http::HttpError) -> Stop {
    match err {
        win_http::HttpError::Stopped => Stop::Failed("stopped".into()),
        err => Stop::Failed(format!("network: {err}")),
    }
}

/// How long the rate looks back, so a burst doesn't read as the whole download's speed.
const SPEED_WINDOW: Duration = Duration::from_secs(2);

/// Bytes per second over the last [`SPEED_WINDOW`]; `None` until there is something to divide.
#[derive(Default)]
struct RateMeter {
    samples: VecDeque<(Instant, u64)>,
}

impl RateMeter {
    fn sample(&mut self, done: u64) -> Option<u64> {
        let now = Instant::now();
        self.samples.push_back((now, done));
        while self.samples.len() > 2 && now.duration_since(self.samples[0].0) > SPEED_WINDOW {
            self.samples.pop_front();
        }
        let (first_at, first_done) = *self.samples.front()?;
        let secs = now.duration_since(first_at).as_secs_f64();
        // Under a second the divisor is noise: a 60 MB/s first read would show, then collapse.
        if secs < 0.75 {
            return None;
        }
        let rate = (done.saturating_sub(first_done) as f64 / secs) as u64;
        (rate > 0).then_some(rate)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The pieces cover `[0, total)` with no gap and no overlap, whatever the size.
    #[test]
    fn segments_cover_the_file_without_gaps() {
        for total in [1, 7, 4096, 57_313_000, 57_313_001] {
            for parts in [1, 2, 4, 8] {
                let ranges = segments(total, parts);
                assert_eq!(ranges.first().map(|r| r.0), Some(0), "{total}/{parts}");
                assert_eq!(
                    ranges.last().map(|r| r.1),
                    Some(total - 1),
                    "{total}/{parts}"
                );
                for pair in ranges.windows(2) {
                    assert_eq!(pair[0].1 + 1, pair[1].0, "{total}/{parts}");
                }
                let sum: u64 = ranges.iter().map(|(a, b)| b - a + 1).sum();
                assert_eq!(sum, total, "{total}/{parts}");
            }
        }
        assert!(segments(0, 8).is_empty());
    }

    /// A piece under 2 MB costs more than it saves.
    #[test]
    fn parts_follow_the_size() {
        const MB: u64 = 1024 * 1024;
        assert_eq!(parts_for(0), 1);
        assert_eq!(parts_for(3 * MB), 1);
        assert_eq!(parts_for(4 * MB), 2);
        assert_eq!(parts_for(8 * MB), 4);
        assert_eq!(parts_for(16 * MB), 8);
        assert_eq!(parts_for(57_313_000), 8);
    }

    /// A map's finished segments are skipped; everything else is downloaded again.
    #[test]
    fn resume_skips_finished_ranges() {
        let plan = segments(1000, 4);
        let finished = vec![plan[0], plan[2]];
        assert_eq!(missing(&plan, &finished), vec![plan[1], plan[3]]);
    }

    /// Segments written out of order land at their offsets, not where the cursor happens to be.
    #[test]
    fn assembly_writes_out_of_order() {
        let dir = std::env::temp_dir().join(format!("arke-parts-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("file.part");
        let total = 1000u64;
        let ranges = segments(total, 4);
        let file = OpenOptions::new()
            .create(true)
            .truncate(true)
            .read(true)
            .write(true)
            .open(&path)
            .unwrap();
        file.set_len(total).unwrap();
        for (index, (start, end)) in ranges.iter().enumerate().rev() {
            let mut writer = SegmentWriter {
                file: &file,
                offset: *start,
            };
            let byte = b'a' + index as u8;
            io::Write::write_all(&mut writer, &vec![byte; (end - start + 1) as usize]).unwrap();
        }
        drop(file);
        let got = std::fs::read(&path).unwrap();
        assert_eq!(got.len() as u64, total);
        for (index, (start, end)) in ranges.iter().enumerate() {
            let byte = b'a' + index as u8;
            assert!(
                got[*start as usize..=*end as usize]
                    .iter()
                    .all(|b| *b == byte),
                "segment {index}"
            );
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// No rate before a measurement spans enough time; a stalled download never reports one.
    #[test]
    fn the_rate_needs_a_window() {
        let mut meter = RateMeter::default();
        assert_eq!(meter.sample(0), None);
        assert_eq!(meter.sample(1024), None);
        std::thread::sleep(Duration::from_millis(800));
        let rate = meter.sample(1_048_576).expect("a second of data");
        assert!(rate > 500_000, "{rate}");
        // The same bytes again after the window: nothing moved, no rate.
        std::thread::sleep(SPEED_WINDOW + Duration::from_millis(100));
        assert_eq!(meter.sample(1_048_576), None);
    }

    /// A caller stop outranks a segment that failed at the same moment: nothing falls back.
    #[test]
    fn a_caller_stop_wins_over_a_failing_segment() {
        let dir = std::env::temp_dir().join(format!("arke-stop-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let part = dir.join("stop.part");
        // Nothing listens on port 9: every segment fails at once.
        let outcome = parallel(
            "https://127.0.0.1:9/x",
            1000,
            &part,
            2,
            &mut |_| false,
            None,
        );
        assert!(matches!(outcome, Err(Stop::Caller)), "{outcome:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The comparison this plan rests on, on a real release asset: one connection against the
    /// segmented path, the same file twice, both byte for byte equal. Needs network (and the
    /// local proxy the measurements went through), so ignored by default:
    /// `cargo test -p arke-app -- --ignored compares_a_real_download`.
    #[test]
    #[ignore = "needs network"]
    fn compares_a_real_download() {
        const URL: &str =
            "https://github.com/XiaM-Admin/XArke/releases/download/v0.43.4/xarke-0.43.4.exe";
        let proxy = Some("127.0.0.1:7890");
        let total = match win_http::probe_range(URL, proxy) {
            Ok(win_http::RangeProbe::Ranged(Some(total))) => total,
            Ok(_) => panic!("the asset serves no ranges or no total"),
            Err(err) => panic!("probe: {err}"),
        };
        let dir = std::env::temp_dir().join(format!("arke-compare-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();

        let one = dir.join("one.part");
        let started = Instant::now();
        single(URL, &one, &mut |_| true, proxy).unwrap_or_else(|err| panic!("one: {err}"));
        let single_secs = started.elapsed().as_secs_f64();

        let parts = parts_for(total);
        let many = dir.join("many.part");
        let started = Instant::now();
        parallel(URL, total, &many, parts, &mut |_| true, proxy)
            .unwrap_or_else(|err| panic!("pieces: {err}"));
        let many_secs = started.elapsed().as_secs_f64();

        let single_bytes = std::fs::read(&one).unwrap();
        let many_bytes = std::fs::read(&many).unwrap();
        println!(
            "{total} bytes: one connection {single_secs:.1} s ({:.0} KB/s), \
             {parts} pieces {many_secs:.1} s ({:.0} KB/s), {:.2}x",
            total as f64 / single_secs / 1024.,
            total as f64 / many_secs / 1024.,
            single_secs / many_secs
        );
        assert_eq!(single_bytes.len() as u64, total);
        assert!(
            single_bytes == many_bytes,
            "the pieces must rebuild the file"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
