// SPDX-License-Identifier: GPL-3.0-or-later
//! Frames this process presents, counted from the DXGI runtime's own ETW
//! events: the frame-generation check without any hook and without
//! touching a DXGI object of the title or of the port.
//!
//! `dxgi.dll` logs `Present_Start` (event 42) for every
//! `IDXGISwapChain::Present` call and `PresentMultiplaneOverlay_Start`
//! (event 55) for the overlay variant, provider `Microsoft-Windows-DXGI`
//! {CA11C036-0102-4A2D-A6AD-F03CFED5D3C9} (the events PresentMon counts). A
//! frame generator that works inside the process (DLSS frame generation,
//! FSR frame interpolation, a port's own) presents its pictures through the
//! real swap chain, so they are counted; the title's own frames are the
//! camera commits VIrage records. Presented / title frames over the
//! measured window is the pictures each title frame became.
//!
//! Privacy: the session asks the provider for this process only
//! (`EVENT_FILTER_TYPE_PID`), the callback drops any other process, and
//! nothing but a time stamp and a swap-chain key is kept.
//!
//! Rights: starting an ETW session needs a member of the "Performance Log
//! Users" group (SID S-1-5-32-559; the advised way) or an administrator. Without that the
//! check reports `unavailable` and a run cannot earn the validated seal.
//!
//! Session names: real-time session names are machine-wide, and a session
//! is not tied to the process that started it (it outlives a crash). Each
//! process therefore names its session `VIrage Present Counter <pid>`,
//! so two game instances never stop each other's session, and before it
//! starts one it stops only the VIrage (and legacy BenchFlight) sessions whose process no longer
//! runs. The names of other software's sessions are compared with that
//! prefix and dropped; none is kept or logged.
//!
//! Rejected alternative, measured on this machine (Windows 10 22H2, RTX
//! 4080 + UHD 770): the kernel's per-process present statistics
//! (`D3DKMTQueryStatistics`, `D3DKMT_QUERYSTATISTICS_PROCESS_VIDPNSOURCE`)
//! stay at 0 for a windowed flip-model swap chain that presented 420 frames,
//! and refuse handles opened with `PROCESS_QUERY_LIMITED_INFORMATION`.
//! Display-side counters (DWM) are capped at the refresh rate. Out-of-process
//! generators (e.g. a separate scaling app presenting its own window) are
//! not visible to either method.

