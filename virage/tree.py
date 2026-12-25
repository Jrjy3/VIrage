"""The game's process tree: the process the runner starts and every process it starts in
turn, directly or not, including a process that starts again in a new one.

Ports do not all render in the process the runner starts. A launcher may start the engine
as a child, and an engine may start itself again (a restart after a first start that
failed, or the title asking for a new game): the frames then come from a child or a
grandchild whose parent may already have ended. The runner loads virage.dll into the
process that runs the title (`record.Injector`) and leaves the whole tree out of the background
load it measures, so only other programs count as background.

The started process is put in a job object of the runner's own (no limits, nothing else
changes): every process it starts, and every process those start, is in that job from its
creation, however briefly its parent lived. The job's process list is the tree. Where
Windows refuses the job, the tree follows parent ids instead: a process joins when its
parent is a member and it was created after that parent and, if the parent has ended,
before the runner saw it gone, so a process id that Windows gave again to an unrelated
process never brings that process, or its children, in.

Only process ids are used: no process name is read, stored or logged.
"""

import ctypes
import threading
import time
from ctypes import wintypes

TH32CS_SNAPPROCESS = 0x2
TH32CS_SNAPMODULE = 0x8
INVALID_HANDLE_VALUE = ctypes.c_void_p(-1).value
PROCESS_TERMINATE = 0x0001
PROCESS_SET_QUOTA = 0x0100
JOB_OBJECT_BASIC_PROCESS_ID_LIST = 3
PROCESS_QUERY_LIMITED_INFORMATION = 0x1000
SYNCHRONIZE = 0x00100000
ERROR_BAD_LENGTH = 24


class _ProcessEntry(ctypes.Structure):
    _fields_ = [
        ("dwSize", wintypes.DWORD),
        ("cntUsage", wintypes.DWORD),
        ("th32ProcessID", wintypes.DWORD),
        ("th32DefaultHeapID", ctypes.c_size_t),
        ("th32ModuleID", wintypes.DWORD),
        ("cntThreads", wintypes.DWORD),
        ("th32ParentProcessID", wintypes.DWORD),
        ("pcPriClassBase", ctypes.c_long),
        ("dwFlags", wintypes.DWORD),
        # Part of the struct layout only: never read it (process names are private).
        ("szExeFile", ctypes.c_wchar * 260),
    ]


class _ModuleEntry(ctypes.Structure):
    _fields_ = [
        ("dwSize", wintypes.DWORD),
        ("th32ModuleID", wintypes.DWORD),
        ("th32ProcessID", wintypes.DWORD),
        ("GlblcntUsage", wintypes.DWORD),
        ("ProccntUsage", wintypes.DWORD),
        ("modBaseAddr", ctypes.c_void_p),
        ("modBaseSize", wintypes.DWORD),
        ("hModule", wintypes.HMODULE),
        ("szModule", ctypes.c_wchar * 256),
        ("szExePath", ctypes.c_wchar * 260),
    ]


def _kernel32():
    kernel32 = ctypes.WinDLL("kernel32", use_last_error=True)
    kernel32.CreateToolhelp32Snapshot.restype = wintypes.HANDLE
    kernel32.CreateToolhelp32Snapshot.argtypes = (wintypes.DWORD, wintypes.DWORD)
    kernel32.Process32FirstW.argtypes = (wintypes.HANDLE, ctypes.POINTER(_ProcessEntry))
    kernel32.Process32NextW.argtypes = (wintypes.HANDLE, ctypes.POINTER(_ProcessEntry))
    kernel32.Module32FirstW.argtypes = (wintypes.HANDLE, ctypes.POINTER(_ModuleEntry))
    kernel32.Module32NextW.argtypes = (wintypes.HANDLE, ctypes.POINTER(_ModuleEntry))
    kernel32.OpenProcess.restype = wintypes.HANDLE
    kernel32.OpenProcess.argtypes = (wintypes.DWORD, wintypes.BOOL, wintypes.DWORD)
    kernel32.GetProcessTimes.argtypes = (wintypes.HANDLE, *[ctypes.POINTER(wintypes.FILETIME)] * 4)
    kernel32.GetSystemTimeAsFileTime.argtypes = (ctypes.POINTER(wintypes.FILETIME),)
    kernel32.TerminateProcess.argtypes = (wintypes.HANDLE, wintypes.UINT)
    kernel32.WaitForSingleObject.argtypes = (wintypes.HANDLE, wintypes.DWORD)
    kernel32.CreateJobObjectW.restype = wintypes.HANDLE
    kernel32.CreateJobObjectW.argtypes = (ctypes.c_void_p, wintypes.LPCWSTR)
    kernel32.AssignProcessToJobObject.argtypes = (wintypes.HANDLE, wintypes.HANDLE)
    kernel32.QueryInformationJobObject.argtypes = (
        wintypes.HANDLE,
        ctypes.c_int,
        ctypes.c_void_p,
        wintypes.DWORD,
        ctypes.POINTER(wintypes.DWORD),
    )
    kernel32.CloseHandle.argtypes = (wintypes.HANDLE,)
    return kernel32


