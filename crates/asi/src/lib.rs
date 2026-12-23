// SPDX-License-Identifier: GPL-3.0-or-later
//! VIrage.asi: deterministic city-flight benchmark for title build
//! 1.0.2.1, independent of the port (Legend, LarpCity, ...) it is loaded in.
//!
//! `DllMain` only pins the module and starts the worker thread (no file I/O,
//! no waiting, nothing else under the loader lock). ASI loaders that call
//! `InitializeASI` get the same single start.

use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use windows_sys::Win32::Foundation::{BOOL, CloseHandle, HINSTANCE, TRUE};
use windows_sys::Win32::System::LibraryLoader::{
    DisableThreadLibraryCalls, GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS, GET_MODULE_HANDLE_EX_FLAG_PIN,
    GetModuleHandleExW,
};
use windows_sys::Win32::System::SystemServices::{DLL_PROCESS_ATTACH, DLL_PROCESS_DETACH};
use windows_sys::Win32::System::Threading::CreateThread;

pub mod log;

pub mod background;
pub mod boot;
pub mod mem;
pub mod title;

pub mod engine;
pub mod entry_gate;
pub mod patched;
pub mod pre_exit;
pub mod envlock;
pub mod game;
pub mod hook;
pub mod image;
#[cfg(feature = "interactive")]
pub mod overlay;
pub mod player;
pub mod presents;
mod privacy;
pub mod runtime;
pub mod script;
pub mod settings;
pub mod snapshot;
pub mod startup;
pub mod sysinfo;
pub mod telemetry;
pub mod upscaler;
pub mod worker;

static STARTED: AtomicBool = AtomicBool::new(false);
/// The module is pinned (it stays mapped until the process exits).
static PINNED: AtomicBool = AtomicBool::new(false);
/// Ensures a module-pin failure is logged at most once outside `DllMain`.
static PIN_FAILURE_LOGGED: AtomicBool = AtomicBool::new(false);
/// Image base reported by `victory_on_title_mapped` / `kelvaroq_on_title_mapped`
/// (`0` = none received).
static PORT_BASE_HINT: AtomicUsize = AtomicUsize::new(0);
/// Even a rejected callback ends the wait for the port's first attempt.
pub(crate) static CALLBACK_FINISHED: AtomicBool = AtomicBool::new(false);
/// The port said it will call [`virage_on_title_mapped`] (callback-only mode):
/// the entry gate is never set, so nothing writes the title before the port.
pub(crate) static PORT_WILL_CALL: AtomicBool = AtomicBool::new(false);

/// Version of `sdk/virage.h` this DLL implements.
pub const PORT_HEADER_VERSION: u32 = 1;

/// Whether `DllMain` (or another entry point) pinned the module: hooks are
/// only installed if so.
pub fn module_pinned() -> bool {
    PINNED.load(Ordering::SeqCst)
}

/// Image base passed by the port's `*_on_title_mapped` callback, if any.
pub fn port_base_hint() -> Option<usize> {
    match PORT_BASE_HINT.load(Ordering::Acquire) {
        0 => None,
        base => Some(base),
    }
}

/// Title mapping descriptor passed by ports calling
/// [`victory_on_title_mapped`] or [`kelvaroq_on_title_mapped`].
///
/// BenchFlight never dereferences, reads or logs `exe_path` (privacy by
/// construction).
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct TitleInfo {
    pub struct_size: u32,
    pub version: u32,
    pub image_base: *mut c_void,
    pub image_size: u64,
    pub exe_path: *const u16,
}

const _: () = assert!(size_of::<TitleInfo>() == 32);

/// Appends `how` to `virage-loaded.txt` inside `raw_dir` only when `raw_dir`
/// is a valid local absolute path to an existing directory. Never logs paths.
fn mark_runner_loaded_in(raw_dir: &str, how: &str) -> bool {
    let Some(dir) = virage_model::config::local_absolute_dir(raw_dir) else {
        return false;
    };
    if !dir.is_dir() {
        return false;
    }
    use std::io::Write as _;
    let Ok(mut file) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(dir.join("virage-loaded.txt"))
    else {
        return false;
    };
    file.write_all(how.as_bytes()).is_ok()
}

/// Signals an external runner (`BENCHMARK_RUN_DIR`) that BenchFlight loaded
/// and how it entered. Never called under the loader lock (`DllMain`); never
/// logs the directory path.
pub(crate) fn mark_runner_loaded(how: &str) {
    if let Ok(raw) = std::env::var("BENCHMARK_RUN_DIR")
        && !raw.is_empty()
    {
        let _ = mark_runner_loaded_in(&raw, how);
    }
}

