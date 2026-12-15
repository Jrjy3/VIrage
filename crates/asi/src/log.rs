// SPDX-License-Identifier: GPL-3.0-or-later
//! Queued logger. Any thread (including hook callbacks on the title's
//! threads) only appends a line to an in-memory queue; the worker thread
//! writes the queue to `BenchFlight\BenchFlight.log`. No file I/O ever runs
//! on a title thread, so logging cannot cause a measured hitch.
//!
//! Privacy: every line passes [`redact_user`], so an absolute path keeps
//! only its last part: no folder of the machine and no account name of a
//! profile path (`C:\Users\<name>\...`) gets into the log.

use std::borrow::Cow;
use std::fs::File;
use std::io::Write as _;
use std::path::Path;
use std::sync::{Mutex, OnceLock};
use std::time::Instant;

const MAX_QUEUED: usize = 20_000;
/// A log larger than this when a session opens it is moved to
/// `BenchFlight.log.1` (replacing the older one): the log keeps the last
/// sessions without growing without end.
pub const ROTATE_BYTES: u64 = 4 * 1024 * 1024;

static QUEUE: Mutex<Vec<String>> = Mutex::new(Vec::new());
static FILE: Mutex<Option<File>> = Mutex::new(None);
static START: OnceLock<Instant> = OnceLock::new();

/// Replaces the folders of absolute paths with `<path>` (the same rule as
/// the documents: [`benchflight_model::privacy::redact_paths`]).
pub fn redact_user(s: &str) -> Cow<'_, str> {
    benchflight_model::privacy::redact_paths(s)
}

fn line(level: &str, msg: &str) -> String {
    let t = START.get_or_init(Instant::now).elapsed().as_secs_f64();
    format!("[{t:>10.3}] {level:<5} {}", redact_user(msg))
}

fn enqueue(q: &mut Vec<String>, line: String) {
    if q.len() < MAX_QUEUED {
        q.push(line);
    } else if q.len() == MAX_QUEUED {
        q.push("log queue full: further lines dropped until the next flush".to_owned());
    }
}

pub fn push(level: &str, msg: &str) {
    let l = line(level, msg);
    enqueue(&mut QUEUE.lock().unwrap_or_else(|e| e.into_inner()), l);
}

/// Like [`push`] but never waits: the line is dropped if the queue lock is
/// held (used by the panic hook, which may run while this very thread
/// holds the lock).
pub fn push_nonblocking(level: &str, msg: &str) {
    let l = line(level, msg);
    if let Ok(mut q) = QUEUE.try_lock() {
        enqueue(&mut q, l);
    }
}

/// Routes panic messages into the log (a game process has no stderr). The
/// location is reduced to the file name: no build-machine path is logged.
pub fn install_panic_hook() {
    std::panic::set_hook(Box::new(|info| {
        // (`payload_as_str` would need Rust 1.91; the MSRV is 1.88.)
        let p = info.payload();
        let msg = p
            .downcast_ref::<&str>()
            .copied()
            .or_else(|| p.downcast_ref::<String>().map(String::as_str))
            .unwrap_or("non-string panic payload");
        let at = info.location().map_or_else(String::new, |l| {
            let file = l.file().rsplit(['/', '\\']).next().unwrap_or_default();
            format!(" at {file}:{}:{}", l.line(), l.column())
        });
        push_nonblocking("PANIC", &format!("{msg}{at}"));
    }));
}

/// Opens (appends to) the log file; queued lines are written on `flush`.
/// A file over [`ROTATE_BYTES`] is moved aside first ([`rotate`]).
pub fn open(path: &Path) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    rotate(path, ROTATE_BYTES);
    let f = std::fs::OpenOptions::new().create(true).append(true).open(path)?;
    *FILE.lock().unwrap_or_else(|e| e.into_inner()) = Some(f);
    Ok(())
}

/// Moves `path` to `<path>.1`, replacing an older one, when it is larger
/// than `limit` bytes. Best effort: if the move fails, the log grows on.
fn rotate(path: &Path, limit: u64) {
    if std::fs::metadata(path).is_ok_and(|m| m.len() > limit) {
        let mut older = path.as_os_str().to_owned();
        older.push(".1");
        let _ = std::fs::rename(path, older);
    }
}

