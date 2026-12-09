// Copyright (c) 2026 PotR3288
// SPDX-License-Identifier: BSD-3-Clause
//! Shared tracing subscriber setup for the miners.
//!
//! One registry, one file fmt layer writing `logs/miner.log`, governed by a
//! reloadable `EnvFilter`. The console is NOT a tracing sink: verbose log
//! lines live in the file only, and the console shows curated `eprintln!`
//! lines from the apps (`stderr_colored` below) — plain for ordinary output,
//! colored for important events (block/share submission, rejection, lost
//! connection). `GET /log?lines=N` tails the file, so the path is API
//! surface: keep it stable.
//!
//! This crate owns the subscriber *wiring* only. Individual apps keep their
//! own filter-construction policy (RUST_LOG handling, verbose flags,
//! hashrate-only overrides) and pass the initial filter in. nexus itself must
//! never install a subscriber, only expose these entry points for apps to
//! call once from main.

use std::fs::{File, OpenOptions};
use std::io::{self, IsTerminal, Write};
use std::path::{Path, PathBuf};
use tracing_appender::non_blocking::WorkerGuard;
use tracing_subscriber::{layer::SubscriberExt, reload, util::SubscriberInitExt, EnvFilter};

/// `logs/miner.log` next to the process cwd (the cwd holding config.toml).
/// The `GET /log?lines=N` endpoint tails this file — keep the path stable.
pub fn miner_log_dir() -> PathBuf {
    std::env::current_dir()
        .map(|dir| dir.join("logs"))
        .unwrap_or_else(|_| PathBuf::from("logs"))
}

/// Size cap on the active `logs/miner.log` before it rotates. 100 MiB keeps
/// well over a day of ordinary mining output (hashrate reports, shares,
/// failover events) while bounding the worst case: a runaway log generator
/// used to grow the file unboundedly (12.3 GB in one session, 2026-11-28).
/// One `.1` backup is kept, so steady-state disk use is capped at ~2× the
/// active file.
pub const LOG_ROTATE_BYTES: u64 = 100 * 1024 * 1024;

/// File handle for `logs/miner.log` that rotates to `logs/miner.log.1` when
/// the active file reaches `cap` bytes: the current file is renamed to
/// `miner.log.1` (any previous backup is dropped) and a fresh active file is
/// opened. Writes serialize on the single non-blocking worker thread, so the
/// plain `&mut self` io::Write impl is race-free in production.
pub struct SizeCappedRotatingLog {
    dir: PathBuf,
    cap: u64,
    file: Option<File>,
    written: u64,
}

/// Open the active log file for append, handing it back to the invoking user
/// when running as root via sudo — a root-owned log would lock the operator
/// out of their own logs on the next non-sudo run (append needs write
/// permission), and every rotation re-creates the file, so this runs on each
/// open, not just at startup.
fn open_log_file(path: &Path) -> io::Result<File> {
    let file = OpenOptions::new().create(true).append(true).open(path)?;
    #[cfg(unix)]
    crate::config_util::hand_back_to_sudo_invoker(path);
    Ok(file)
}

impl SizeCappedRotatingLog {
    /// Open (or create) `dir/miner.log`, continuing the existing byte count
    /// so a restart does not immediately re-trigger a rotation.
    pub fn open(dir: &Path, cap: u64) -> io::Result<Self> {
        let path = dir.join("miner.log");
        let file = open_log_file(&path)?;
        let written = file.metadata().map(|m| m.len()).unwrap_or(0);
        Ok(Self {
            dir: dir.to_path_buf(),
            cap,
            file: Some(file),
            written,
        })
    }

    fn rotate(&mut self) {
        // Close first (Windows refuses to rename an open file), then shift
        // the backup aside. Any failure here is best-effort: fall through to
        // truncating a fresh active file rather than losing the writer.
        self.file = None;
        let current = self.dir.join("miner.log");
        let backup = self.dir.join("miner.log.1");
        let _ = std::fs::remove_file(&backup);
        if std::fs::rename(&current, &backup).is_err() {
            let _ = std::fs::remove_file(&current);
        }
        self.file = open_log_file(&current).ok();
        self.written = 0;
    }
}

impl Write for SizeCappedRotatingLog {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if self.file.is_none() || self.written + buf.len() as u64 > self.cap {
            self.rotate();
        }
        // rotate() reopens best-effort; if it failed there is nowhere to
        // write — surface a write error rather than panicking the worker.
        let file = self
            .file
            .as_mut()
            .ok_or_else(|| io::Error::other("log rotation failed to reopen miner.log"))?;
        let n = file.write(buf)?;
        self.written += n as u64;
        Ok(n)
    }

    fn flush(&mut self) -> io::Result<()> {
        if let Some(file) = self.file.as_mut() {
            file.flush()
        } else {
            Ok(())
        }
    }
}