unsafe extern "system" fn worker_entry(_param: *mut c_void) -> u32 {
    if std::panic::catch_unwind(worker::run).is_err() {
        crate::error!("internal error in the worker thread: BenchFlight stopped");
    }
    log::flush();
    0
}

/// Runs `spawn` only for the first caller; a failed spawn may be retried.
fn start_once(flag: &AtomicBool, spawn: impl FnOnce() -> bool) -> bool {
    if flag.swap(true, Ordering::SeqCst) {
        return false;
    }
    if !spawn() {
        flag.store(false, Ordering::SeqCst);
        return false;
    }
    true
}

fn spawn_worker_thread() -> bool {
    // SAFETY: plain thread creation; the thread begins running only after
    // the loader lock is released, and the module is pinned before.
    let h = unsafe {
        CreateThread(
            std::ptr::null(),
            0,
            Some(worker_entry),
            std::ptr::null(),
            0,
            std::ptr::null_mut(),
        )
    };
    if h.is_null() {
        return false;
    }
    // SAFETY: we own the returned handle; the thread keeps running.
    unsafe { CloseHandle(h) };
    true
}

/// Starts the worker thread once per process, only if the module is pinned
/// (an unpinned unload would strand the worker thread in freed code).
fn start_worker_if_pinned(pinned: &AtomicBool, started: &AtomicBool, spawn: impl FnOnce() -> bool) -> bool {
    if !pinned.load(Ordering::SeqCst) {
        return false;
    }
    start_once(started, spawn)
}

/// Starts the worker thread once per process (requires successful module pin).
fn start_worker() -> bool {
    start_worker_if_pinned(&PINNED, &STARTED, spawn_worker_thread)
}

/// Emits a one-time diagnostic when `pin_module()` failed so an inactive DLL
/// does not fail silently (#39). Never called from `DllMain`.
fn note_pin_failure(pinned: &AtomicBool, logged: &AtomicBool, emit: impl FnOnce(&str)) -> bool {
    if pinned.load(Ordering::SeqCst) || logged.swap(true, Ordering::SeqCst) {
        return false;
    }
    emit("module not pinned; BenchFlight disabled (no worker thread or hooks will start)");
    true
}

/// Opens the log file (best effort) and writes the one-time unpinned diagnostic
/// from a non-`DllMain` entry point (`InitializeASI` or `*_on_title_mapped`).
fn log_pin_failure_if_unpinned() {
    note_pin_failure(&PINNED, &PIN_FAILURE_LOGGED, |msg| {
        let paths = worker::Paths::detect();
        let _ = log::open(&paths.log);
        crate::error!("{msg}");
        log::flush();
    });
}

/// Keeps the module loaded until the process exits: hooks point into it.
/// `false` if the loader refused (then no hook is ever installed).
fn pin_module() -> bool {
    let mut h = std::ptr::null_mut();
    // SAFETY: address inside this module; PIN only sets a loader flag.
    let ok = unsafe {
        GetModuleHandleExW(
            GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_PIN,
            (worker_entry as *const ()).cast(),
            &mut h,
        )
    };
    ok != 0 && !h.is_null()
}

/// DLL entry point.
///
/// # Safety
/// Called by the Windows loader only.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn DllMain(module: HINSTANCE, reason: u32, _reserved: *mut c_void) -> BOOL {
    match reason {
        DLL_PROCESS_ATTACH => {
            // SAFETY: our own module handle.
            unsafe { DisableThreadLibraryCalls(module) };
            record_pin(&PINNED, pin_module());
            // Before the worker: a port that starts the title as soon as
            // LoadLibrary returns leaves the worker no time (#131).
            if PINNED.load(Ordering::SeqCst) {
                // No unwinding across the loader: the panic hook is not set yet.
                let _ = std::panic::catch_unwind(entry_gate::install_at_load);
            }
            start_worker();
        }
        DLL_PROCESS_DETACH => {
            // Never allocate or perform file I/O under the Windows loader lock.
            worker::STOP.store(true, Ordering::SeqCst);
        }
        _ => {}
    }
    TRUE
}

/// Entry point called by ASI loaders that support it (Ultimate ASI Loader).
#[unsafe(no_mangle)]
pub extern "C" fn InitializeASI() {
    // A loader that calls only this entry point pins the module here.
    record_pin(&PINNED, pin_module());
    if !start_worker() {
        log_pin_failure_if_unpinned();
    }
}

