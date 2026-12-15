// SPDX-License-Identifier: GPL-3.0-or-later
//! System information for the run document: OS and build, CPU, cores, RAM,
//! every hardware GPU with its exact driver version. DXGI is loaded at run
//! time from the Windows system folder (`dxgi.dll`, already loaded by any
//! D3D12 title) and used through its documented COM vtables; nothing is
//! hooked, no device is created.

use std::ffi::c_void;

use benchflight_model::report::{GpuInfo, SystemInfo};
use windows_sys::Win32::Foundation::{ERROR_SUCCESS, FreeLibrary, HMODULE};
use windows_sys::Win32::System::LibraryLoader::{
    GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS, GetModuleHandleExW, GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32,
    LoadLibraryExW,
};
use windows_sys::Win32::System::Registry::{
    HKEY, HKEY_LOCAL_MACHINE, KEY_READ, RRF_RT_REG_DWORD, RRF_RT_REG_SZ, RegCloseKey, RegEnumKeyExW, RegGetValueW,
    RegOpenKeyExW,
};
use windows_sys::Win32::System::SystemInformation::{GetSystemDirectoryW, GlobalMemoryStatusEx, MEMORYSTATUSEX};
use windows_sys::Win32::System::Threading::GetActiveProcessorCount;

pub fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// The full path of a DLL in the Windows system folder.
pub fn system_dll_path(name: &str) -> Option<Vec<u16>> {
    let mut buf = vec![0u16; 520];
    // SAFETY: a buffer of the length passed.
    let n = unsafe { GetSystemDirectoryW(buf.as_mut_ptr(), buf.len() as u32) } as usize;
    if n == 0 || n >= buf.len() {
        return None;
    }
    buf.truncate(n);
    buf.extend(format!("\\{name}").encode_utf16());
    buf.push(0);
    Some(buf)
}

/// Loads a DLL of Windows from the system folder by its full path (its own
/// imports from there too). A file of the same name beside the title or on
/// the search path is never loaded by BenchFlight; a copy of that name the
/// title loaded from elsewhere is not used either. NULL if not loaded.
pub fn system_library(name: &str) -> HMODULE {
    let Some(path) = system_dll_path(name) else {
        return std::ptr::null_mut();
    };
    // SAFETY: a NUL-terminated absolute path; called on a worker thread.
    unsafe { LoadLibraryExW(path.as_ptr(), std::ptr::null_mut(), LOAD_LIBRARY_SEARCH_SYSTEM32) }
}

fn from_wide(buf: &[u16]) -> String {
    let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    String::from_utf16_lossy(&buf[..end]).trim().to_owned()
}

/// `REG_SZ` value under `HKEY_LOCAL_MACHINE` (`None` if missing).
pub fn hklm_string(key: &str, value: &str) -> Option<String> {
    let (k, v) = (wide(key), wide(value));
    let mut buf = vec![0u16; 512];
    let mut len = (buf.len() * 2) as u32;
    // SAFETY: valid NUL-terminated names, output buffer of `len` bytes.
    let rc = unsafe {
        RegGetValueW(HKEY_LOCAL_MACHINE, k.as_ptr(), v.as_ptr(), RRF_RT_REG_SZ, std::ptr::null_mut(), buf.as_mut_ptr().cast(), &mut len)
    };
    (rc == ERROR_SUCCESS).then(|| from_wide(&buf))
}

/// `REG_DWORD` value under `HKEY_LOCAL_MACHINE` (`None` if missing).
pub fn hklm_dword(key: &str, value: &str) -> Option<u32> {
    let (k, v) = (wide(key), wide(value));
    let mut out = 0u32;
    let mut len = 4u32;
    // SAFETY: as above, 4-byte output.
    let rc = unsafe {
        RegGetValueW(HKEY_LOCAL_MACHINE, k.as_ptr(), v.as_ptr(), RRF_RT_REG_DWORD, std::ptr::null_mut(), (&mut out as *mut u32).cast(), &mut len)
    };
    (rc == ERROR_SUCCESS).then_some(out)
}

const NT_KEY: &str = r"SOFTWARE\Microsoft\Windows NT\CurrentVersion";