/// Install the shared subscriber: an ansi-free file layer writing
/// `logs/miner.log`, behind one reloadable `EnvFilter` seeded with
/// `initial_filter`. Returns the reload handle that drives live level
/// changes from the config watcher (the file thins/restores with it; the
/// console never carries tracing lines).
///
/// The non-blocking file worker must live for the process lifetime; its
/// guard is deliberately leaked so it survives main's stack unwinding (a
/// hard kill loses only the buffered tail of the last second).
pub fn init_file_only(
    initial_filter: EnvFilter,
) -> reload::Handle<EnvFilter, tracing_subscriber::Registry> {
    let log_dir = miner_log_dir();
    std::fs::create_dir_all(&log_dir).ok();
    // A sudo-run miner would otherwise leave logs/ root-owned, locking the
    // operator out of managing files inside it — hand the directory back too.
    #[cfg(unix)]
    crate::config_util::hand_back_to_sudo_invoker(&log_dir);
    let file_appender = SizeCappedRotatingLog::open(&log_dir, LOG_ROTATE_BYTES)
        .expect("opening logs/miner.log must succeed once the directory exists");
    let (file_writer, _file_guard): (_, WorkerGuard) =
        tracing_appender::non_blocking(file_appender);
    // Leak the guard: the worker thread outlives main's stack frame.
    std::mem::forget(_file_guard);

    let (filter_layer, filter_handle) = reload::Layer::new(initial_filter);

    tracing_subscriber::registry()
        .with(filter_layer)
        // file only: ansi off so the file never carries escape codes.
        .with(
            tracing_subscriber::fmt::layer()
                .with_ansi(false)
                .with_writer(file_writer),
        )
        .init();

    // A sudo-run miner hands its logs back to the invoking user — make that
    // observable in both the log and the console (after init, so info! lands).
    #[cfg(unix)]
    if crate::config_util::sudo_invoker().is_some() {
        // Full path (no `use log::info`): the import would be unused on
        // Windows and fail `-D warnings` there.
        log::info!(
            "running via sudo — logs/ and miner.log are owned by the invoking user so they stay usable without root"
        );
        stderr_colored(
            "Note: running via sudo — logs/miner.log stays owned by your user account, not root.",
            "2",
        );
    }

    filter_handle
}

/// Print a curated console line to stderr: styled when stderr is a tty,
/// plain otherwise (so piped/redirected output stays clean for parsing).
///
/// This is the console path for important extra events — block/share
/// submission, acceptance/rejection, lost connection — and for the app's
/// ordinary curated output (start banner, periodic hashrate line). Log
/// lines themselves never reach the console; they live in the file.
///
/// `code` is an SGR parameter string, e.g. "1;32" for bold green,
/// "1;31" for bold red, "2" for dim, "1" for bold. Pass "" for plain.
///
/// The write is serialized with the console spinner (`spinner::start`): the
/// current row is always cleared first, so this line lands on its own row
/// whether or not a frame is in flight (including one racing `stop`).
pub fn stderr_colored(line: &str, code: &str) {
    // std::io::IsTerminal is the portable tty check (isatty(2) on unix,
    // GetConsoleMode on windows) — libc's STDERR_FILENO does not exist on
    // Windows.
    if code.is_empty() || !std::io::stderr().is_terminal() {
        crate::spinner::with_console(|| {
            crate::spinner::clear_current_row();
            eprintln!("{line}");
        });
    } else {
        ensure_console_vt();
        crate::spinner::with_console(|| {
            crate::spinner::clear_current_row();
            eprintln!("\x1b[{code}m{line}\x1b[0m");
        });
    }
}

/// Print a fully-formed console line to stderr — the caller owns any ANSI
/// styling (e.g. NO_COLOR-gated highlights that color even when stderr is
/// not a tty, which `stderr_colored`'s tty gate would strip). Same
/// spinner coordination as [`stderr_colored`]: the current row is cleared
/// first so the line lands on its own row.
pub fn console_line(line: &str) {
    crate::spinner::with_console(|| {
        crate::spinner::clear_current_row();
        eprintln!("{line}");
    });
}

/// Enable Windows console VT processing (no-op off-Windows) — see [`win_vt`].
#[cfg(windows)]
pub(crate) fn ensure_console_vt() {
    win_vt::enable();
}

#[cfg(not(windows))]
pub(crate) fn ensure_console_vt() {}

/// Windows console VT processing, enabled lazily on first colored line.
///
/// A console allocated by Explorer (double-clicking the .exe) starts with
/// `ENABLE_VIRTUAL_TERMINAL_PROCESSING` OFF, so raw SGR escape bytes render
/// as garbage characters; a pre-existing terminal (cmd, PowerShell) already
/// has it ON, which is why the same binary looks fine from a shell. Enabling
/// the mode on both std handles makes double-clicked launches format
/// identically to command-line ones. kernel32 is linked by default on all
/// Windows targets — no extra dependency.
#[cfg(windows)]
mod win_vt {
    use std::sync::Once;