def _filetime(value):
    return (value.dwHighDateTime << 32) | value.dwLowDateTime


def processes():
    """(pid, parent pid) of every process now."""
    kernel32 = _kernel32()
    snapshot = kernel32.CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0)
    if not snapshot or snapshot == INVALID_HANDLE_VALUE:
        return []
    found = []
    try:
        entry = _ProcessEntry(dwSize=ctypes.sizeof(_ProcessEntry))
        more = kernel32.Process32FirstW(snapshot, ctypes.byref(entry))
        while more:
            found.append((entry.th32ProcessID, entry.th32ParentProcessID))
            more = kernel32.Process32NextW(snapshot, ctypes.byref(entry))
    finally:
        kernel32.CloseHandle(snapshot)
    return found


def creation_time(pid):
    """When process `pid` was created (FILETIME ticks), or None if it cannot be opened."""
    kernel32 = _kernel32()
    process = kernel32.OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, False, pid)
    if not process:
        return None
    try:
        times = [wintypes.FILETIME() for _ in range(4)]
        if not kernel32.GetProcessTimes(process, *(ctypes.byref(t) for t in times)):
            return None
        return _filetime(times[0]) or None
    finally:
        kernel32.CloseHandle(process)


def now_filetime():
    value = wintypes.FILETIME()
    _kernel32().GetSystemTimeAsFileTime(ctypes.byref(value))
    return _filetime(value)


def module_loaded(pid, name):
    """Whether process `pid` has a module called `name` (case ignored); None if unknown."""
    kernel32 = _kernel32()
    for _ in range(5):
        snapshot = kernel32.CreateToolhelp32Snapshot(TH32CS_SNAPMODULE, pid)
        if snapshot and snapshot != INVALID_HANDLE_VALUE:
            break
        # The module list can be in flux while the process loads DLLs: try again.
        if ctypes.get_last_error() != ERROR_BAD_LENGTH:
            return None
        time.sleep(0.005)
    else:
        return None
    try:
        entry = _ModuleEntry(dwSize=ctypes.sizeof(_ModuleEntry))
        more = kernel32.Module32FirstW(snapshot, ctypes.byref(entry))
        while more:
            if entry.szModule.lower() == name.lower():
                return True
            more = kernel32.Module32NextW(snapshot, ctypes.byref(entry))
        return False
    finally:
        kernel32.CloseHandle(snapshot)


def job_for(pid):
    """A job of our own holding process `pid` (and so all it starts), or None."""
    kernel32 = _kernel32()
    job = kernel32.CreateJobObjectW(None, None)
    if not job:
        return None
    if not add_to_job(job, pid):
        kernel32.CloseHandle(job)
        return None
    return job


def add_to_job(job, pid):
    """Puts process `pid` in `job`; False if Windows refuses."""
    kernel32 = _kernel32()
    process = kernel32.OpenProcess(PROCESS_SET_QUOTA | PROCESS_TERMINATE, False, pid)
    if not process:
        return False
    try:
        return bool(kernel32.AssignProcessToJobObject(job, process))
    finally:
        kernel32.CloseHandle(process)


def job_pids(job, room=4096):
    """The ids of the processes now in `job`."""
    kernel32 = _kernel32()

    class _List(ctypes.Structure):
        _fields_ = [
            ("assigned", wintypes.DWORD),
            ("listed", wintypes.DWORD),
            ("ids", ctypes.c_size_t * room),
        ]

    found = _List()
    if not kernel32.QueryInformationJobObject(
        job, JOB_OBJECT_BASIC_PROCESS_ID_LIST, ctypes.byref(found), ctypes.sizeof(found), None
    ):
        return set()
    return {int(found.ids[i]) for i in range(min(found.listed, room))}