/// `(os, os_build)`, e.g. `("Windows 11 Pro 23H2", "22631.4602")`.
pub fn os_version() -> (String, String) {
    let product = hklm_string(NT_KEY, "ProductName").unwrap_or_else(|| "Windows".into());
    let display = hklm_string(NT_KEY, "DisplayVersion")
        .or_else(|| hklm_string(NT_KEY, "ReleaseId"))
        .unwrap_or_default();
    let build = hklm_string(NT_KEY, "CurrentBuildNumber").unwrap_or_default();
    let ubr = hklm_dword(NT_KEY, "UBR");
    os_strings(&product, &display, &build, ubr)
}

/// Windows 11 still reports "Windows 10" as `ProductName`; build 22000 and
/// later is Windows 11.
pub fn os_strings(product: &str, display: &str, build: &str, ubr: Option<u32>) -> (String, String) {
    let mut name = product.trim().to_owned();
    if build.parse::<u32>().is_ok_and(|b| b >= 22_000) && name.starts_with("Windows 10") {
        name = name.replacen("Windows 10", "Windows 11", 1);
    }
    if !display.is_empty() {
        name = format!("{name} {display}");
    }
    let build = match ubr {
        Some(u) if !build.is_empty() => format!("{build}.{u}"),
        _ => build.to_owned(),
    };
    (name, build)
}

/// Processor brand string from CPUID leaves 0x80000002..4.
pub fn cpu_brand() -> String {
    use std::arch::x86_64::__cpuid;
    // CPUID is available on every x86-64 CPU.
    let max = __cpuid(0x8000_0000).eax;
    if max < 0x8000_0004 {
        return "unknown CPU".into();
    }
    let mut bytes = Vec::with_capacity(48);
    for leaf in 0x8000_0002u32..=0x8000_0004 {
        let r = __cpuid(leaf);
        for v in [r.eax, r.ebx, r.ecx, r.edx] {
            bytes.extend_from_slice(&v.to_le_bytes());
        }
    }
    let s = String::from_utf8_lossy(&bytes);
    let s = s.trim_matches(char::from(0)).trim();
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

pub fn logical_cores() -> u32 {
    // SAFETY: plain query; 0xFFFF = ALL_PROCESSOR_GROUPS.
    unsafe { GetActiveProcessorCount(0xFFFF) }
}

pub fn ram_mb() -> u64 {
    // SAFETY: POD with dwLength set as required.
    let mut m: MEMORYSTATUSEX = unsafe { std::mem::zeroed() };
    m.dwLength = size_of::<MEMORYSTATUSEX>() as u32;
    // SAFETY: valid out-pointer.
    if unsafe { GlobalMemoryStatusEx(&mut m) } == 0 {
        return 0;
    }
    m.ullTotalPhys / (1024 * 1024)
}

// ---- DXGI through its COM vtables ----

#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct Guid(u32, u16, u16, [u8; 8]);

const IID_IDXGI_FACTORY1: Guid = Guid(0x770A_AE78, 0xF26F, 0x4DBA, [0xA8, 0x29, 0x25, 0x3C, 0x83, 0xD1, 0xB3, 0x87]);
const IID_IDXGI_ADAPTER3: Guid = Guid(0x6459_67A4, 0x1392, 0x4310, [0xA7, 0x98, 0x80, 0x53, 0xCE, 0x3E, 0x93, 0xFD]);
const IID_IDXGI_DEVICE: Guid = Guid(0x54EC_77FA, 0x1377, 0x44E6, [0x8C, 0x32, 0x88, 0xFD, 0x5F, 0x44, 0xC8, 0x4C]);
const DXGI_ERROR_NOT_FOUND: i32 = 0x887A_0002_u32 as i32;
const DXGI_ADAPTER_FLAG_SOFTWARE: u32 = 2;

#[repr(C)]
struct AdapterDesc1 {
    description: [u16; 128],
    vendor_id: u32,
    device_id: u32,
    sub_sys_id: u32,
    revision: u32,
    dedicated_video_memory: usize,
    dedicated_system_memory: usize,
    shared_system_memory: usize,
    luid_low: u32,
    luid_high: i32,
    flags: u32,
}

/// `DXGI_QUERY_VIDEO_MEMORY_INFO`.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct VideoMemory {
    pub budget: u64,
    pub current_usage: u64,
    pub available_for_reservation: u64,
    pub current_reservation: u64,
}