/// Validates a port-supplied [`TitleInfo`] and returns its non-zero image
/// base. Never inspects `exe_path`.
fn validate_title_info(info: &TitleInfo) -> Option<usize> {
    if (info.struct_size as usize) < size_of::<TitleInfo>() {
        return None;
    }
    if info.image_base.is_null() {
        return None;
    }
    if info.image_size < u64::from(title::PE_SIZE_OF_IMAGE) {
        return None;
    }
    let base = info.image_base as usize;
    base.checked_add(title::PE_SIZE_OF_IMAGE as usize)?;
    Some(base)
}

/// Testable core of [`on_title_mapped`].
///
/// # Safety
/// `title` must be null or point to at least `size_of::<u32>()` readable bytes
/// (its leading `struct_size` field), and if `struct_size >= size_of::<TitleInfo>()`,
/// at least `size_of::<TitleInfo>()` readable bytes for the duration of this call.
unsafe fn dispatch_title_mapped(
    title: *const TitleInfo,
    mark: impl FnOnce(&str),
    ensure_started: impl FnOnce(),
    record_hint: impl FnOnce(usize),
    prepare: impl FnOnce(usize) -> boot::CallbackStatus,
) -> i32 {
    mark("mapped-title call\n");
    ensure_started();
    if title.is_null() {
        warn!("boot (port_callback): null title descriptor");
        return 1;
    }
    // SAFETY: non-null caller contract guarantees the leading `struct_size`
    // field is readable. Read it via raw pointer BEFORE reading the rest of
    // `TitleInfo` so a smaller caller struct never causes an out-of-bounds
    // read or invalid reference creation.
    let struct_size = unsafe { std::ptr::addr_of!((*title).struct_size).read_unaligned() };
    if (struct_size as usize) < size_of::<TitleInfo>() {
        warn!("boot (port_callback): short title descriptor ({struct_size} bytes)");
        return 1;
    }
    // SAFETY: `struct_size >= size_of::<TitleInfo>()` verified above.
    let info = unsafe { title.read_unaligned() };
    let Some(base) = validate_title_info(&info) else {
        warn!(
            "boot (port_callback): invalid base {:p} or image size {:#x} (need {:#x})",
            info.image_base, info.image_size, title::PE_SIZE_OF_IMAGE
        );
        return 1;
    };
    record_hint(base);
    match prepare(base) {
        boot::CallbackStatus::Ready => 0,
        boot::CallbackStatus::NotReady => 1,
        boot::CallbackStatus::Failed => 2,
    }
}

/// Shared body of [`victory_on_title_mapped`] and [`kelvaroq_on_title_mapped`].
///
/// # Safety
/// `title` must be null or point to a valid [`TitleInfo`] for the duration of
/// this call.
unsafe fn on_title_mapped(title: *const TitleInfo) -> i32 {
    let status = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        // SAFETY: forwarded from the port caller under this function's contract.
        unsafe {
            dispatch_title_mapped(
                title,
                mark_runner_loaded,
                || {
                    record_pin(&PINNED, pin_module());
                    if !start_worker() {
                        log_pin_failure_if_unpinned();
                    }
                },
                |base| PORT_BASE_HINT.store(base, Ordering::Release),
                |base| {
                    let (config, _) = worker::session_config();
                    match boot::claim_from_callback(base) {
                        boot::PrepareOutcome::Ready(_) => {
                            // The worker logs the cached patch summary from prep.notes.
                            if !boot::unattended(config) {
                                info!("boot (port_callback): direct boot disabled by session settings");
                            }
                            boot::CallbackStatus::Ready
                        }
                        boot::PrepareOutcome::NotReady(reason) => {
                            warn!("boot (port_callback): {reason}");
                            boot::CallbackStatus::NotReady
                        }
                        boot::PrepareOutcome::Failed(reason) => {
                            error!("boot (port_callback): {reason}");
                            boot::CallbackStatus::Failed
                        }
                    }
                },
            )
        }
    }))
    .unwrap_or_else(|_| {
        log::push_nonblocking("ERROR", "boot (port_callback): panic during mapped callback");
        2
    });
    CALLBACK_FINISHED.store(true, Ordering::Release);
    status
}

/// Entry point called by ports (Victory convention) once the title image is
/// mapped, before title code executes.
///
/// # Safety
/// `title` must be null or point to a valid [`TitleInfo`] for the duration of
/// this call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn victory_on_title_mapped(title: *const TitleInfo) -> i32 {
    // SAFETY: forwarded from the port caller under this function's contract.
    unsafe { on_title_mapped(title) }
}