/// Worker thread only.
pub fn flush() {
    let lines = std::mem::take(&mut *QUEUE.lock().unwrap_or_else(|e| e.into_inner()));
    if lines.is_empty() {
        return;
    }
    let mut file = FILE.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(f) = file.as_mut() {
        let mut text = lines.join("\r\n");
        text.push_str("\r\n");
        let _ = f.write_all(text.as_bytes());
        let _ = f.flush();
    } else {
        // Not open yet: keep the lines for later.
        let mut q = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
        let newer = std::mem::replace(&mut *q, lines);
        q.extend(newer);
    }
}

/// Best effort non-blocking flush (writes queued lines only if no lock is
/// held). Not called from `DllMain` (which forbids file I/O and allocation
/// under the Windows loader lock).
#[allow(dead_code)]
pub fn flush_nonblocking() {
    let (Ok(mut q), Ok(mut file)) = (QUEUE.try_lock(), FILE.try_lock()) else {
        return;
    };
    if let Some(f) = file.as_mut()
        && !q.is_empty()
    {
        let mut text = std::mem::take(&mut *q).join("\r\n");
        text.push_str("\r\n");
        let _ = f.write_all(text.as_bytes());
        let _ = f.flush();
    }
}

#[macro_export]
macro_rules! info {
    ($($a:tt)*) => { $crate::log::push("INFO", &format!($($a)*)) };
}
#[macro_export]
macro_rules! warn {
    ($($a:tt)*) => { $crate::log::push("WARN", &format!($($a)*)) };
}
#[macro_export]
macro_rules! error {
    ($($a:tt)*) => { $crate::log::push("ERROR", &format!($($a)*)) };
}

#[cfg(test)]
mod tests {
    use super::redact_user;
    use std::sync::Mutex;

    /// The tests below share the process-wide queue (one flushes it).
    static SERIAL: Mutex<()> = Mutex::new(());

    #[test]
    fn log_lines_lose_the_account_name() {
        let l = super::line("INFO", r"loaded C:\Users\Alice\Games\GTA6\mods\BenchFlight.asi");
        assert!(l.ends_with(r"INFO  loaded <path>\BenchFlight.asi"), "{l}");
        assert!(matches!(redact_user("plain line"), std::borrow::Cow::Borrowed(_)));
    }

    #[test]
    fn panics_are_logged_with_message_and_file_name_only() {
        let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        super::install_panic_hook();
        let r = std::panic::catch_unwind(|| panic!("boom C:\\Users\\Mallory\\x {}", 42));
        assert!(r.is_err());
        let _ = std::panic::take_hook();
        let q = super::QUEUE.lock().unwrap();
        let line = q.iter().rev().find(|l| l.contains("boom")).expect("panic logged");
        assert!(line.contains("PANIC") && line.contains("boom <path>\\x 42"), "{line}");
        assert!(line.contains(" at log.rs:"), "{line}");
        assert!(!line.contains("crates") && !line.contains("Mallory"), "{line}");
    }
    #[test]
    fn lines_survive_until_the_file_is_open() {
        let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        let dir = std::env::temp_dir().join(format!("bf-log-{}", std::process::id()));
        let path = dir.join("BenchFlight.log");
        crate::info!("before open {}", 1);
        super::flush();
        super::open(&path).unwrap();
        crate::warn!("after open");
        super::flush();
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains("before open 1") && text.contains("WARN  after open"), "{text}");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_large_log_is_moved_aside_and_only_one_older_file_is_kept() {
        let dir = std::env::temp_dir().join(format!("bf-log-rotate-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("BenchFlight.log");
        let older = dir.join("BenchFlight.log.1");
        std::fs::write(&path, "0123456789").unwrap();
        super::rotate(&path, 10);
        assert!(path.exists() && !older.exists(), "at the limit the log stays");
        std::fs::write(&path, "first session, 11+ bytes").unwrap();
        super::rotate(&path, 10);
        assert!(!path.exists());
        assert_eq!(std::fs::read_to_string(&older).unwrap(), "first session, 11+ bytes");
        std::fs::write(&path, "second session, 11+ bytes").unwrap();
        super::rotate(&path, 10);
        assert_eq!(std::fs::read_to_string(&older).unwrap(), "second session, 11+ bytes");
        super::rotate(&dir.join("missing.log"), 10);
        let names: Vec<_> = std::fs::read_dir(&dir).unwrap().map(|e| e.unwrap().file_name()).collect();
        assert_eq!(names, ["BenchFlight.log.1"]);
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(super::ROTATE_BYTES, 4 * 1024 * 1024, "README: larger than 4 MiB");
    }
}