class ProcessTree:
    """The started process and its descendants; safe to use from several threads."""

    def __init__(self, root_pid):
        # Right after the start: the process has rarely had time to start another.
        self.job = job_for(root_pid)
        self._lock = threading.Lock()
        self._started = time.monotonic()
        # pid -> member; an ended member stays (its id may still name it in counters).
        self.members = {
            root_pid: {
                "pid": root_pid,
                "parent": None,
                "created": creation_time(root_pid),
                "joined_s": 0.0,
                "gone": None,
            }
        }
        self.root = root_pid
        self.refresh()

    def _unchanged(self, in_job):
        """Whether the job holds just the live members: no look at every process then,
        as this runs several times a second while the game is measured."""
        live = {pid: m["created"] for pid, m in self.members.items() if m["gone"] is None}
        return in_job == set(live) and all(
            created is not None and creation_time(pid) == created for pid, created in live.items()
        )

    def refresh(self):
        """Takes in new descendants and notes ended members; returns the new members."""
        with self._lock:
            in_job = job_pids(self.job) if self.job else set()
            if self.job and self._unchanged(in_job):
                return []
            listed = processes()
            now = now_filetime()
            alive = {pid for pid, _ in listed}
            for member in self.members.values():
                if member["gone"] is not None:
                    continue
                pid = member["pid"]
                if pid not in alive or (
                    member["created"] is not None
                    and creation_time(pid) not in (None, member["created"])
                ):
                    member["gone"] = now
            joined = []
            changed = True
            # Several levels can appear between two looks: repeat until nothing joins.
            while changed:
                changed = False
                for pid, parent in listed:
                    if pid == parent or (parent not in self.members and pid not in in_job):
                        continue
                    known = self.members.get(pid)
                    if known is not None and known["gone"] is None:
                        continue
                    created = creation_time(pid)
                    if known is not None and created == known["created"]:
                        continue
                    if pid not in in_job:
                        father = self.members[parent]
                        if (
                            created is None
                            or father["created"] is None
                            or created < father["created"]
                            or (father["gone"] is not None and created > father["gone"])
                        ):
                            continue
                        if self.job:
                            # Started before its parent was in the job: what it starts from
                            # now on is in the job, however briefly it lives.
                            add_to_job(self.job, pid)
                    member = {
                        "pid": pid,
                        "parent": parent,
                        "created": created,
                        "joined_s": round(time.monotonic() - self._started, 3),
                        "gone": None,
                    }
                    self.members[pid] = member
                    joined.append(member)
                    changed = True
            return joined

    def pids(self):
        """Every process id the tree has had, ended members included."""
        with self._lock:
            return set(self.members)

    def live(self):
        with self._lock:
            return [dict(m) for m in self.members.values() if m["gone"] is None]

    def describe(self):
        """The members for run.json, in the order they joined."""
        with self._lock:
            return [
                {
                    "pid": m["pid"],
                    "parent": m["parent"],
                    "joined_s": m["joined_s"],
                    "ended": m["gone"] is not None,
                }
                for m in sorted(self.members.values(), key=lambda m: m["joined_s"])
            ]

    def terminate_rest(self, timeout_ms=10_000):
        """Ends every member still running (after the root has been ended) and waits for
        each to be gone; returns the ids it ended."""
        self.refresh()
        kernel32 = _kernel32()
        ended = []
        for member in self.live():
            if member["pid"] == self.root:
                continue
            process = kernel32.OpenProcess(
                PROCESS_TERMINATE | PROCESS_QUERY_LIMITED_INFORMATION | SYNCHRONIZE,
                False,
                member["pid"],
            )
            if not process:
                continue
            try:
                # Only the process that joined: its id may have been given to another since.
                if creation_time(member["pid"]) != member["created"]:
                    continue
                if kernel32.TerminateProcess(process, 1):
                    ended.append(member["pid"])
                # Also when it was already ending (a job closing with the root, say).
                kernel32.WaitForSingleObject(process, timeout_ms)
            finally:
                kernel32.CloseHandle(process)
        self.refresh()
        return ended