use std::sync::atomic::{AtomicI64, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::{
    CloseHandle, ERROR_ACCESS_DENIED, ERROR_ALREADY_EXISTS, ERROR_CANCELLED, ERROR_INVALID_PARAMETER, ERROR_SUCCESS,
    GetLastError, STILL_ACTIVE, WIN32_ERROR,
};
use windows_sys::Win32::System::Diagnostics::Etw::{
    CONTROLTRACE_HANDLE, CloseTrace, ControlTraceW, ENABLE_TRACE_PARAMETERS, ENABLE_TRACE_PARAMETERS_VERSION_2,
    EVENT_CONTROL_CODE_ENABLE_PROVIDER, EVENT_FILTER_DESCRIPTOR, EVENT_FILTER_TYPE_PID, EVENT_RECORD,
    EVENT_TRACE_CONTROL_FLUSH, EVENT_TRACE_CONTROL_QUERY, EVENT_TRACE_CONTROL_STOP, EVENT_TRACE_LOGFILEW,
    EVENT_TRACE_PROPERTIES,
    EVENT_TRACE_REAL_TIME_MODE, EnableTraceEx2, OpenTraceW, PROCESS_TRACE_MODE_EVENT_RECORD,
    PROCESS_TRACE_MODE_RAW_TIMESTAMP, PROCESS_TRACE_MODE_REAL_TIME, PROCESSTRACE_HANDLE, ProcessTrace, QueryAllTracesW,
    StartTraceW, WNODE_FLAG_TRACED_GUID,
};
use windows_sys::Win32::System::Threading::{
    GetCurrentProcessId, GetExitCodeProcess, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows_sys::core::GUID;

/// `Microsoft-Windows-DXGI`.
pub const DXGI_PROVIDER: GUID = GUID::from_u128(0xCA11C036_0102_4A2D_A6AD_F03CFED5D3C9);
/// `Present_Start` and `PresentMultiplaneOverlay_Start`.
pub const PRESENT_START_IDS: [u16; 2] = [42, 55];
/// Prefix of the session's name; the process ID follows after a space
/// (`VIrage Present Counter 1234`).
pub const SESSION_PREFIX: &str = "VIrage Present Counter";
/// Legacy prefix from BenchFlight 0.1 / pre-rename builds, still recognized
/// when cleaning up stale sessions from ended processes (#49).
const LEGACY_SESSION_PREFIX: &str = "BenchFlight Present Counter";
/// Sessions `QueryAllTracesW` reports at most (the system's logger limit).
const MAX_SESSIONS: usize = 64;
/// Room for a session or log file name in a query buffer (characters).
const QUERY_NAME_CHARS: usize = 1024;
/// Present events kept at most (about 25 min at 240 presents a second).
const MAX_EVENTS: usize = 400_000;
/// `INVALID_PROCESSTRACE_HANDLE`.
const INVALID_TRACE: u64 = u64::MAX;

fn guid_eq(a: &GUID, b: &GUID) -> bool {
    a.data1 == b.data1 && a.data2 == b.data2 && a.data3 == b.data3 && a.data4 == b.data4
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// What the callback collects.
struct Collected {
    pid: u32,
    /// `(QPC time stamp, swap-chain key)` of every present start.
    presents: Mutex<Vec<(i64, u64)>>,
    /// Newest time stamp of any event of this process seen.
    newest: AtomicI64,
    /// Present events dropped because [`MAX_EVENTS`] was reached.
    dropped: AtomicU64,
    /// Events of other processes that reached the callback (dropped at once;
    /// only counted, to show the PID filter works).
    foreign: AtomicU64,
}

/// Why the count is not available.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TraceError {
    /// No right to start an ETW session.
    AccessDenied,
    /// Any other failure, with the step and the Windows error.
    Failed(String),
}

impl TraceError {
    /// The `frame_generation.status` text of the report.
    pub fn status(&self) -> String {
        match self {
            TraceError::AccessDenied => {
                "unavailable: access denied (add the account to the group Performance Log Users and sign in again, or run as administrator)"
                    .into()
            }
            TraceError::Failed(s) => format!("unavailable: {s}"),
        }
    }
}

/// The presents counted in a window.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct WindowCount {
    /// Presents of the swap chain that presented most in the window.
    pub presented: u64,
    /// Presents of every swap chain of the process in the window.
    pub all_swap_chains: u64,
    /// Swap chains that presented in the window.
    pub swap_chains: u32,
    /// Present events lost to the buffer cap (0 normally).
    pub dropped: u64,
    /// Events and buffers the ETW session itself lost (consumer too slow;
    /// 0 normally). Any loss makes the count incomplete.
    pub lost: u64,
}

impl WindowCount {
    /// Every present of the window was seen.
    pub fn complete(&self) -> bool {
        self.dropped == 0 && self.lost == 0
    }
}

/// A running ETW session counting this process's presents.
pub struct PresentTrace {
    /// The session's name ([`session_name`] of this process).
    name: String,
    session: CONTROLTRACE_HANDLE,
    trace: PROCESSTRACE_HANDLE,
    collected: Arc<Collected>,
    /// The raw `Arc` handed to the callback as its context; taken back in
    /// `drop` after the consumer thread ended.
    context: *const Collected,
    thread: Option<JoinHandle<()>>,
}

// SAFETY: the handles are process-wide ETW handles; `context` is only
// dereferenced by the consumer thread and freed after it has been joined.
unsafe impl Send for PresentTrace {}

/// `EVENT_TRACE_PROPERTIES` followed by the session name, 8-byte aligned.
struct Properties {
    buf: Vec<u64>,
}

impl Properties {
    fn new(name: &str) -> Self {
        let name = wide(name);
        let head = std::mem::size_of::<EVENT_TRACE_PROPERTIES>();
        let bytes = head + name.len() * 2;
        let mut buf = vec![0u64; bytes.div_ceil(8)];
        let p = buf.as_mut_ptr().cast::<EVENT_TRACE_PROPERTIES>();
        // SAFETY: `buf` holds at least `bytes` zeroed, 8-aligned bytes: the
        // header (all-zero is valid) and the name right after it.
        unsafe {
            (*p).Wnode.BufferSize = bytes as u32;
            (*p).Wnode.Flags = WNODE_FLAG_TRACED_GUID;
            // 1 = QueryPerformanceCounter time stamps, the engine's clock.
            (*p).Wnode.ClientContext = 1;
            (*p).LogFileMode = EVENT_TRACE_REAL_TIME_MODE;
            (*p).BufferSize = 64;
            (*p).MinimumBuffers = 4;
            (*p).MaximumBuffers = 32;
            (*p).FlushTimer = 1;
            (*p).LoggerNameOffset = head as u32;
            let dst = buf.as_mut_ptr().cast::<u8>().add(head).cast::<u16>();
            std::ptr::copy_nonoverlapping(name.as_ptr(), dst, name.len());
        }
        Self { buf }
    }

    fn ptr(&mut self) -> *mut EVENT_TRACE_PROPERTIES {
        self.buf.as_mut_ptr().cast()
    }
}

/// The session name of the process `pid`.
pub fn session_name(pid: u32) -> String {
    format!("{SESSION_PREFIX} {pid}")
}

/// The process ID in a VIrage (or legacy BenchFlight) session name, `None`
/// for any other name.
pub fn session_pid(name: &str) -> Option<u32> {
    let rest = name
        .strip_prefix(SESSION_PREFIX)
        .or_else(|| name.strip_prefix(LEGACY_SESSION_PREFIX))?;
    let digits = rest.strip_prefix(' ')?;
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    digits.parse().ok()
}

/// Whether the process `pid` still runs. Only a definite "no such process"
/// (or an exit code) counts as gone: a process this one may not open
/// (another user's, protected) is taken as running.
fn process_running(pid: u32) -> bool {
    // SAFETY: plain call; the handle is closed below.
    let h = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
    if h.is_null() {
        // SAFETY: plain call right after the failed one.
        return unsafe { GetLastError() } != ERROR_INVALID_PARAMETER;
    }
    let mut code = 0u32;
    // SAFETY: our handle and an out pointer.
    let ok = unsafe { GetExitCodeProcess(h, &mut code) } != 0;
    // SAFETY: our handle, closed once.
    unsafe { CloseHandle(h) };
    !ok || code == STILL_ACTIVE as u32
}

/// Names of the running ETW sessions (read, compared, dropped).
fn session_names() -> Vec<String> {
    let head = std::mem::size_of::<EVENT_TRACE_PROPERTIES>();
    let bytes = head + 2 * QUERY_NAME_CHARS * 2;
    let mut bufs: Vec<Vec<u64>> = (0..MAX_SESSIONS).map(|_| vec![0u64; bytes.div_ceil(8)]).collect();
    let mut ptrs: Vec<*mut EVENT_TRACE_PROPERTIES> = bufs
        .iter_mut()
        .map(|b| {
            let p = b.as_mut_ptr().cast::<EVENT_TRACE_PROPERTIES>();
            // SAFETY: each buffer holds `bytes` zeroed, 8-aligned bytes: the
            // header and room for both names after it.
            unsafe {
                (*p).Wnode.BufferSize = bytes as u32;
                (*p).LoggerNameOffset = head as u32;
                (*p).LogFileNameOffset = (head + QUERY_NAME_CHARS * 2) as u32;
            }
            p
        })
        .collect();
    let mut count = 0u32;
    // SAFETY: MAX_SESSIONS valid property buffers with their sizes set.
    let rc = unsafe { QueryAllTracesW(ptrs.as_mut_ptr(), MAX_SESSIONS as u32, &mut count) };
    if rc != ERROR_SUCCESS && rc != windows_sys::Win32::Foundation::ERROR_MORE_DATA {
        return Vec::new();
    }
    ptrs.iter()
        .take((count as usize).min(MAX_SESSIONS))
        .filter_map(|&p| {
            // SAFETY: ETW filled the buffer; the name is NUL-terminated
            // inside it (at most QUERY_NAME_CHARS characters).
            unsafe {
                let off = (*p).LoggerNameOffset as usize;
                if off == 0 || off + 2 > bytes {
                    return None;
                }
                let name = p.cast::<u8>().add(off).cast::<u16>();
                let max = (bytes - off) / 2;
                let len = (0..max).find(|&i| *name.add(i) == 0)?;
                Some(String::from_utf16_lossy(std::slice::from_raw_parts(name, len)))
            }
        })
        .collect()
}

/// Stops the VIrage (and legacy BenchFlight) sessions of processes that no longer run (a game
/// that crashed or was killed during a run leaves its session behind; it
/// would hold one of the system's loggers until a reboot). Sessions of
/// running VIrage processes and every other session stay untouched.
/// Returns how many were stopped.
fn stop_stale_sessions(own_pid: u32) -> usize {
    let mut stopped = 0;
    for name in session_names() {
        if let Some(pid) = session_pid(&name)
            && pid != own_pid
            && !process_running(pid)
            && stop_by_name(&name) == ERROR_SUCCESS
        {
            stopped += 1;
        }
    }
    stopped
}

/// Stops a session of that name.
fn stop_by_name(name: &str) -> WIN32_ERROR {
    let mut props = Properties::new(name);
    let wname = wide(name);
    // SAFETY: valid properties buffer and name.
    unsafe { ControlTraceW(CONTROLTRACE_HANDLE { Value: 0 }, wname.as_ptr(), props.ptr(), EVENT_TRACE_CONTROL_STOP) }
}

/// Stops our own session by its handle.
fn stop_session(session: CONTROLTRACE_HANDLE, name: &str) {
    let mut props = Properties::new(name);
    // SAFETY: our session handle and a valid properties buffer.
    unsafe { ControlTraceW(session, std::ptr::null(), props.ptr(), EVENT_TRACE_CONTROL_STOP) };
}

/// The consumer callback: keeps this process's present starts.
///
/// Must not unwind (an `extern "system"` frame): no panicking call.
unsafe extern "system" fn on_event(rec: *mut EVENT_RECORD) {
    // SAFETY: ETW passes a valid record whose context is our `Collected`,
    // alive until the consumer thread was joined.
    let (rec, c) = unsafe {
        let rec = &*rec;
        (rec, &*(rec.UserContext as *const Collected))
    };
    let h = &rec.EventHeader;
    if h.ProcessId != c.pid {
        c.foreign.fetch_add(1, Ordering::Relaxed);
        return;
    }
    c.newest.fetch_max(h.TimeStamp, Ordering::Relaxed);
    if !guid_eq(&h.ProviderId, &DXGI_PROVIDER) || !PRESENT_START_IDS.contains(&h.EventDescriptor.Id) {
        return;
    }
    // The first member of both events is the swap chain (a pointer).
    let key = if usize::from(rec.UserDataLength) >= 8 && !rec.UserData.is_null() {
        // SAFETY: at least 8 bytes of user data.
        unsafe { rec.UserData.cast::<u64>().read_unaligned() }
    } else {
        0
    };
    let mut v = c.presents.lock().unwrap_or_else(|e| e.into_inner());
    if v.len() < MAX_EVENTS {
        v.push((h.TimeStamp, key));
    } else {
        c.dropped.fetch_add(1, Ordering::Relaxed);
    }
}

impl PresentTrace {
    /// Starts the session and its consumer thread.
    pub fn start() -> Result<Self, TraceError> {
        // SAFETY: plain call.
        let pid = unsafe { GetCurrentProcessId() };
        let stale = stop_stale_sessions(pid);
        if stale > 0 {
            crate::info!("etw: stopped {stale} session(s) left behind by ended VIrage processes");
        }
        let name = session_name(pid);
        let wname = wide(&name);
        let mut props = Properties::new(&name);
        let mut session = CONTROLTRACE_HANDLE { Value: 0 };
        // SAFETY: valid out pointer, name and properties.
        let mut rc = unsafe { StartTraceW(&mut session, wname.as_ptr(), props.ptr()) };
        if rc == ERROR_ALREADY_EXISTS {
            // This process's own name: a session an earlier run of this
            // process did not stop, or one of an ended process whose ID
            // was given to this one.
            stop_by_name(&name);
            props = Properties::new(&name);
            // SAFETY: as above.
            rc = unsafe { StartTraceW(&mut session, wname.as_ptr(), props.ptr()) };
        }
        match rc {
            ERROR_SUCCESS => {}
            ERROR_ACCESS_DENIED => return Err(TraceError::AccessDenied),
            e => return Err(TraceError::Failed(format!("StartTraceW error {e}"))),
        }

        // The provider, for this process only where the filter is supported.
        let mut pid_value = pid;
        let mut filter = EVENT_FILTER_DESCRIPTOR {
            Ptr: (&raw mut pid_value) as u64,
            Size: 4,
            Type: EVENT_FILTER_TYPE_PID,
        };
        // SAFETY: an all-zero ENABLE_TRACE_PARAMETERS is valid.
        let mut params: ENABLE_TRACE_PARAMETERS = unsafe { std::mem::zeroed() };
        params.Version = ENABLE_TRACE_PARAMETERS_VERSION_2;
        params.EnableFilterDesc = &mut filter;
        params.FilterDescCount = 1;
        let enable = |params: *const ENABLE_TRACE_PARAMETERS| {
            // SAFETY: our session, the provider GUID, valid parameters (or
            // none). Every keyword at the most verbose level: the present
            // events carry the analytic channel keyword.
            unsafe {
                EnableTraceEx2(session, &DXGI_PROVIDER, EVENT_CONTROL_CODE_ENABLE_PROVIDER, 5, u64::MAX, 0, 0, params)
            }
        };
        // Never without the filter: an unfiltered session would trace the
        // DXGI calls of every process on the machine.
        let rc = enable(&params);
        if rc != ERROR_SUCCESS {
            stop_session(session, &name);
            return Err(TraceError::Failed(format!(
                "the DXGI provider refused the process filter (EnableTraceEx2 error {rc}); not traced"
            )));
        }

        let collected = Arc::new(Collected {
            pid,
            presents: Mutex::new(Vec::with_capacity(16_384)),
            newest: AtomicI64::new(i64::MIN),
            dropped: AtomicU64::new(0),
            foreign: AtomicU64::new(0),
        });
        let context = Arc::into_raw(Arc::clone(&collected));
        let mut logger = wide(&name);
        // SAFETY: an all-zero EVENT_TRACE_LOGFILEW is valid.
        let mut log: EVENT_TRACE_LOGFILEW = unsafe { std::mem::zeroed() };
        log.LoggerName = logger.as_mut_ptr();
        log.Anonymous1.ProcessTraceMode =
            PROCESS_TRACE_MODE_REAL_TIME | PROCESS_TRACE_MODE_EVENT_RECORD | PROCESS_TRACE_MODE_RAW_TIMESTAMP;
        log.Anonymous2.EventRecordCallback = Some(on_event);
        log.Context = context.cast_mut().cast();
        // SAFETY: a valid log description; the name outlives the call.
        let trace = unsafe { OpenTraceW(&mut log) };
        if trace.Value == INVALID_TRACE {
            stop_session(session, &name);
            // SAFETY: the context was never handed out.
            drop(unsafe { Arc::from_raw(context) });
            return Err(TraceError::Failed("OpenTraceW failed".into()));
        }
        let handle = PROCESSTRACE_HANDLE { Value: trace.Value };
        let thread = std::thread::Builder::new().name("benchflight-etw".into()).spawn(move || {
            // Below the title's threads: the buffers hold seconds of events,
            // and a loss is detected (`WindowCount::lost`), never hidden.
            crate::worker::below_normal_priority();
            // SAFETY: our open trace; blocks until the session stops.
            let rc = unsafe { ProcessTrace(&handle, 1, std::ptr::null(), std::ptr::null()) };
            if rc != ERROR_SUCCESS && rc != ERROR_CANCELLED {
                crate::warn!("etw: ProcessTrace ended with error {rc}");
            }
        });
        match thread {
            Ok(t) => Ok(Self { name, session, trace, collected, context, thread: Some(t) }),
            Err(e) => {
                // SAFETY: our handles; the consumer never ran, so the
                // context was never used.
                unsafe {
                    CloseTrace(trace);
                    stop_session(session, &name);
                    drop(Arc::from_raw(context));
                }
                Err(TraceError::Failed(format!("consumer thread: {e}")))
            }
        }
    }

    /// Asks the session to hand over its buffers now.
    fn flush(&self) {
        let mut props = Properties::new(&self.name);
        // SAFETY: our session handle.
        unsafe { ControlTraceW(self.session, std::ptr::null(), props.ptr(), EVENT_TRACE_CONTROL_FLUSH) };
    }

    /// Events plus real-time buffers the session lost so far (`None` if the
    /// query failed, which is treated as a loss by the caller).
    fn lost(&self) -> Option<u64> {
        let mut props = Properties::new(&self.name);
        // SAFETY: our session handle and a properties buffer with room for
        // the name the query writes back.
        let rc = unsafe { ControlTraceW(self.session, std::ptr::null(), props.ptr(), EVENT_TRACE_CONTROL_QUERY) };
        // SAFETY: the buffer holds a filled EVENT_TRACE_PROPERTIES.
        let p = unsafe { &*props.ptr() };
        (rc == ERROR_SUCCESS).then(|| u64::from(p.EventsLost) + u64::from(p.RealTimeBuffersLost))
    }

    /// The presents with a time stamp in `(start_qpc, end_qpc]`, after the
    /// session delivered every event up to `end_qpc` (an event of this
    /// process stamped later arrived) or `wait` passed.
    pub fn count(&self, start_qpc: i64, end_qpc: i64, wait: Duration) -> WindowCount {
        self.flush();
        let deadline = Instant::now() + wait;
        while self.collected.newest.load(Ordering::Relaxed) <= end_qpc && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
        let lost = self.lost().unwrap_or(u64::MAX);
        let v = self.collected.presents.lock().unwrap_or_else(|e| e.into_inner());
        WindowCount {
            lost,
            ..count_window(&v, start_qpc, end_qpc, self.collected.dropped.load(Ordering::Relaxed))
        }
    }

    /// Events of other processes that reached the callback despite the
    /// process filter (dropped at once; 0 expected). Logged after a run as
    /// the proof that only this process was traced.
    pub fn foreign_events(&self) -> u64 {
        self.collected.foreign.load(Ordering::Relaxed)
    }
}

/// Counts `(time stamp, swap chain)` presents in `(start, end]`.
pub fn count_window(presents: &[(i64, u64)], start: i64, end: i64, dropped: u64) -> WindowCount {
    let mut per_chain: Vec<(u64, u64)> = Vec::new();
    for &(t, key) in presents {
        if t <= start || t > end {
            continue;
        }
        match per_chain.iter_mut().find(|(k, _)| *k == key) {
            Some((_, n)) => *n += 1,
            None => per_chain.push((key, 1)),
        }
    }
    WindowCount {
        presented: per_chain.iter().map(|&(_, n)| n).max().unwrap_or(0),
        all_swap_chains: per_chain.iter().map(|&(_, n)| n).sum(),
        swap_chains: per_chain.len() as u32,
        dropped,
        lost: 0,
    }
}

impl Drop for PresentTrace {
    fn drop(&mut self) {
        // Stopping the session ends ProcessTrace; the consumer thread is
        // joined before the context it uses is freed.
        stop_session(self.session, &self.name);
        // SAFETY: our trace handle, closed once.
        unsafe { CloseTrace(self.trace) };
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
        // SAFETY: the raw Arc made in `start`, no longer used by anyone.
        drop(unsafe { Arc::from_raw(self.context) });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn window_counts_the_busiest_swap_chain_inside_the_window_only() {
        let mut v = Vec::new();
        for i in 0..100i64 {
            v.push((i * 10, 0xAAAA)); // main chain: one present every 10 ticks
            if i % 10 == 0 {
                v.push((i * 10 + 1, 0xBBBB)); // a small second window
            }
        }
        let c = count_window(&v, 100, 600, 0);
        // (100, 600]: main presents at 110..=600 (50), second at 101, 201,
        // 301, 401, 501 (5).
        assert_eq!(c.presented, 50);
        assert_eq!(c.all_swap_chains, 55);
        assert_eq!(c.swap_chains, 2);
        assert_eq!(count_window(&v, 2000, 3000, 7), WindowCount { dropped: 7, ..Default::default() });
    }

    #[test]
    fn session_properties_carry_the_name_after_the_header() {
        let own = session_name(4242);
        let mut p = Properties::new(&own);
        let head = std::mem::size_of::<EVENT_TRACE_PROPERTIES>();
        // SAFETY: reading back the buffer just built.
        unsafe {
            let props = &*p.ptr();
            assert_eq!(props.LoggerNameOffset as usize, head);
            assert_eq!(props.Wnode.BufferSize as usize, head + (own.len() + 1) * 2);
            assert_eq!(props.Wnode.ClientContext, 1, "QPC time stamps");
            let name = std::slice::from_raw_parts(p.ptr().cast::<u8>().add(head).cast::<u16>(), own.len());
            assert_eq!(String::from_utf16(name).unwrap(), own);
        }
        assert_eq!(p.buf.as_ptr() as usize % 8, 0);
    }

    #[test]
    fn session_names_carry_the_process_id() {
        assert_eq!(session_name(4242), "VIrage Present Counter 4242");
        assert_eq!(session_pid("VIrage Present Counter 4242"), Some(4242));
        // Legacy sessions left by BenchFlight 0.1 / pre-rename builds are still cleaned up.
        assert_eq!(session_pid("BenchFlight Present Counter 4242"), Some(4242));
        // The name of the builds before per-process names, other software's
        // sessions and look-alikes are never taken for a VIrage session.
        for other in [
            "VIrage Present Counter",
            "VIrage Present Counter ",
            "VIrage Present Counter 12a",
            "VIrage Present Counter  12",
            "VIrage Present Counter 99999999999",
            "BenchFlight Present Counter",
            "BenchFlight Present Counter ",
            "BenchFlight Present Counter 12a",
            "NT Kernel Logger",
            "Circular Kernel Context Logger",
        ] {
            assert_eq!(session_pid(other), None, "{other}");
        }
    }

    #[test]
    fn running_processes_are_told_from_ended_ones() {
        // SAFETY: plain call.
        let own = unsafe { GetCurrentProcessId() };
        assert!(process_running(own));
        // The System process exists on every machine (and refuses to be
        // opened with these rights: a refusal counts as running).
        assert!(process_running(4));
        // Process IDs are multiples of 4: an odd one never exists.
        assert!(!process_running(4_000_001));
    }

    #[test]
    fn the_session_query_lists_running_sessions_without_keeping_any() {
        // Every Windows machine runs some ETW sessions (e.g. the event log's);
        // a refused query (no rights) gives an empty list, never an error.
        let names = session_names();
        println!("{} sessions visible", names.len());
        assert!(names.iter().all(|n| !n.contains('\0')));
        // Our own process has no session yet, so nothing of ours is stopped.
        // SAFETY: plain call.
        assert_eq!(stop_stale_sessions(unsafe { GetCurrentProcessId() }), 0);
    }

    fn qpc() -> i64 {
        let mut t = 0i64;
        // SAFETY: plain call.
        unsafe { windows_sys::Win32::System::Performance::QueryPerformanceCounter(&mut t) };
        t
    }

    /// Hardware proof (needs a desktop, a GPU and the right to start an ETW
    /// session, so not run by default:
    /// `cargo test -p virage-asi -- --ignored --nocapture presents`).
    /// A window of our own with a flip-model swap chain presents a known
    /// number of frames; the DXGI events must count exactly those, and two
    /// presents per "title frame" must read as 2x frame generation.
    #[test]
    #[ignore = "needs a desktop session, a GPU and ETW rights"]
    fn dxgi_events_count_the_presents_of_this_process() {
        let trace = match PresentTrace::start() {
            Ok(t) => t,
            Err(e) => panic!("{}", e.status()),
        };
        let window = hw::Window::new();
        let chain = hw::SwapChain::new(window.hwnd);
        // Let the session settle (first buffers).
        for _ in 0..10 {
            window.pump();
            chain.present(1);
        }
        std::thread::sleep(Duration::from_millis(300));
        for (label, frames, per_frame) in [("no generation", 120u64, 1u64), ("2x generation", 60, 2)] {
            let start = qpc();
            let last_before = chain.last_present_count();
            for _ in 0..frames {
                window.pump();
                for _ in 0..per_frame {
                    chain.present(1);
                }
            }
            let end = qpc();
            let presented_by_chain = u64::from(chain.last_present_count() - last_before);
            // More presents after the window, so the session hands over
            // everything up to `end`.
            for _ in 0..5 {
                window.pump();
                chain.present(1);
            }
            let c = trace.count(start, end, Duration::from_secs(5));
            let est = virage_model::framegen::estimate(c.presented, frames).unwrap();
            println!(
                "{label}: swap chain presented {presented_by_chain}, ETW counted {} ({} chains, all {}), ratio {:.3}, detected {} x{}; foreign events {}",
                c.presented,
                c.swap_chains,
                c.all_swap_chains,
                est.ratio,
                est.detected,
                est.multiplier,
                trace.foreign_events()
            );
            assert_eq!(trace.foreign_events(), 0, "only this process is traced");
            assert_eq!(c.presented, presented_by_chain, "{label}");
            assert_eq!(c.swap_chains, 1);
            assert_eq!((c.dropped, c.lost), (0, 0), "{label}");
            assert_eq!(est.detected, per_frame > 1, "{label}");
            assert_eq!(u64::from(est.multiplier), per_frame, "{label}");
        }
        drop(trace);
        // A second session starts cleanly after the first was dropped.
        drop(PresentTrace::start().expect("restart"));
    }

    /// A window and a D3D11 flip-model swap chain, for the hardware proof.
    mod hw {
        use std::ffi::c_void;
        use windows_sys::Win32::Foundation::HWND;
        use windows_sys::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress, LoadLibraryW};
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, MSG, PM_REMOVE, PeekMessageW,
            RegisterClassW, TranslateMessage, WNDCLASSW, WS_OVERLAPPEDWINDOW, WS_VISIBLE,
        };

        use super::super::wide;

        pub struct Window {
            pub hwnd: HWND,
        }

        impl Window {
            pub fn new() -> Self {
                let class = wide("VIragePresentProof");
                // SAFETY: plain window creation with the default procedure.
                unsafe {
                    let instance = GetModuleHandleW(std::ptr::null());
                    let wc = WNDCLASSW {
                        lpfnWndProc: Some(DefWindowProcW),
                        hInstance: instance,
                        lpszClassName: class.as_ptr(),
                        ..std::mem::zeroed()
                    };
                    RegisterClassW(&wc);
                    let title = wide("VIrage present proof");
                    let hwnd = CreateWindowExW(
                        0,
                        class.as_ptr(),
                        title.as_ptr(),
                        WS_OVERLAPPEDWINDOW | WS_VISIBLE,
                        64,
                        64,
                        320,
                        240,
                        std::ptr::null_mut(),
                        std::ptr::null_mut(),
                        instance,
                        std::ptr::null(),
                    );
                    assert!(!hwnd.is_null(), "window");
                    Self { hwnd }
                }
            }

            pub fn pump(&self) {
                // SAFETY: standard message loop on the creating thread.
                unsafe {
                    let mut msg: MSG = std::mem::zeroed();
                    while PeekMessageW(&mut msg, std::ptr::null_mut(), 0, 0, PM_REMOVE) != 0 {
                        TranslateMessage(&msg);
                        DispatchMessageW(&msg);
                    }
                }
            }
        }

        impl Drop for Window {
            fn drop(&mut self) {
                // SAFETY: our window.
                unsafe { DestroyWindow(self.hwnd) };
            }
        }

        #[repr(C)]
        struct SwapChainDesc {
            width: u32,
            height: u32,
            refresh_num: u32,
            refresh_den: u32,
            format: u32,
            scanline_order: u32,
            scaling: u32,
            sample_count: u32,
            sample_quality: u32,
            buffer_usage: u32,
            buffer_count: u32,
            output_window: HWND,
            windowed: i32,
            swap_effect: u32,
            flags: u32,
        }

        type CreateFn = unsafe extern "system" fn(
            *mut c_void,
            i32,
            *mut c_void,
            u32,
            *const i32,
            u32,
            u32,
            *const SwapChainDesc,
            *mut *mut c_void,
            *mut *mut c_void,
            *mut i32,
            *mut *mut c_void,
        ) -> i32;
        type ReleaseFn = unsafe extern "system" fn(*mut c_void) -> u32;
        type PresentFn = unsafe extern "system" fn(*mut c_void, u32, u32) -> i32;
        type LastPresentCountFn = unsafe extern "system" fn(*mut c_void, *mut u32) -> i32;

        /// Method `slot` of a COM object.
        ///
        /// # Safety
        /// `obj` must be a live COM object with at least `slot + 1` methods
        /// and `F` the method's exact type.
        unsafe fn method<F: Copy>(obj: *mut c_void, slot: usize) -> F {
            // SAFETY: the caller's.
            unsafe {
                let vtable = *(obj as *const *const usize);
                std::mem::transmute_copy::<usize, F>(&*vtable.add(slot))
            }
        }

        pub struct SwapChain {
            chain: *mut c_void,
            device: *mut c_void,
            context: *mut c_void,
        }

        impl SwapChain {
            pub fn new(hwnd: HWND) -> Self {
                // SAFETY: d3d11.dll's exported creator with a valid
                // description; the three objects are released in `drop`.
                unsafe {
                    let module = LoadLibraryW(wide("d3d11.dll").as_ptr());
                    assert!(!module.is_null(), "d3d11.dll");
                    let create = GetProcAddress(module, c"D3D11CreateDeviceAndSwapChain".as_ptr().cast())
                        .expect("D3D11CreateDeviceAndSwapChain");
                    let create: CreateFn = std::mem::transmute(create);
                    let desc = SwapChainDesc {
                        width: 0,
                        height: 0,
                        refresh_num: 0,
                        refresh_den: 0,
                        format: 87, // DXGI_FORMAT_B8G8R8A8_UNORM
                        scanline_order: 0,
                        scaling: 0,
                        sample_count: 1,
                        sample_quality: 0,
                        buffer_usage: 0x20, // DXGI_USAGE_RENDER_TARGET_OUTPUT
                        buffer_count: 2,
                        output_window: hwnd,
                        windowed: 1,
                        swap_effect: 4, // DXGI_SWAP_EFFECT_FLIP_DISCARD
                        flags: 0,
                    };
                    let (mut chain, mut device, mut context) =
                        (std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null_mut());
                    let mut level = 0i32;
                    let hr = create(
                        std::ptr::null_mut(),
                        1, // D3D_DRIVER_TYPE_HARDWARE
                        std::ptr::null_mut(),
                        0,
                        std::ptr::null(),
                        0,
                        7, // D3D11_SDK_VERSION
                        &desc,
                        &mut chain,
                        &mut device,
                        &mut level,
                        &mut context,
                    );
                    assert!(hr >= 0 && !chain.is_null(), "swap chain: {hr:#x}");
                    Self { chain, device, context }
                }
            }

            pub fn present(&self, sync: u32) {
                // SAFETY: IDXGISwapChain::Present is slot 8.
                let hr = unsafe { method::<PresentFn>(self.chain, 8)(self.chain, sync, 0) };
                assert!(hr >= 0, "present: {hr:#x}");
            }

            pub fn last_present_count(&self) -> u32 {
                let mut n = 0u32;
                // SAFETY: IDXGISwapChain::GetLastPresentCount is slot 17.
                let hr = unsafe { method::<LastPresentCountFn>(self.chain, 17)(self.chain, &mut n) };
                assert!(hr >= 0, "last present count: {hr:#x}");
                n
            }
        }

        impl Drop for SwapChain {
            fn drop(&mut self) {
                for obj in [self.context, self.chain, self.device] {
                    // SAFETY: our references, released once (IUnknown::Release).
                    unsafe { method::<ReleaseFn>(obj, 2)(obj) };
                }
            }
        }
    }
}
