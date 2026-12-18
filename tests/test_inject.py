"""Thread inspection used to find the title's code in a port's process."""

import ctypes
import sys
import threading
import time

import pytest

from virage import inject

pytestmark = pytest.mark.skipif(sys.platform != "win32", reason="Windows thread inspection")


def test_a_running_threads_instruction_pointer_is_read():
    """The thread waits inside Windows (Sleep through ctypes releases the GIL), so
    suspending it never stops a thread that holds the interpreter's lock."""
    kernel32 = ctypes.WinDLL("kernel32", use_last_error=True)
    kernel32.OpenThread.restype = ctypes.c_void_p
    kernel32.CloseHandle.argtypes = (ctypes.c_void_p,)
    kernel32.SuspendThread.restype = ctypes.c_uint32
    kernel32.SuspendThread.argtypes = (ctypes.c_void_p,)
    kernel32.ResumeThread.argtypes = (ctypes.c_void_p,)
    kernel32.GetThreadContext.argtypes = (ctypes.c_void_p, ctypes.c_void_p)
    started = threading.Event()
    ids = []

    def wait_in_windows():
        ids.append(kernel32.GetCurrentThreadId())
        started.set()
        kernel32.Sleep(2000)

    worker = threading.Thread(target=wait_in_windows, daemon=True)
    worker.start()
    started.wait(5)
    time.sleep(0.2)
    rip = inject._thread_rip(kernel32, ids[0])
    worker.join(5)
    assert rip and rip > 0x10000


def test_a_missing_thread_has_no_instruction_pointer():
    kernel32 = ctypes.WinDLL("kernel32", use_last_error=True)
    kernel32.OpenThread.restype = ctypes.c_void_p
    assert inject._thread_rip(kernel32, 0) is None
