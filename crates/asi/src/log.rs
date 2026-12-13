// SPDX-License-Identifier: GPL-3.0-or-later
//! Queued logger. Any thread (including hook callbacks on the title's
//! threads) only appends a line to an in-memory queue; the worker thread
//! writes the queue to `BenchFlight\BenchFlight.log`. No file I/O ever runs
//! on a title thread, so logging cannot cause a measured hitch.
//!
//! Privacy: every line passes [`redact_user`], so a Windows profile path
//! (`C:\Users\<name>\...`) never puts an account name into the log.

use std::borrow::Cow;
use std::fs::File;
use std::io::Write as _;
use std::path::Path;
use std::sync::{Mutex, OnceLock};
use std::time::Instant;

const MAX_QUEUED: usize = 20_000;

static QUEUE: Mutex<Vec<String>> = Mutex::new(Vec::new());
static FILE: Mutex<Option<File>> = Mutex::new(None);
static START: OnceLock<Instant> = OnceLock::new();

/// Replaces the account folder of Windows profile paths with `<user>`
/// (the same rule as the documents: [`benchflight_model::privacy`]).
pub fn redact_user(s: &str) -> Cow<'_, str> {
    benchflight_model::privacy::redact_user_paths(s)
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
pub fn open(path: &Path) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let f = std::fs::OpenOptions::new().create(true).append(true).open(path)?;
    *FILE.lock().unwrap_or_else(|e| e.into_inner()) = Some(f);
    Ok(())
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

/// Best effort for `DLL_PROCESS_DETACH`: writes queued lines only if no
/// lock is held (a thread killed at process exit may own one forever).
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
        assert!(l.ends_with(r"INFO  loaded C:\Users\<user>\Games\GTA6\mods\BenchFlight.asi"), "{l}");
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
        assert!(line.contains("PANIC") && line.contains("boom C:\\Users\\<user>\\x 42"), "{line}");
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
}