type CreateFactoryFn = unsafe extern "system" fn(*const Guid, *mut *mut c_void) -> i32;
type ReleaseFn = unsafe extern "system" fn(*mut c_void) -> u32;
type QueryInterfaceFn = unsafe extern "system" fn(*mut c_void, *const Guid, *mut *mut c_void) -> i32;
type EnumAdapters1Fn = unsafe extern "system" fn(*mut c_void, u32, *mut *mut c_void) -> i32;
type GetDesc1Fn = unsafe extern "system" fn(*mut c_void, *mut AdapterDesc1) -> i32;
type CheckInterfaceSupportFn = unsafe extern "system" fn(*mut c_void, *const Guid, *mut i64) -> i32;
type QueryVideoMemoryInfoFn = unsafe extern "system" fn(*mut c_void, u32, u32, *mut VideoMemory) -> i32;

/// Owned COM pointer (released on drop).
struct Com(*mut c_void);

impl Com {
    /// Function `index` of the object's vtable.
    ///
    /// # Safety
    /// `F` must be the documented signature of that vtable slot.
    unsafe fn method<F: Copy>(&self, index: usize) -> F {
        // SAFETY: a live COM object starts with its vtable pointer; the
        // caller names a slot of the documented interface.
        unsafe {
            let vtbl = *(self.0 as *const *const usize);
            std::mem::transmute_copy::<usize, F>(&*vtbl.add(index))
        }
    }
}

impl Drop for Com {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: IUnknown::Release (slot 2) of an object we own a reference to.
            unsafe { self.method::<ReleaseFn>(2)(self.0) };
        }
    }
}

// SAFETY: DXGI factories and adapters are free-threaded objects.
unsafe impl Send for Com {}

/// One reference on `dxgi.dll`. Declared as the last field of its holder
/// (fields drop in declaration order), so the module is released only after
/// every COM object of the holder: an adapter may outlive its factory.
struct DxgiModule(HMODULE);

// SAFETY: a module reference may be released from any thread.
unsafe impl Send for DxgiModule {}

impl DxgiModule {
    /// One more reference on the same module.
    fn add_ref(&self) -> Option<Self> {
        let mut h = std::ptr::null_mut();
        // SAFETY: the module base is an address inside the loaded module;
        // without UNCHANGED_REFCOUNT the call adds a reference.
        let ok = unsafe { GetModuleHandleExW(GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS, self.0.cast_const().cast(), &mut h) };
        (ok != 0 && !h.is_null()).then_some(Self(h))
    }
}

impl Drop for DxgiModule {
    fn drop(&mut self) {
        // SAFETY: a reference taken by LoadLibraryExW or GetModuleHandleExW.
        unsafe { FreeLibrary(self.0) };
    }
}

pub struct Adapter {
    com: Com,
    /// IDXGIAdapter3 for memory queries (Windows 10+).
    adapter3: Option<Com>,
    pub info: GpuInfo,
    pub luid: (u32, i32),
    _module: Option<DxgiModule>,
}

impl Adapter {
    /// Process-local usage and budget of the local (dedicated VRAM, group 0)
    /// and non-local (shared system memory, group 1) segment groups.
    pub fn memory(&self) -> Option<(VideoMemory, VideoMemory)> {
        let a3 = self.adapter3.as_ref()?;
        let mut local = VideoMemory::default();
        let mut shared = VideoMemory::default();
        // SAFETY: IDXGIAdapter3::QueryVideoMemoryInfo (slot 14), node 0.
        let (r1, r2) = unsafe {
            let q = a3.method::<QueryVideoMemoryInfoFn>(14);
            (q(a3.0, 0, 0, &mut local), q(a3.0, 0, 1, &mut shared))
        };
        (r1 >= 0 && r2 >= 0).then_some((local, shared))
    }

