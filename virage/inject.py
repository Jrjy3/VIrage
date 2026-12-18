"""Load a DLL into a running process: --inject puts virage.dll into the port this way, so
the port needs no DLL list of its own.

The usual Windows way: write the DLL's path into the process, then start a thread there at
LoadLibraryW. kernel32 sits at the same address in every process of a boot, so the address
found here is valid there. The idea of loading the benchmark into an unpatched port comes
from BenchFlight (https://github.com/fixafail/BenchFlight); none of its code is used.
"""

import ctypes
from ctypes import wintypes

PROCESS_ACCESS = (
    0x0002 | 0x0008 | 0x0010 | 0x0020 | 0x0400
)  # create thread, VM op/read/write, query
MEM_COMMIT_RESERVE = 0x1000 | 0x2000
MEM_RELEASE = 0x8000
PAGE_READWRITE = 0x04
WAIT_OBJECT_0 = 0


def _kernel32():
    kernel32 = ctypes.WinDLL("kernel32", use_last_error=True)
    kernel32.OpenProcess.restype = wintypes.HANDLE
    kernel32.OpenProcess.argtypes = (wintypes.DWORD, wintypes.BOOL, wintypes.DWORD)
    kernel32.VirtualAllocEx.restype = ctypes.c_void_p
    kernel32.VirtualAllocEx.argtypes = (
        wintypes.HANDLE,
        ctypes.c_void_p,
        ctypes.c_size_t,
        wintypes.DWORD,
        wintypes.DWORD,
    )
    kernel32.VirtualFreeEx.argtypes = (
        wintypes.HANDLE,
        ctypes.c_void_p,
        ctypes.c_size_t,
        wintypes.DWORD,
    )
    kernel32.WriteProcessMemory.argtypes = (
        wintypes.HANDLE,
        ctypes.c_void_p,
        ctypes.c_void_p,
        ctypes.c_size_t,
        ctypes.POINTER(ctypes.c_size_t),
    )
    kernel32.GetModuleHandleW.restype = wintypes.HMODULE
    kernel32.GetProcAddress.restype = ctypes.c_void_p
    kernel32.GetProcAddress.argtypes = (wintypes.HMODULE, ctypes.c_char_p)
    kernel32.CreateRemoteThread.restype = wintypes.HANDLE
    kernel32.CreateRemoteThread.argtypes = (
        wintypes.HANDLE,
        ctypes.c_void_p,
        ctypes.c_size_t,
        ctypes.c_void_p,
        ctypes.c_void_p,
        wintypes.DWORD,
        ctypes.c_void_p,
    )
    kernel32.GetExitCodeThread.argtypes = (wintypes.HANDLE, ctypes.POINTER(wintypes.DWORD))
    kernel32.CloseHandle.argtypes = (wintypes.HANDLE,)
    return kernel32


def inject(pid: int, dll: str, timeout_ms: int = 10_000) -> None:
    """Loads `dll` (an absolute path) into process `pid`; raises OSError if it cannot."""
    kernel32 = _kernel32()

    def fail(what):
        raise OSError(f"Cannot load {dll} into PID {pid}: {what} (error {ctypes.get_last_error()})")

    process = kernel32.OpenProcess(PROCESS_ACCESS, False, pid)
    if not process:
        fail("OpenProcess")
    try:
        data = (dll + "\0").encode("utf-16-le")
        remote = kernel32.VirtualAllocEx(
            process, None, len(data), MEM_COMMIT_RESERVE, PAGE_READWRITE
        )
        if not remote:
            fail("VirtualAllocEx")
        try:
            written = ctypes.c_size_t()
            if not kernel32.WriteProcessMemory(
                process, remote, data, len(data), ctypes.byref(written)
            ):
                fail("WriteProcessMemory")
            load = kernel32.GetProcAddress(
                kernel32.GetModuleHandleW("kernel32.dll"), b"LoadLibraryW"
            )
            thread = kernel32.CreateRemoteThread(process, None, 0, load, remote, 0, None)
            if not thread:
                fail("CreateRemoteThread")
            try:
                if kernel32.WaitForSingleObject(thread, timeout_ms) != WAIT_OBJECT_0:
                    fail("LoadLibraryW did not return")
                module = wintypes.DWORD()
                kernel32.GetExitCodeThread(thread, ctypes.byref(module))
                # The low 32 bits of the module handle: 0 means LoadLibraryW failed.
                if not module.value:
                    fail("LoadLibraryW returned no module")
            finally:
                kernel32.CloseHandle(thread)
        finally:
            kernel32.VirtualFreeEx(process, remote, 0, MEM_RELEASE)
    finally:
        kernel32.CloseHandle(process)


