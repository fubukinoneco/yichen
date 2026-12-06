"""Process-local isolation for short-lived native parsing and inference workers."""

import ctypes
import os
from typing import Any


_WINDOWS_NATIVE_ERROR_MODE = 0x0001 | 0x0002 | 0x8000
_WINDOWS_JOB_HANDLE: Any = None


def _suppress_windows_native_error_dialogs() -> bool:
    """Keep an isolated native crash from opening a desktop dialog."""

    if os.name != "nt":
        return True
    try:
        from ctypes import wintypes

        kernel32 = ctypes.WinDLL("kernel32", use_last_error=True)
        kernel32.GetErrorMode.argtypes = []
        kernel32.GetErrorMode.restype = wintypes.UINT
        kernel32.SetErrorMode.argtypes = [wintypes.UINT]
        kernel32.SetErrorMode.restype = wintypes.UINT
        current = int(kernel32.GetErrorMode())
        kernel32.SetErrorMode(current | _WINDOWS_NATIVE_ERROR_MODE)
        return (int(kernel32.GetErrorMode()) & _WINDOWS_NATIVE_ERROR_MODE) == (
            _WINDOWS_NATIVE_ERROR_MODE
        )
    except Exception:
        return False


def _apply_unix_memory_limit(max_rss_bytes: int) -> bool:
    try:
        import resource

        soft, hard = resource.getrlimit(resource.RLIMIT_AS)
        desired = max_rss_bytes if hard < 0 else min(max_rss_bytes, hard)
        resource.setrlimit(resource.RLIMIT_AS, (desired, desired))
        return True
    except Exception:
        return False


def _apply_windows_memory_limit(max_rss_bytes: int) -> bool:
    # A worker-owned Job Object keeps the limit in the OS even while native
    # libraries execute. The handle is retained globally for process lifetime.
    global _WINDOWS_JOB_HANDLE
    try:
        from ctypes import wintypes

        kernel32 = ctypes.WinDLL("kernel32", use_last_error=True)

        class IO_COUNTERS(ctypes.Structure):
            _fields_ = [
                ("ReadOperationCount", ctypes.c_ulonglong),
                ("WriteOperationCount", ctypes.c_ulonglong),
                ("OtherOperationCount", ctypes.c_ulonglong),
                ("ReadTransferCount", ctypes.c_ulonglong),
                ("WriteTransferCount", ctypes.c_ulonglong),
                ("OtherTransferCount", ctypes.c_ulonglong),
            ]

        class BASIC_LIMIT_INFORMATION(ctypes.Structure):
            _fields_ = [
                ("PerProcessUserTimeLimit", ctypes.c_longlong),
                ("PerJobUserTimeLimit", ctypes.c_longlong),
                ("LimitFlags", wintypes.DWORD),
                ("MinimumWorkingSetSize", ctypes.c_size_t),
                ("MaximumWorkingSetSize", ctypes.c_size_t),
                ("ActiveProcessLimit", wintypes.DWORD),
                ("Affinity", ctypes.c_size_t),
                ("PriorityClass", wintypes.DWORD),
                ("SchedulingClass", wintypes.DWORD),
            ]

        class EXTENDED_LIMIT_INFORMATION(ctypes.Structure):
            _fields_ = [
                ("BasicLimitInformation", BASIC_LIMIT_INFORMATION),
                ("IoInfo", IO_COUNTERS),
                ("ProcessMemoryLimit", ctypes.c_size_t),
                ("JobMemoryLimit", ctypes.c_size_t),
                ("PeakProcessMemoryUsed", ctypes.c_size_t),
                ("PeakJobMemoryUsed", ctypes.c_size_t),
            ]

        JOB_OBJECT_LIMIT_PROCESS_MEMORY = 0x00000100
        JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE = 0x00002000
        JOB_OBJECT_EXTENDED_LIMIT_INFORMATION = 9
        kernel32.CreateJobObjectW.argtypes = [ctypes.c_void_p, wintypes.LPCWSTR]
        kernel32.CreateJobObjectW.restype = wintypes.HANDLE
        kernel32.SetInformationJobObject.argtypes = [
            wintypes.HANDLE,
            ctypes.c_int,
            ctypes.c_void_p,
            wintypes.DWORD,
        ]
        kernel32.SetInformationJobObject.restype = wintypes.BOOL
        kernel32.GetCurrentProcess.restype = wintypes.HANDLE
        kernel32.AssignProcessToJobObject.argtypes = [wintypes.HANDLE, wintypes.HANDLE]
        kernel32.AssignProcessToJobObject.restype = wintypes.BOOL
        kernel32.CloseHandle.argtypes = [wintypes.HANDLE]
        job = kernel32.CreateJobObjectW(None, None)
        if not job:
            return False
        info = EXTENDED_LIMIT_INFORMATION()
        info.BasicLimitInformation.LimitFlags = (
            JOB_OBJECT_LIMIT_PROCESS_MEMORY | JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE
        )
        info.ProcessMemoryLimit = max_rss_bytes
        if not kernel32.SetInformationJobObject(
            job,
            JOB_OBJECT_EXTENDED_LIMIT_INFORMATION,
            ctypes.byref(info),
            ctypes.sizeof(info),
        ):
            kernel32.CloseHandle(job)
            return False
        if not kernel32.AssignProcessToJobObject(job, kernel32.GetCurrentProcess()):
            kernel32.CloseHandle(job)
            return False
        _WINDOWS_JOB_HANDLE = job
        return True
    except Exception:
        return False


def _apply_memory_limit(max_rss_bytes: int) -> bool:
    if os.name == "nt":
        return _apply_windows_memory_limit(max_rss_bytes)
    return _apply_unix_memory_limit(max_rss_bytes)
