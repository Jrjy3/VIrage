// SPDX-License-Identifier: GPL-3.0-or-later
//! Process-wide state shared by the two hook callbacks and the worker.
//!
//! Lock discipline: the camera hook takes the engine lock for the duration
//! of `Engine::on_frame` (plain memory reads inside, no title calls). The
//! script hook copies the order under the engine lock, releases it, runs
//! the title calls holding only the script lock (`try_lock`: a re-entrant
//! tick is skipped, never deadlocks), then hands the ack back under the
//! engine lock. No lock is ever held across file I/O.
//!
//! The worker never polls the engine: it reads a copy of the engine status
//! that every engine caller refreshes while it holds the engine lock (the
//! title threads with `try_lock`, so they never wait for the worker). The
//! worker takes the engine lock only for rare, short operations (start with
//! a plan built beforehand, cancel, watchdog, taking the result), so a
//! preempted worker cannot stall the render thread inside the hook.

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard, OnceLock};

use windows_sys::Win32::System::Performance::QueryPerformanceFrequency;

use crate::engine::{Engine, FrameInput, Order, Status};
use crate::game::Title;
use crate::hook::Regs;
use crate::script::ScriptSide;

pub struct Runtime {
    pub title: Title,
    engine: Mutex<Engine>,
    pub script: Mutex<ScriptSide>,
    /// Engine status as of the last engine call (see the module docs).
    status: Mutex<Status>,
    pub qpc_freq: u64,
    /// A panic in the camera hook disabled it (the run is ended, the
    /// restore still happens on the script thread).
    pub frame_faulted: AtomicBool,
    /// A panic in the script hook disabled it.
    pub script_faulted: AtomicBool,
    /// Setup failed after a hook was installed: both callbacks return at
    /// once (an installed detour stays in place but does nothing).
    pub disabled: AtomicBool,
    /// The script side has work outside any run (a player collision owed
    /// by a failed restore): keep ticking it without an order.
    script_idle_work: AtomicBool,
    /// Harness start-up skip (see [`crate::startup`]): [`STARTUP_OFF`],
    /// [`STARTUP_REQUESTED`] (the script hook works on it) or [`STARTUP_DONE`].
    startup: AtomicU8,
    pub frame_calls: AtomicU64,
    pub script_calls: AtomicU64,
}

static RUNTIME: OnceLock<Runtime> = OnceLock::new();

pub const STARTUP_OFF: u8 = 0;
pub const STARTUP_REQUESTED: u8 = 1;
pub const STARTUP_DONE: u8 = 2;

/// Test builds only: the next camera-hook call panics inside the callback,
/// to prove the fault path end to end. Not compiled into the mod.
#[cfg(test)]
static FAULT_NEXT_FRAME: AtomicBool = AtomicBool::new(false);

pub fn qpc_frequency() -> u64 {
    let mut f = 0i64;
    // SAFETY: valid out-pointer; cannot fail on Windows XP and later.
    unsafe { QueryPerformanceFrequency(&mut f) };
    f.max(1) as u64
}

pub fn qpc_now() -> u64 {
    let mut c = 0i64;
    // SAFETY: valid out-pointer.
    unsafe { windows_sys::Win32::System::Performance::QueryPerformanceCounter(&mut c) };
    c as u64
}

/// Installs the process-wide runtime (once).
pub fn init(title: Title) -> Result<&'static Runtime, &'static str> {
    RUNTIME
        .set(Runtime::new(title))
        .map_err(|_| "runtime already initialized")?;
    RUNTIME.get().ok_or("runtime missing")
}

pub fn get() -> Option<&'static Runtime> {
    RUNTIME.get()
}

impl Runtime {
    fn new(title: Title) -> Self {
        Self {
            title,
            engine: Mutex::new(Engine::default()),
            script: Mutex::new(ScriptSide::default()),
            status: Mutex::new(Engine::default().status()),
            qpc_freq: qpc_frequency(),
            frame_faulted: AtomicBool::new(false),
            script_faulted: AtomicBool::new(false),
            disabled: AtomicBool::new(false),
            script_idle_work: AtomicBool::new(false),
            startup: AtomicU8::new(STARTUP_OFF),
            frame_calls: AtomicU64::new(0),
            script_calls: AtomicU64::new(0),
        }
    }

    /// Worker: the script hook ends the title's start-up scripts from now
    /// on (harness mode with exit; see [`crate::startup`]).
    pub fn request_startup_skip(&self) {
        self.startup.store(STARTUP_REQUESTED, Ordering::Release);
    }