/// Entry point called by ports (Kelvaroq convention) once the title image is
/// mapped, before title code executes.
///
/// # Safety
/// `title` must be null or point to a valid [`TitleInfo`] for the duration of
/// this call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn kelvaroq_on_title_mapped(title: *const TitleInfo) -> i32 {
    // SAFETY: forwarded from the port caller under this function's contract.
    unsafe { on_title_mapped(title) }
}

/// Neutral entry point for any port, same contract as the two above (see
/// `sdk/virage.h`): call it once the title image is mapped and the port's own
/// patches are written, before the title's first instruction and TLS
/// callbacks. Returns 0 when the title is prepared, 1 when not ready or the
/// descriptor is invalid, 2 on failure.
///
/// # Safety
/// `title` must be null or point to a valid [`TitleInfo`] for the duration of
/// this call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn virage_on_title_mapped(title: *const TitleInfo) -> i32 {
    // SAFETY: forwarded from the port caller under this function's contract.
    unsafe { on_title_mapped(title) }
}

/// Testable core of [`virage_expect_title_mapped`].
fn expect_title_mapped(header_version: u32, flag: &AtomicBool) -> i32 {
    if header_version == 0 || header_version > PORT_HEADER_VERSION {
        return 1;
    }
    flag.store(true, Ordering::Release);
    0
}

/// Callback-only mode: a port that will call [`virage_on_title_mapped`] says
/// so right after loading the DLL, before it maps the title. The DLL then never
/// sets its entry gate and waits for the call. Returns 0 if `header_version`
/// (the port's `VIRAGE_PORT_HEADER_VERSION`) is supported, 1 otherwise (the
/// mode is then not set), 2 on an internal error.
#[unsafe(no_mangle)]
pub extern "C" fn virage_expect_title_mapped(header_version: u32) -> i32 {
    // A panic must not unwind into the port.
    std::panic::catch_unwind(|| {
        let status = expect_title_mapped(header_version, &PORT_WILL_CALL);
        if status == 0 {
            // Never under the loader lock: the port calls this after LoadLibrary.
            mark_runner_loaded("callback-only mode\n");
            record_pin(&PINNED, pin_module());
            if !start_worker() {
                log_pin_failure_if_unpinned();
            }
        }
        status
    })
    .unwrap_or(2)
}

/// Registers (or, with a null `callback`, clears) the port's pre-exit
/// callback (#98, `sdk/virage.h`). When the DLL ends the game after a run it
/// first calls it once, on a thread of its own, with the exit code and
/// `context`, and waits at most 5 s for it to return. Returns 0, or 2 on an
/// internal error.
///
/// # Safety
/// `callback` must stay callable with `context`, from a thread the DLL owns,
/// until it is cleared or the process exits.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn virage_set_pre_exit_callback(
    callback: Option<pre_exit::Callback>,
    context: *mut c_void,
) -> i32 {
    // A panic must not unwind into the port.
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        // SAFETY: this function's contract is the one `register` needs; the
        // port gives it in `sdk/virage.h`.
        unsafe { pre_exit::register(callback, context) };
        0
    }))
    .unwrap_or(2)
}