    const STD_OUTPUT_HANDLE: i32 = -11;
    const STD_ERROR_HANDLE: i32 = -12;
    const ENABLE_VIRTUAL_TERMINAL_PROCESSING: u32 = 0x0004;

    static ENABLED: Once = Once::new();

    pub fn enable() {
        ENABLED.call_once(|| unsafe {
            for n in [STD_OUTPUT_HANDLE, STD_ERROR_HANDLE] {
                let h = GetStdHandle(n);
                // NULL (no console) or INVALID_HANDLE_VALUE (-1): skip.
                if h == 0 || h == -1 {
                    continue;
                }
                let mut mode: u32 = 0;
                // Fails when the handle is not a real console (redirected);
                // nothing to enable there.
                if GetConsoleMode(h as *mut std::ffi::c_void, &mut mode) != 0 {
                    SetConsoleMode(
                        h as *mut std::ffi::c_void,
                        mode | ENABLE_VIRTUAL_TERMINAL_PROCESSING,
                    );
                }
            }
        });
    }

    extern "system" {
        fn GetStdHandle(nStdHandle: i32) -> isize;
        fn GetConsoleMode(hConsoleHandle: *mut std::ffi::c_void, lpMode: *mut u32) -> i32;
        fn SetConsoleMode(hConsoleHandle: *mut std::ffi::c_void, dwMode: u32) -> i32;
    }
}

#[cfg(test)]
mod rotate_tests {
    use super::*;

    #[test]
    fn rotates_at_cap_and_keeps_one_backup() {
        let dir = std::env::temp_dir().join(format!("nexus-log-rotate-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let mut log = SizeCappedRotatingLog::open(&dir, 64).unwrap();

        log.write_all(&[b'a'; 50]).unwrap();
        assert_eq!(std::fs::read(dir.join("miner.log")).unwrap().len(), 50);
        assert!(!dir.join("miner.log.1").exists());

        // Second write would pass the cap: rotates first.
        log.write_all(&[b'b'; 50]).unwrap();
        assert_eq!(std::fs::read(dir.join("miner.log.1")).unwrap(), [b'a'; 50]);
        assert_eq!(std::fs::read(dir.join("miner.log")).unwrap(), [b'b'; 50]);

        // Third write rotates again, overwriting the previous backup.
        log.write_all(&[b'c'; 50]).unwrap();
        assert_eq!(std::fs::read(dir.join("miner.log.1")).unwrap(), [b'b'; 50]);
        assert_eq!(std::fs::read(dir.join("miner.log")).unwrap(), [b'c'; 50]);

        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn resume_counts_existing_bytes_across_restart() {
        let dir = std::env::temp_dir().join(format!("nexus-log-resume-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        {
            let mut log = SizeCappedRotatingLog::open(&dir, 64).unwrap();
            log.write_all(&[b'x'; 60]).unwrap();
        } // dropped: file closed, like a process restart

        let mut log = SizeCappedRotatingLog::open(&dir, 64).unwrap();
        assert_eq!(log.written, 60);

        // The first post-restart write of 5 bytes must rotate immediately
        // (60 + 5 > 64), not append past the cap.
        log.write_all(&[b'y'; 5]).unwrap();
        assert_eq!(std::fs::read(dir.join("miner.log.1")).unwrap(), [b'x'; 60]);
        assert_eq!(std::fs::read(dir.join("miner.log")).unwrap(), [b'y'; 5]);

        std::fs::remove_dir_all(&dir).unwrap();
    }
}

#[cfg(all(unix, test))]
mod sudo_ownership_tests {
    use super::*;
    use std::os::unix::fs::MetadataExt;

    /// Only meaningful when running as root via sudo (SUDO_UID set, non-zero);
    /// skipped everywhere else so CI and ordinary `cargo test` runs are no-ops.
    #[test]
    fn sudo_run_hands_logs_back_to_invoker() {
        let Some((uid, gid)) = crate::config_util::sudo_invoker() else {
            eprintln!("skipping: not running as root via sudo");
            return;
        };
        let dir = std::env::temp_dir().join(format!("nexus-log-sudo-{}-{uid}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();

        // Startup open: the active file must belong to the invoking user.
        let mut log = SizeCappedRotatingLog::open(&dir, 64).unwrap();
        assert_eq!(std::fs::metadata(dir.join("miner.log")).unwrap().uid(), uid);
        assert_eq!(std::fs::metadata(dir.join("miner.log")).unwrap().gid(), gid);

        // Force a rotation: the re-created active file AND the backup must be
        // handed back too, or each 100 MiB boundary silently re-roots them.
        log.write_all(&[b'a'; 100]).unwrap();
        assert_eq!(std::fs::metadata(dir.join("miner.log")).unwrap().uid(), uid);
        assert_eq!(
            std::fs::metadata(dir.join("miner.log.1")).unwrap().uid(),
            uid
        );

        std::fs::remove_dir_all(&dir).ok();
    }
}