    /// User-mode driver version (`IDXGIAdapter::CheckInterfaceSupport`).
    fn umd_version(&self) -> Option<String> {
        let mut v = 0i64;
        // SAFETY: IDXGIAdapter::CheckInterfaceSupport (slot 9).
        let hr = unsafe { self.com.method::<CheckInterfaceSupportFn>(9)(self.com.0, &IID_IDXGI_DEVICE, &mut v) };
        (hr >= 0 && v != 0).then(|| {
            let v = v as u64;
            format!("{}.{}.{}.{}", v >> 48, (v >> 32) & 0xFFFF, (v >> 16) & 0xFFFF, v & 0xFFFF)
        })
    }
}

pub struct Dxgi {
    factory: Com,
    module: DxgiModule,
}

impl Dxgi {
    pub fn open() -> Option<Self> {
        let lib = system_library("dxgi.dll");
        if lib.is_null() {
            return None;
        }
        // Released on every path below, after the factory.
        let module = DxgiModule(lib);
        // SAFETY: exported function of dxgi.dll with this documented signature.
        let create: CreateFactoryFn = unsafe {
            let p = GetProcAddress(lib, c"CreateDXGIFactory1".as_ptr().cast())?;
            std::mem::transmute::<unsafe extern "system" fn() -> isize, CreateFactoryFn>(p)
        };
        let mut f = std::ptr::null_mut();
        // SAFETY: valid IID and out-pointer.
        let hr = unsafe { create(&IID_IDXGI_FACTORY1, &mut f) };
        (hr >= 0 && !f.is_null()).then(|| Self {
            factory: Com(f),
            module,
        })
    }

    /// Hardware adapters in DXGI order (software rasterizers skipped).
    pub fn adapters(&self) -> Vec<Adapter> {
        let mut out = Vec::new();
        for i in 0..16u32 {
            let mut a = std::ptr::null_mut();
            // SAFETY: IDXGIFactory1::EnumAdapters1 (slot 12).
            let hr = unsafe { self.factory.method::<EnumAdapters1Fn>(12)(self.factory.0, i, &mut a) };
            if hr == DXGI_ERROR_NOT_FOUND || hr < 0 || a.is_null() {
                break;
            }
            let com = Com(a);
            // SAFETY: POD out-struct of the documented layout.
            let mut d: AdapterDesc1 = unsafe { std::mem::zeroed() };
            // SAFETY: IDXGIAdapter1::GetDesc1 (slot 10).
            if unsafe { com.method::<GetDesc1Fn>(10)(com.0, &mut d) } < 0 || d.flags & DXGI_ADAPTER_FLAG_SOFTWARE != 0 {
                continue;
            }
            let mut a3 = std::ptr::null_mut();
            // SAFETY: IUnknown::QueryInterface (slot 0).
            let hr = unsafe { com.method::<QueryInterfaceFn>(0)(com.0, &IID_IDXGI_ADAPTER3, &mut a3) };
            let adapter3 = (hr >= 0 && !a3.is_null()).then_some(Com(a3));
            let mut adapter = Adapter {
                com,
                adapter3,
                _module: self.module.add_ref(),
                luid: (d.luid_low, d.luid_high),
                info: GpuInfo {
                    name: from_wide(&d.description),
                    vendor_id: d.vendor_id,
                    device_id: d.device_id,
                    driver_version: String::new(),
                    dedicated_vram_mb: (d.dedicated_video_memory / (1024 * 1024)) as u64,
                    shared_memory_mb: (d.shared_system_memory / (1024 * 1024)) as u64,
                },
            };
            adapter.info.driver_version = adapter
                .umd_version()
                .or_else(|| registry_driver_version(d.vendor_id, d.device_id))
                .unwrap_or_default();
            out.push(adapter);
        }
        out
    }
}