/// Records a pin: once either entry point pinned the module it stays
/// recorded (a later refusal does not unpin it).
fn record_pin(flag: &AtomicBool, pinned: bool) {
    flag.fetch_or(pinned, Ordering::SeqCst);
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    #[test]
    fn callback_only_mode_needs_a_known_header_version() {
        let flag = AtomicBool::new(false);
        assert_eq!(expect_title_mapped(0, &flag), 1);
        assert_eq!(expect_title_mapped(PORT_HEADER_VERSION + 1, &flag), 1);
        assert!(!flag.load(Ordering::Acquire));
        assert_eq!(expect_title_mapped(PORT_HEADER_VERSION, &flag), 0);
        assert!(flag.load(Ordering::Acquire));
    }

    #[test]
    fn the_header_matches_the_dll() {
        let header = include_str!("../../../sdk/virage.h");
        assert!(header.contains(&format!("#define VIRAGE_PORT_HEADER_VERSION {PORT_HEADER_VERSION}u")));
        for export in ["virage_on_title_mapped", "virage_expect_title_mapped", "virage_set_pre_exit_callback"] {
            assert!(header.contains(export), "{export}");
        }
        assert!(header.contains("static_assert(sizeof(VirageTitleInfo) == 32"));
        assert!(header.contains("_Static_assert(sizeof(VirageTitleInfo) == 32"));
        assert!(header.contains("virage_title_info_size_check[(sizeof(VirageTitleInfo) == 32) ? 1 : -1]"));
        let timeout = format!("#define VIRAGE_PRE_EXIT_TIMEOUT_MS {}u", pre_exit::TIMEOUT.as_millis());
        assert!(header.contains(&timeout), "{timeout}");
    }

    #[test]
    fn dllmain_and_initialize_asi_start_one_worker() {
        let flag = AtomicBool::new(false);
        let spawned = Cell::new(0);
        let spawn = || {
            spawned.set(spawned.get() + 1);
            true
        };
        assert!(start_once(&flag, spawn));
        assert!(!start_once(&flag, spawn), "second entry point does nothing");
        assert_eq!(spawned.get(), 1);
        // A failed thread creation can be retried by the other entry point.
        let flag = AtomicBool::new(false);
        assert!(!start_once(&flag, || false));
        assert!(!flag.load(Ordering::SeqCst));
        assert!(start_once(&flag, || true));

        // Worker refuses to start while module is unpinned, and succeeds once pinned.
        let pinned = AtomicBool::new(false);
        let started = AtomicBool::new(false);
        let count = Cell::new(0);
        assert!(!start_worker_if_pinned(&pinned, &started, || {
            count.set(count.get() + 1);
            true
        }));
        assert_eq!(count.get(), 0);
        record_pin(&pinned, true);
        assert!(start_worker_if_pinned(&pinned, &started, || {
            count.set(count.get() + 1);
            true
        }));
        assert_eq!(count.get(), 1);

        // Pin-failure diagnostic fires once when unpinned and never when pinned.
        let unpinned = AtomicBool::new(false);
        let logged = AtomicBool::new(false);
        let mut msgs = Vec::new();
        assert!(note_pin_failure(&unpinned, &logged, |m| msgs.push(m.to_owned())));
        assert!(!note_pin_failure(&unpinned, &logged, |m| msgs.push(m.to_owned())));
        assert_eq!(msgs.len(), 1);
        assert!(msgs[0].contains("module not pinned"), "{}", msgs[0]);
        let already_pinned = AtomicBool::new(true);
        let logged2 = AtomicBool::new(false);
        assert!(!note_pin_failure(&already_pinned, &logged2, |_| panic!("must not log when pinned")));
    }

    #[test]
    fn a_pin_by_either_entry_point_is_recorded() {
        let flag = AtomicBool::new(false);
        record_pin(&flag, false);
        assert!(!flag.load(Ordering::SeqCst));
        // InitializeASI pinned it (DllMain's attempt failed, or never ran).
        record_pin(&flag, true);
        record_pin(&flag, false);
        assert!(flag.load(Ordering::SeqCst));
        // The real call pins the module holding this code (here the test
        // executable, which stays loaded anyway).
        assert!(pin_module());
    }

    #[test]
    fn title_info_validation_rejects_bad_inputs_and_never_reads_exe_path() {
        let good = TitleInfo {
            struct_size: size_of::<TitleInfo>() as u32,
            version: 1,
            image_base: title::PREFERRED_BASE as *mut c_void,
            image_size: u64::from(title::PE_SIZE_OF_IMAGE),
            // Bogus non-null pointer: must never be dereferenced.
            exe_path: std::ptr::dangling::<u16>(),
        };
        assert_eq!(validate_title_info(&good), Some(title::PREFERRED_BASE));

        let small_struct = TitleInfo { struct_size: 16, ..good };
        assert_eq!(validate_title_info(&small_struct), None);

        let null_base = TitleInfo { image_base: std::ptr::null_mut(), ..good };
        assert_eq!(validate_title_info(&null_base), None);

        let tiny_image = TitleInfo { image_size: u64::from(title::PE_SIZE_OF_IMAGE) - 1, ..good };
        assert_eq!(validate_title_info(&tiny_image), None);

        let overflow_base = TitleInfo { image_base: (usize::MAX - 0x1000) as *mut c_void, ..good };
        assert_eq!(validate_title_info(&overflow_base), None);
    }

    #[test]
    fn mapped_title_dispatch_returns_zero_one_or_two_and_records_hint() {
        let marked = std::cell::RefCell::new(String::new());
        let started = Cell::new(0u32);
        let hint = Cell::new(None);
        // Null pointer -> 1, still marks loaded and starts worker, does not prepare.
        // SAFETY: null pointer is explicitly handled by `dispatch_title_mapped`.
        let rc = unsafe {
            dispatch_title_mapped(
                std::ptr::null(),
                |s| marked.borrow_mut().push_str(s),
                || started.set(started.get() + 1),
                |b| hint.set(Some(b)),
                |_| panic!("prepare must not run on null TitleInfo"),
            )
        };
        assert_eq!(rc, 1);
        assert_eq!(marked.borrow().as_str(), "mapped-title call\n");
        assert_eq!(started.get(), 1);
        assert_eq!(hint.get(), None);

        // Valid TitleInfo + Ready prepare -> 0, hint stored.
        let valid = TitleInfo {
            struct_size: size_of::<TitleInfo>() as u32,
            version: 1,
            image_base: 0x7FF6_1234_0000 as *mut c_void,
            image_size: u64::from(title::PE_SIZE_OF_IMAGE),
            exe_path: std::ptr::null(),
        };
        // SAFETY: `valid` is a live `TitleInfo` on the stack.
        let rc = unsafe {
            dispatch_title_mapped(
                &valid,
                |_| {},
                || started.set(started.get() + 1),
                |b| hint.set(Some(b)),
                |b| {
                    assert_eq!(b, 0x7FF6_1234_0000);
                    boot::CallbackStatus::Ready
                },
            )
        };
        assert_eq!(rc, 0);
        assert_eq!(started.get(), 2);
        assert_eq!(hint.get(), Some(0x7FF6_1234_0000));

        // Valid TitleInfo + transient NotReady prepare -> 1, hint still stored.
        let hint_nr = Cell::new(None);
        // SAFETY: `valid` is a live `TitleInfo` on the stack.
        let rc = unsafe {
            dispatch_title_mapped(
                &valid,
                |_| {},
                || {},
                |b| hint_nr.set(Some(b)),
                |_| boot::CallbackStatus::NotReady,
            )
        };
        assert_eq!(rc, 1);
        assert_eq!(hint_nr.get(), Some(0x7FF6_1234_0000));

        // Valid TitleInfo + Failed prepare -> 2, hint still stored.
        let hint2 = Cell::new(None);
        // SAFETY: `valid` is a live `TitleInfo` on the stack.
        let rc = unsafe {
            dispatch_title_mapped(
                &valid,
                |_| {},
                || {},
                |b| hint2.set(Some(b)),
                |_| boot::CallbackStatus::Failed,
            )
        };
        assert_eq!(rc, 2);
        assert_eq!(hint2.get(), Some(0x7FF6_1234_0000));

        // Truncated caller header (only 4 bytes readable, struct_size < 32):
        // must reject with 1 without reading past `struct_size`.
        let short_header: u32 = 16;
        let short_ptr = (&raw const short_header).cast::<TitleInfo>();
        // SAFETY: `short_header` has 4 readable bytes (`struct_size = 16 < 32`),
        // which `dispatch_title_mapped` reads before touching any later field.
        let rc = unsafe {
            dispatch_title_mapped(
                short_ptr,
                |_| {},
                || {},
                |_| panic!("hint must not be recorded on short struct"),
                |_| panic!("prepare must not run on short struct"),
            )
        };
        assert_eq!(rc, 1);
    }

    #[test]
    fn runner_loaded_marker_validates_dir_and_appends_only_inside_existing_local_dir() {
        let dir = std::env::temp_dir().join(format!("bf-marker-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let dir_str = dir.to_string_lossy().into_owned();
        // Nonexistent directory is refused (never created).
        assert!(!mark_runner_loaded_in(&dir_str, "load-time thread\n"));
        assert!(!dir.exists());

        std::fs::create_dir_all(&dir).unwrap();
        assert!(mark_runner_loaded_in(&dir_str, "mapped-title call\n"));
        assert!(mark_runner_loaded_in(&dir_str, "load-time thread\n"));
        let contents = std::fs::read_to_string(dir.join("virage-loaded.txt")).unwrap();
        assert_eq!(contents, "mapped-title call\nload-time thread\n");

        // Relative, traversal and UNC paths are refused.
        assert!(!mark_runner_loaded_in("relative\\dir", "x\n"));
        assert!(!mark_runner_loaded_in(r"C:\foo\..\bar", "x\n"));
        assert!(!mark_runner_loaded_in(r"\\server\share\run", "x\n"));

        let _ = std::fs::remove_dir_all(&dir);
    }
}