    /// The start-up skip ran to its end (clean or given up).
    pub fn startup_done(&self) -> bool {
        self.startup.load(Ordering::Acquire) == STARTUP_DONE
    }

    fn engine_guard(&self) -> MutexGuard<'_, Engine> {
        self.engine.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Worker thread: runs `f` under the engine lock and refreshes the
    /// status copy before the lock is released. `f` must be short: build
    /// its inputs before and drop its outputs after the call (no I/O, no
    /// COM, no large copies under the lock).
    pub fn with_engine<R>(&self, f: impl FnOnce(&mut Engine) -> R) -> R {
        let mut e = self.engine_guard();
        let r = f(&mut e);
        // Uncontended: title threads only `try_lock` it while they hold the
        // engine lock, which this thread holds now.
        *self.status.lock().unwrap_or_else(|p| p.into_inner()) = e.status();
        r
    }

    /// Title threads: refresh the copy only if nobody reads it right now.
    fn publish(&self, e: &Engine) {
        if let Ok(mut s) = self.status.try_lock() {
            *s = e.status();
        }
    }

    /// The engine status as of the last engine call (worker thread; never
    /// touches the engine lock).
    pub fn status(&self) -> Status {
        *self.status.lock().unwrap_or_else(|p| p.into_inner())
    }

    fn frame(&self, frame: usize) {
        self.frame_calls.fetch_add(1, Ordering::Relaxed);
        #[cfg(test)]
        if FAULT_NEXT_FRAME.swap(false, Ordering::SeqCst) {
            panic!("injected camera hook fault (test)");
        }
        let live = self.title.live();
        let input = FrameInput {
            qpc: self.title.engine_qpc(),
            qpc_freq: self.qpc_freq,
            sys_pause: live.sys_pause,
            paused: live.paused(),
        };
        let title = &self.title;
        let player = || title.player_position();
        let out = {
            let mut e = self.engine_guard();
            let out = e.on_frame(&input, &player);
            self.publish(&e);
            out
        };
        if let Some(cam) = out
            && frame != 0
        {
            // SAFETY: `frame` is rcx of camManager::CommitRenderedFrame, the
            // camFrame being committed on this very call.
            unsafe { self.title.write_camera(frame as *mut u8, &cam) };
        }
    }

    pub fn script_faulted(&self) -> bool {
        self.script_faulted.load(Ordering::Acquire)
    }

    pub fn frame_faulted(&self) -> bool {
        self.frame_faulted.load(Ordering::Acquire)
    }

    fn script_tick(&self) {
        self.script_calls.fetch_add(1, Ordering::Relaxed);
        let order = self.engine_guard().order();
        let startup = self.startup.load(Ordering::Acquire) == STARTUP_REQUESTED;
        if order == Order::None && !startup && !self.script_idle_work.load(Ordering::Relaxed) {
            return;
        }
        let Ok(mut side) = self.script.try_lock() else {
            return;
        };
        if startup && side.startup_tick(&self.title) {
            self.startup.store(STARTUP_DONE, Ordering::Release);
        }
        let ack = side.tick(&order, &self.title, &self.title, &self.title);
        self.script_idle_work.store(side.idle_work(), Ordering::Relaxed);
        drop(side);
        if let Some(a) = ack {
            let mut e = self.engine_guard();
            e.ack(a);
            self.publish(&e);
        }
    }
}

/// Hook callback for `camManager::CommitRenderedFrame` (rcx = camFrame*).
///
/// # Safety
/// Called only by the hook thunk with its live register block.
pub unsafe extern "system" fn on_commit_frame(regs: *mut Regs) {
    let Some(rt) = RUNTIME.get() else { return };
    if rt.frame_faulted.load(Ordering::Relaxed) || rt.disabled.load(Ordering::Relaxed) {
        return;
    }
    // SAFETY: the thunk passes a valid register block.
    let frame = unsafe { (*regs).rcx } as usize;
    if catch_unwind(AssertUnwindSafe(|| rt.frame(frame))).is_err() {
        rt.frame_faulted.store(true, Ordering::Release);
        let _ = catch_unwind(AssertUnwindSafe(|| {
            let mut e = rt.engine_guard();
            e.force_finish(benchflight_model::reasons::INTERNAL_ERROR);
            *rt.status.lock().unwrap_or_else(|p| p.into_inner()) = e.status();
        }));
        let _ = catch_unwind(AssertUnwindSafe(|| {
            crate::error!("internal error in the camera hook (see the PANIC line): camera hook disabled, run ended");
        }));
    }
}

