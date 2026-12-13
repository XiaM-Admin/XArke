# Logging Guidelines

## 1. Scope

`arke-app` owns the logger for the GUI process: `crashlog.rs` installs it at startup (`main.rs`, `crashlog::init()`).

## 2. Destination

- Release builds: `%LOCALAPPDATA%\Xarke\arke.log`, written by a background thread; the file restarts at 512 KB.
- Debug builds: stderr. `ARKE_LOG_STDERR` forces stderr in release too.
- Panics log the thread name; hard crashes log exception code, address and faulting module before Windows handles them.
- Before a panic or hard crash, the writer thread is flushed (`crashlog::flush` with a short timeout) so the last lines survive.

## 3. Levels

| Level | Use for |
| --- | --- |
| `error` | An operation the user asked for failed (file copy failed, archive could not open). |
| `warn` | Recoverable platform failures: autostart shortcut not updated, tray icon missing, update check offline. |
| `info` | Lifecycle: launch mode, resident handover, quit, settings migration, folder-handler change. |
| `debug` | Diagnostic detail while reproducing a bug. |

Per-item and per-frame logging stays at `debug`; a busy file list must not flood the 512 KB file.

## 4. Message Style

- English, lowercase sentence, inline captures: `log::warn!("autostart shortcut not updated: {err}")`.
- Name the user-visible operation, not the internal function.
- One log at the decision point; no duplicate logging in the Windows wrapper and its caller.

## 5. Privacy

- Never log passwords, credentials, host keys, tokens, clipboard contents or file contents.
- Paths may appear in the local log; "Report a problem" runs the log through `arke_core::scrub` before sharing.
- The log file is the only support artifact; tests must never write to the user's log file.

## Reference Files

- `crates/app/src/crashlog.rs` — destination, rotation, flush and panic records.
- `crates/app/src/main.rs` — `crashlog::init()` and exit paths that flush.
- `crates/core/src/scrub.rs` — the report scrubber.