def pe_identity(data: bytes):
    """(TimeDateStamp, SizeOfImage) of a PE header, or None."""
    if len(data) < 0x40:
        return None
    pe = int.from_bytes(data[0x3C:0x40], "little")
    if data[pe : pe + 4] != b"PE\0\0" or len(data) < pe + 0x18 + 0x3C:
        return None
    stamp = int.from_bytes(data[pe + 8 : pe + 12], "little")
    size = int.from_bytes(data[pe + 0x18 + 0x38 : pe + 0x18 + 0x3C], "little")
    return stamp, size


class _ThreadEntry(ctypes.Structure):
    _fields_ = [
        ("dwSize", wintypes.DWORD),
        ("cntUsage", wintypes.DWORD),
        ("th32ThreadID", wintypes.DWORD),
        ("th32OwnerProcessID", wintypes.DWORD),
        ("tpBasePri", ctypes.c_long),
        ("tpDeltaPri", ctypes.c_long),
        ("dwFlags", wintypes.DWORD),
    ]


class _Region(ctypes.Structure):
    _fields_ = [
        ("BaseAddress", ctypes.c_void_p),
        ("AllocationBase", ctypes.c_void_p),
        ("AllocationProtect", wintypes.DWORD),
        ("PartitionId", wintypes.WORD),
        ("RegionSize", ctypes.c_size_t),
        ("State", wintypes.DWORD),
        ("Protect", wintypes.DWORD),
        ("Type", wintypes.DWORD),
    ]


# CONTEXT for x64: 1232 bytes, 16-byte aligned; Rip at 0xF8. CONTEXT_CONTROL_AMD64.
_CONTEXT_SIZE = 1232
_CONTEXT_FLAGS_OFFSET = 0x30
_CONTEXT_RIP_OFFSET = 0xF8
_CONTEXT_CONTROL = 0x100001


def _thread_rip(kernel32, thread_id):
    """Where a thread executes right now: suspended only for the context read."""
    thread = kernel32.OpenThread(0x0002 | 0x0008, False, thread_id)  # suspend, get context
    if not thread:
        return None
    try:
        raw = ctypes.create_string_buffer(_CONTEXT_SIZE + 16)
        address = (ctypes.addressof(raw) + 15) & ~15
        ctypes.c_uint32.from_address(address + _CONTEXT_FLAGS_OFFSET).value = _CONTEXT_CONTROL
        if kernel32.SuspendThread(thread) == 0xFFFFFFFF:
            return None
        try:
            if not kernel32.GetThreadContext(thread, ctypes.c_void_p(address)):
                return None
        finally:
            kernel32.ResumeThread(thread)
        return ctypes.c_uint64.from_address(address + _CONTEXT_RIP_OFFSET).value or None
    finally:
        kernel32.CloseHandle(thread)


def title_code_running(pid: int, identity) -> bool:
    """True once a thread of `pid` runs inside the title's image (its PE identity).

    A port that loads virage.dll from its DLL list and calls victory_on_title_mapped does
    so before the title's code runs, so this is when the runner knows the port will not.
    A thread counts when it started in the image, or, for ports that run the title on
    threads of their own (VODKA and other LARP-style loaders), when it executes there now.
    """
    kernel32 = ctypes.WinDLL("kernel32", use_last_error=True)
    ntdll = ctypes.WinDLL("ntdll")
    kernel32.CreateToolhelp32Snapshot.restype = wintypes.HANDLE
    kernel32.OpenThread.restype = wintypes.HANDLE
    kernel32.OpenProcess.restype = wintypes.HANDLE
    kernel32.VirtualQueryEx.argtypes = (
        wintypes.HANDLE,
        ctypes.c_void_p,
        ctypes.POINTER(_Region),
        ctypes.c_size_t,
    )
    kernel32.ReadProcessMemory.argtypes = (
        wintypes.HANDLE,
        ctypes.c_void_p,
        ctypes.c_void_p,
        ctypes.c_size_t,
        ctypes.POINTER(ctypes.c_size_t),
    )
    kernel32.CloseHandle.argtypes = (wintypes.HANDLE,)
    kernel32.SuspendThread.restype = wintypes.DWORD
    kernel32.SuspendThread.argtypes = (wintypes.HANDLE,)
    kernel32.ResumeThread.argtypes = (wintypes.HANDLE,)
    kernel32.GetThreadContext.argtypes = (wintypes.HANDLE, ctypes.c_void_p)
    ntdll.NtQueryInformationThread.argtypes = (
        wintypes.HANDLE,
        ctypes.c_int,
        ctypes.c_void_p,
        wintypes.ULONG,
        ctypes.c_void_p,
    )
    process = kernel32.OpenProcess(0x0400 | 0x0010, False, pid)  # query, VM read
    if not process:
        return False
    snapshot = kernel32.CreateToolhelp32Snapshot(0x4, 0)  # TH32CS_SNAPTHREAD
    seen = set()

    def in_title(address):
        """Whether `address` lies in an image whose PE identity is the title's."""
        region = _Region()
        if not (
            address
            and kernel32.VirtualQueryEx(
                process, address, ctypes.byref(region), ctypes.sizeof(region)
            )
            and region.AllocationBase
            and region.AllocationBase not in seen
        ):
            return False
        seen.add(region.AllocationBase)
        page = ctypes.create_string_buffer(0x1000)
        got = ctypes.c_size_t()
        return bool(
            kernel32.ReadProcessMemory(
                process, region.AllocationBase, page, 0x1000, ctypes.byref(got)
            )
            and pe_identity(page.raw[: got.value]) == identity
        )

    try:
        threads = []
        entry = _ThreadEntry(dwSize=ctypes.sizeof(_ThreadEntry))
        more = kernel32.Thread32First(snapshot, ctypes.byref(entry))
        while more:
            if entry.th32OwnerProcessID == pid:
                threads.append(entry.th32ThreadID)
            more = kernel32.Thread32Next(snapshot, ctypes.byref(entry))
        for thread_id in threads:
            thread = kernel32.OpenThread(0x0040, False, thread_id)  # query information
            if thread:
                start = ctypes.c_void_p()
                status = ntdll.NtQueryInformationThread(
                    thread, 9, ctypes.byref(start), ctypes.sizeof(start), None
                )
                kernel32.CloseHandle(thread)
                if status >= 0 and in_title(start.value):
                    return True
        # No thread started in the title: is one running in it right now?
        seen.clear()
        return any(in_title(_thread_rip(kernel32, thread_id)) for thread_id in threads)
    finally:
        kernel32.CloseHandle(snapshot)
        kernel32.CloseHandle(process)