/// Hook callback for `scrThread::UpdateAll` (main thread, before the
/// script scheduler runs this frame's scripts).
///
/// # Safety
/// Called only by the hook thunk with its live register block.
pub unsafe extern "system" fn on_script_tick(_regs: *mut Regs) {
    let Some(rt) = RUNTIME.get() else { return };
    if rt.script_faulted.load(Ordering::Relaxed) || rt.disabled.load(Ordering::Relaxed) {
        return;
    }
    if catch_unwind(AssertUnwindSafe(|| rt.script_tick())).is_err() {
        rt.script_faulted.store(true, Ordering::Release);
        let _ = catch_unwind(AssertUnwindSafe(|| {
            let mut e = rt.engine_guard();
            e.force_finish(benchflight_model::reasons::INTERNAL_ERROR);
            *rt.status.lock().unwrap_or_else(|p| p.into_inner()) = e.status();
        }));
        let _ = catch_unwind(AssertUnwindSafe(|| {
            crate::error!("internal error in the script hook (see the PANIC line): script hook disabled");
        }));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::tests::plan;
    use crate::envlock::EnvTarget;
    use crate::title;
    use benchflight_model::route::SHIPPED_ROUTES;
    use windows_sys::Win32::System::Memory::{
        MEM_COMMIT, MEM_RESERVE, PAGE_EXECUTE_READ, PAGE_NOACCESS, PAGE_READWRITE, VirtualAlloc, VirtualProtect,
    };

    const PAGE: usize = 0x1000;

    /// A synthetic title image in this process: the full `SizeOfImage`
    /// reserved, the pages of every `.data` global committed (all zero: no
    /// pause, no front end), every called title function a bare `ret`.
    /// Never freed: the process-wide runtime keeps pointing at it.
    fn synthetic_title() -> usize {
        let size = title::PE_SIZE_OF_IMAGE as usize;
        // SAFETY: a plain reservation of free address space.
        let base = unsafe { VirtualAlloc(std::ptr::null(), size, MEM_RESERVE, PAGE_NOACCESS) } as usize;
        assert_ne!(base, 0);
        let commit = |addr: usize, len: usize| {
            let start = addr & !(PAGE - 1);
            let end = (addr + len + PAGE - 1) & !(PAGE - 1);
            // SAFETY: inside our own reservation.
            assert!(!unsafe { VirtualAlloc(start as _, end - start, MEM_COMMIT, PAGE_READWRITE) }.is_null());
        };
        for (rva, width) in title::DATA_GLOBALS {
            commit(base + rva, width);
        }
        for s in title::CALLED_SITES {
            commit(base + s.rva, 1);
            // SAFETY: committed read-write just above.
            unsafe { ((base + s.rva) as *mut u8).write(0xC3) };
        }
        for s in title::CALLED_SITES {
            let mut old = 0;
            // SAFETY: committed pages of our reservation.
            let ok = unsafe { VirtualProtect(((base + s.rva) & !(PAGE - 1)) as _, PAGE, PAGE_EXECUTE_READ, &mut old) };
            assert_ne!(ok, 0);
        }
        base
    }

    /// The one test that installs the process-wide runtime: the two hook
    /// callbacks, exactly as the thunks call them, drive a whole camera
    /// run over a synthetic title; the worker side only uses
    /// `with_engine` and the status copy.
    #[test]
    fn hook_callbacks_drive_a_whole_run_through_the_runtime() {
        let base = synthetic_title();
        // SAFETY: every global is committed; the called functions are `ret`
        // stubs, and a camera route with an untouched environment calls none.
        let rt = init(unsafe { Title::new(base, false) }).expect("the only runtime of this test process");
        // SAFETY: as above, for the second (refused) runtime.
        assert_eq!(init(unsafe { Title::new(base, false) }).err(), Some("runtime already initialized"));
        let put = |rva: usize, v: u64| {
            // SAFETY: committed 8-byte global of the synthetic image.
            unsafe { ((base + rva) as *mut u64).write_volatile(v) }
        };
        let ped = vec![0u64; 0x40];
        put(title::LOCAL_PLAYER, ped.as_ptr() as u64);
        assert!(rt.title.live().world_live());

        let route = SHIPPED_ROUTES.iter().find(|(n, _)| *n == "city_60s_camera.flight").unwrap().1;
        let mut p = plan(route);
        p.env = EnvTarget::default();
        let started = rt.with_engine(|e| e.start(p)).unwrap();
        assert_eq!(started.run_id, 1);
        // The status copy is refreshed under the engine lock.
        let st = rt.status();
        assert!(st.run_id == 1 && st.phase.active() && !st.result_ready, "{st:?}");

        let mut cam = [0u8; title::cam_frame::SIZE];
        // SAFETY: plain integers.
        let mut regs: Regs = unsafe { std::mem::zeroed() };
        regs.rcx = cam.as_mut_ptr() as u64;
        let step = rt.qpc_freq / 60;
        let mut qpc = 1_000_000_u64;
        let mut frames = 0u64;
        let mut tick = |frames: &mut u64| {
            qpc += step;
            put(title::ENGINE_FRAME_QPC, qpc);
            // SAFETY: a valid register block whose rcx is a camFrame-sized buffer.
            unsafe {
                on_commit_frame(&mut regs);
                on_script_tick(&mut regs);
            }
            *frames += 1;
        };
        while !rt.status().result_ready && frames < 20_000 {
            tick(&mut frames);
            if frames == 200 {
                // Title threads never wait for the status reader: while the
                // copy is held, frames go on and only the copy stays behind.
                let held = rt.status.lock().unwrap();
                let before = held.frames_seen;
                for _ in 0..10 {
                    tick(&mut frames);
                }
                assert_eq!(held.frames_seen, before);
                assert_eq!(rt.engine_guard().status().frames_seen, before + 10);
                drop(held);
                tick(&mut frames);
                assert_eq!(rt.status().frames_seen, before + 11);
            }
        }
        let st = rt.status();
        assert!(st.result_ready, "no result after {frames} frames: {st:?}");
        let result = rt.with_engine(Engine::take_result).expect("result");
        assert!(result.valid(), "{:?}", result.invalid_reason);
        assert!((3500..3700).contains(&result.frames.len()), "{}", result.frames.len());
        assert_eq!(rt.frame_calls.load(Ordering::Relaxed), frames);
        assert_eq!(rt.script_calls.load(Ordering::Relaxed), frames);
        assert!(!rt.frame_faulted.load(Ordering::Relaxed) && !rt.script_faulted.load(Ordering::Relaxed));
        // The flight camera was written into the committed camFrame.
        let pos = &cam[title::cam_frame::POSITION..title::cam_frame::POSITION + 16];
        assert!(pos.iter().any(|&b| b != 0), "camera position never written");
        assert!(!rt.status().result_ready && !rt.status().phase.active());

        // Disabled after a failed setup: both callbacks return at once.
        rt.disabled.store(true, Ordering::SeqCst);
        tick(&mut frames);
        assert_eq!(rt.frame_calls.load(Ordering::Relaxed), frames - 1);
        assert_eq!(rt.script_calls.load(Ordering::Relaxed), frames - 1);
        rt.disabled.store(false, Ordering::SeqCst);
        assert_eq!(crate::worker::runtime_fault(rt), None);

        // A panic inside the camera hook (last: it stays off for good). It is
        // caught, the run ends as internal_error, the status copy shows the
        // result, the hook returns at once from then on, the script hook
        // still restores, and the worker refuses further runs.
        let mut p = plan(route);
        p.env = EnvTarget::default();
        assert_eq!(rt.with_engine(|e| e.start(p)).unwrap().run_id, 2);
        for _ in 0..30 {
            tick(&mut frames);
        }
        FAULT_NEXT_FRAME.store(true, Ordering::SeqCst);
        let calls = rt.frame_calls.load(Ordering::Relaxed);
        tick(&mut frames);
        assert!(rt.frame_faulted.load(Ordering::Relaxed));
        assert_eq!(rt.frame_calls.load(Ordering::Relaxed), calls + 1);
        assert!(rt.status().result_ready);
        let r = rt.with_engine(Engine::take_result).expect("result");
        assert_eq!(r.invalid_reason.as_deref(), Some("internal_error"));
        assert!(r.notes.iter().any(|n| n.contains("ended early") && n.contains("internal_error")), "{:?}", r.notes);
        tick(&mut frames);
        assert_eq!(rt.frame_calls.load(Ordering::Relaxed), calls + 1, "a faulted hook stays off");
        assert!(!rt.status().restore_pending, "the script hook restored the run");
        assert!(crate::worker::runtime_fault(rt).is_some_and(|m| m.contains("camera hook")));
        put(title::LOCAL_PLAYER, 0);
        drop(ped);
    }
}
