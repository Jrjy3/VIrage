//! A collector (docs/collectors.md): process counters once a second, to
//! BENCHMARK_METRICS_DIR\virage.jsonl, one `{"metric", "value", "qpc_ns"}` per line.
//!
//! - `process.working_set_bytes`, `process.private_bytes`: the game's memory.
//! - `process.cpu_percent`: its CPU time over the last second, in percent of one core.
//! - `process.handles`, `process.threads`: kernel handles and threads.
//! - `frames.presents`: presents in the last second (frame capture on).
//!
//! record.py keeps the file as it is; anything reading `metrics/*.jsonl` reads it.

use std::fs::File;
use std::io::Write;
use std::sync::atomic::Ordering;
use std::time::Duration;

use windows_sys::Win32::Foundation::{CloseHandle, FILETIME, INVALID_HANDLE_VALUE};
use windows_sys::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, TH32CS_SNAPTHREAD, THREADENTRY32, Thread32First, Thread32Next,
};
use windows_sys::Win32::System::Performance::{QueryPerformanceCounter, QueryPerformanceFrequency};
use windows_sys::Win32::System::ProcessStatus::{GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS_EX};
use windows_sys::Win32::System::Threading::{
    GetCurrentProcess, GetCurrentProcessId, GetProcessHandleCount, GetProcessTimes,
};

fn qpc_ns() -> u64 {
    let (mut now, mut frequency) = (0i64, 0i64);
    unsafe {
        QueryPerformanceCounter(&mut now);
        QueryPerformanceFrequency(&mut frequency);
    }
    (now as i128 * 1_000_000_000 / frequency as i128) as u64
}

fn ticks(time: FILETIME) -> u64 {
    (time.dwHighDateTime as u64) << 32 | time.dwLowDateTime as u64
}

/// Kernel + user time of this process, 100 ns units.
fn cpu_time() -> u64 {
    let zero = FILETIME {
        dwLowDateTime: 0,
        dwHighDateTime: 0,
    };
    let (mut created, mut exited, mut kernel, mut user) = (zero, zero, zero, zero);
    unsafe {
        GetProcessTimes(
            GetCurrentProcess(),
            &mut created,
            &mut exited,
            &mut kernel,
            &mut user,
        )
    };
    ticks(kernel) + ticks(user)
}

fn threads() -> Option<u32> {
    // SAFETY: Toolhelp thread snapshot reads IDs only; the snapshot is closed before returning.
    unsafe {
        let snapshot = CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0);
        if snapshot.is_null() || snapshot == INVALID_HANDLE_VALUE {
            return None;
        }
        let mut entry: THREADENTRY32 = core::mem::zeroed();
        entry.dwSize = size_of::<THREADENTRY32>() as u32;
        let me = GetCurrentProcessId();
        let mut count = 0u32;
        let mut more = Thread32First(snapshot, &mut entry) != 0;
        while more {
            if entry.th32OwnerProcessID == me {
                count = count.saturating_add(1);
            }
            more = Thread32Next(snapshot, &mut entry) != 0;
        }
        CloseHandle(snapshot);
        (count > 0).then_some(count)
    }
}

fn run(mut file: File) {
    let mut last_cpu = cpu_time();
    let mut last_ns = qpc_ns();
    let mut last_presents = crate::present::PRESENTS.load(Ordering::Relaxed);
    loop {
        std::thread::sleep(Duration::from_secs(1));
        let now = qpc_ns();
        let mut samples: Vec<(&str, f64)> = Vec::new();
        let mut memory: PROCESS_MEMORY_COUNTERS_EX = unsafe { core::mem::zeroed() };
        memory.cb = size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32;
        if unsafe {
            GetProcessMemoryInfo(
                GetCurrentProcess(),
                (&mut memory as *mut PROCESS_MEMORY_COUNTERS_EX).cast(),
                memory.cb,
            )
        } != 0
        {
            samples.push(("process.working_set_bytes", memory.WorkingSetSize as f64));
            samples.push(("process.private_bytes", memory.PrivateUsage as f64));
        }
        let cpu = cpu_time();
        let elapsed_ns = (now - last_ns).max(1) as f64;
        samples.push((
            "process.cpu_percent",
            (cpu - last_cpu) as f64 * 100.0 * 100.0 / elapsed_ns,
        ));
        (last_cpu, last_ns) = (cpu, now);
        let mut handles = 0u32;
        if unsafe { GetProcessHandleCount(GetCurrentProcess(), &mut handles) } != 0 {
            samples.push(("process.handles", handles as f64));
        }
        if let Some(count) = threads() {
            samples.push(("process.threads", count as f64));
        }
        let presents = crate::present::PRESENTS.load(Ordering::Relaxed);
        samples.push(("frames.presents", (presents - last_presents) as f64));
        last_presents = presents;
        let mut lines = String::new();
        for (metric, value) in samples {
            if value.is_finite() {
                lines.push_str(&format!(
                    "{{\"metric\":\"{metric}\",\"value\":{value},\"qpc_ns\":{now}}}\n"
                ));
            }
        }
        if file
            .write_all(lines.as_bytes())
            .and_then(|()| file.flush())
            .is_err()
        {
            return;
        }
    }
}

/// Starts the collector when the runner gives a metrics folder.
pub fn start() {
    let Some(dir) = std::env::var_os("BENCHMARK_METRICS_DIR") else {
        return;
    };
    match File::options()
        .create(true)
        .append(true)
        .open(std::path::Path::new(&dir).join("virage.jsonl"))
    {
        Ok(file) => {
            std::thread::spawn(move || run(file));
        }
        Err(_) => eprintln!("virage: cannot open metrics\\virage.jsonl"),
    }
}
