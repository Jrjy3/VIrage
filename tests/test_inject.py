"""Thread inspection used to find the title's code in a port's process."""

import ctypes
import threading

from virage import inject


def test_a_running_threads_instruction_pointer_is_read():
    kernel32 = ctypes.WinDLL("kernel32", use_last_error=True)
    kernel32.OpenThread.restype = ctypes.c_void_p
    kernel32.CloseHandle.argtypes = (ctypes.c_void_p,)
    kernel32.SuspendThread.restype = ctypes.c_uint32
    kernel32.GetThreadContext.argtypes = (ctypes.c_void_p, ctypes.c_void_p)
    stop = threading.Event()
    started = threading.Event()
    ids = []

    def spin():
        ids.append(kernel32.GetCurrentThreadId())
        started.set()
        while not stop.is_set():
            pass

    worker = threading.Thread(target=spin, daemon=True)
    worker.start()
    started.wait(5)
    try:
        rip = inject._thread_rip(kernel32, ids[0])
    finally:
        stop.set()
        worker.join(5)
    assert rip and rip > 0x10000


def test_a_missing_thread_has_no_instruction_pointer():
    kernel32 = ctypes.WinDLL("kernel32", use_last_error=True)
    kernel32.OpenThread.restype = ctypes.c_void_p
    assert inject._thread_rip(kernel32, 0) is None