class _ProcessEntry(ctypes.Structure):
    _fields_ = [
        ("dwSize", wintypes.DWORD),
        ("cntUsage", wintypes.DWORD),
        ("th32ProcessID", wintypes.DWORD),
        ("th32DefaultHeapID", ctypes.c_void_p),
        ("th32ModuleID", wintypes.DWORD),
        ("cntThreads", wintypes.DWORD),
        ("th32ParentProcessID", wintypes.DWORD),
        ("pcPriClassBase", ctypes.c_long),
        ("dwFlags", wintypes.DWORD),
        # Part of the struct layout only: never read, store or log it (process names
        # are private); the runner uses PIDs and parent PIDs alone.
        ("szExeFile", ctypes.c_wchar * 260),
    ]


def process_tree(pid: int) -> list[int]:
    """`pid` and every process it started, children first in no set order (Toolhelp).

    XEL runs the title in a child host process of the one the runner starts, and prepares
    shaders in more children: all of them are the port.
    """
    kernel32 = ctypes.WinDLL("kernel32", use_last_error=True)
    kernel32.CreateToolhelp32Snapshot.restype = wintypes.HANDLE
    kernel32.CloseHandle.argtypes = (wintypes.HANDLE,)
    snapshot = kernel32.CreateToolhelp32Snapshot(0x2, 0)  # TH32CS_SNAPPROCESS
    if snapshot in (None, wintypes.HANDLE(-1).value):
        return [pid]
    parents = {}
    try:
        entry = _ProcessEntry(dwSize=ctypes.sizeof(_ProcessEntry))
        more = kernel32.Process32FirstW(snapshot, ctypes.byref(entry))
        while more:
            parents[entry.th32ProcessID] = entry.th32ParentProcessID
            more = kernel32.Process32NextW(snapshot, ctypes.byref(entry))
    finally:
        kernel32.CloseHandle(snapshot)
    tree = [pid]
    for parent in tree:
        tree += [child for child, of in parents.items() if of == parent and child not in tree]
    return tree


def process_alive(pid: int) -> bool:
    kernel32 = ctypes.WinDLL("kernel32", use_last_error=True)
    kernel32.OpenProcess.restype = wintypes.HANDLE
    kernel32.CloseHandle.argtypes = (wintypes.HANDLE,)
    process = kernel32.OpenProcess(0x1000, False, pid)  # PROCESS_QUERY_LIMITED_INFORMATION
    if not process:
        return False
    try:
        code = wintypes.DWORD()
        return bool(kernel32.GetExitCodeProcess(process, ctypes.byref(code))) and code.value == 259
    finally:
        kernel32.CloseHandle(process)


def kill_process(pid: int) -> bool:
    kernel32 = ctypes.WinDLL("kernel32", use_last_error=True)
    kernel32.OpenProcess.restype = wintypes.HANDLE
    kernel32.CloseHandle.argtypes = (wintypes.HANDLE,)
    process = kernel32.OpenProcess(0x0001, False, pid)  # PROCESS_TERMINATE
    if not process:
        return False
    try:
        return bool(kernel32.TerminateProcess(process, 1))
    finally:
        kernel32.CloseHandle(process)