/// Driver version from the display class key (`DriverVersion` of the
/// subkey whose `MatchingDeviceId` names this vendor and device).
pub fn registry_driver_version(vendor: u32, device: u32) -> Option<String> {
    const CLASS: &str = r"SYSTEM\CurrentControlSet\Control\Class\{4d36e968-e325-11ce-bfc1-08002be10318}";
    let wanted = format!("ven_{vendor:04x}&dev_{device:04x}");
    let class = wide(CLASS);
    let mut key: HKEY = std::ptr::null_mut();
    // SAFETY: read-only open of a well-known key; closed below.
    if unsafe { RegOpenKeyExW(HKEY_LOCAL_MACHINE, class.as_ptr(), 0, KEY_READ, &mut key) } != ERROR_SUCCESS {
        return None;
    }
    let mut found = None;
    for i in 0..64u32 {
        let mut name = [0u16; 64];
        let mut len = name.len() as u32;
        // SAFETY: valid buffers.
        let rc = unsafe {
            RegEnumKeyExW(
                key,
                i,
                name.as_mut_ptr(),
                &mut len,
                std::ptr::null(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            )
        };
        if rc != ERROR_SUCCESS {
            break;
        }
        let sub = format!(r"{CLASS}\{}", from_wide(&name));
        let matches = hklm_string(&sub, "MatchingDeviceId")
            .is_some_and(|id| id.to_ascii_lowercase().contains(&wanted));
        if matches && let Some(v) = hklm_string(&sub, "DriverVersion") {
            found = Some(v);
            break;
        }
    }
    // SAFETY: opened above.
    unsafe { RegCloseKey(key) };
    found
}

/// Everything except the host executable's name.
pub fn collect(dxgi: Option<&Dxgi>, host_exe: &str) -> SystemInfo {
    let (os, os_build) = os_version();
    let mut gpus: Vec<GpuInfo> = Vec::new();
    let mut seen = Vec::new();
    for a in dxgi.map(Dxgi::adapters).unwrap_or_default() {
        if !seen.contains(&a.luid) {
            seen.push(a.luid);
            gpus.push(a.info.clone());
        }
    }
    SystemInfo {
        os,
        os_build,
        cpu: cpu_brand(),
        logical_cores: logical_cores(),
        ram_mb: ram_mb(),
        gpus,
        host_exe: host_exe.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_11_is_named_correctly() {
        assert_eq!(
            os_strings("Windows 10 Pro", "23H2", "22631", Some(4602)),
            ("Windows 11 Pro 23H2".into(), "22631.4602".into())
        );
        assert_eq!(
            os_strings("Windows 10 Pro", "22H2", "19045", Some(5737)),
            ("Windows 10 Pro 22H2".into(), "19045.5737".into())
        );
        assert_eq!(os_strings("Windows 10 Home", "", "", None), ("Windows 10 Home".into(), String::new()));
    }

    #[test]
    fn this_machine_reports_real_values() {
        let (os, build) = os_version();
        assert!(os.starts_with("Windows"), "{os}");
        assert!(build.split('.').next().unwrap().parse::<u32>().unwrap() >= 10_240, "{build}");
        let cpu = cpu_brand();
        assert!(cpu.len() > 4 && !cpu.contains('\0'), "{cpu:?}");
        assert!(logical_cores() >= 1);
        assert!(ram_mb() >= 1024);
        let dxgi = Dxgi::open().expect("dxgi.dll is part of every Windows 10+");
        let adapters = dxgi.adapters();
        for a in &adapters {
            assert!(!a.info.name.is_empty());
            assert!(a.info.vendor_id != 0);
            // a.b.c.d with four numeric parts when known.
            if !a.info.driver_version.is_empty() {
                assert_eq!(a.info.driver_version.split('.').filter(|p| p.parse::<u32>().is_ok()).count(), 4);
            }
            if let Some((local, shared)) = a.memory() {
                assert!(local.budget > 0 || shared.budget > 0);
            }
        }
        let info = collect(Some(&dxgi), "Port.exe");
        assert_eq!(info.gpus.len(), adapters.len());
        assert_eq!(info.host_exe, "Port.exe");
        eprintln!(
            "system: {} / {} / {} / {} cores / {} MB / {:?}",
            info.os,
            info.os_build,
            info.cpu,
            info.logical_cores,
            info.ram_mb,
            info.gpus.iter().map(|g| (&g.name, &g.driver_version, g.dedicated_vram_mb)).collect::<Vec<_>>()
        );
    }
}
