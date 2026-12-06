"""One-shot, process-local admission, shared only with the native supervisor."""
from contextlib import contextmanager, ExitStack
import ctypes as c
import os
from threading import Event, Thread
from time import monotonic
from uuid import uuid4


@contextmanager
def publication_barrier(hold, *, already_held=False):
    if os.name != "nt":
        raise ValueError("Project Skill publication requires Windows")
    k = c.WinDLL("kernel32", use_last_error=True)
    ptr, u32 = c.c_void_p, c.c_uint32
    for name, args, result in (
        ("CreateFileMappingW", [ptr, ptr, u32, u32, u32, c.c_wchar_p], ptr),
        ("MapViewOfFile", [ptr, u32, u32, u32, c.c_size_t], ptr),
        ("UnmapViewOfFile", [ptr], c.c_int), ("CloseHandle", [ptr], c.c_int),
        ("CreateMutexW", [ptr, c.c_int, c.c_wchar_p], ptr), ("ReleaseMutex", [ptr], c.c_int),
        ("WaitForSingleObject", [ptr, u32], u32), ("GetTickCount64", [], c.c_uint64),
    ):
        fn = getattr(k, name)
        fn.argtypes, fn.restype = args, result
    with ExitStack() as stack:
        nonce = uuid4()
        mapping = k.CreateFileMappingW(ptr(-1), None, 4, 0, 32, None)
        if not mapping:
            raise c.WinError(c.get_last_error())
        stack.callback(k.CloseHandle, mapping)
        addr = k.MapViewOfFile(mapping, 6, 0, 0, 32)
        if not addr:
            raise c.WinError(c.get_last_error())
        stack.callback(k.UnmapViewOfFile, addr)
        c.memmove(addr, nonce.bytes, 16)
        c.set_last_error(0)
        order = k.CreateMutexW(None, 0, "Local\\Yichen.ProjectCreate." + nonce.hex)
        if not order:
            raise c.WinError(c.get_last_error())
        collision = c.get_last_error() == 183
        stack.callback(k.CloseHandle, order)
        if collision:
            raise ValueError("Project Skill rendezvous unavailable")
        state = c.c_int32.from_address(addr + 16)
        stop = Event()
        @contextmanager
        def ordered():
            # A missing reply cannot release authority while the native local
            # rename is in flight. A crashed native thread abandons the mutex.
            if k.WaitForSingleObject(order, 0xffffffff) not in (0, 128):
                raise OSError("Project Skill drain failed")
            try:
                yield
            finally:
                k.ReleaseMutex(order)
        def revoke():
            with ordered():
                state.value = -1
        def ready(seconds):
            with ordered():
                if state.value != 1:
                    return False
                c.c_uint64.from_address(addr + 24).value = k.GetTickCount64() + max(0, int(1000 * min(1.2, seconds)))
                state.value = 2
                return True
        def run():
            deadline = monotonic() + 3.5
            try:
                while monotonic() < deadline and not stop.wait(0.008):
                    with ordered():
                        asked = state.value == 1
                    if asked:
                        with hold() as seconds:
                            try:
                                if ready(seconds):
                                    stop.wait(min(1.2, seconds))
                            finally:
                                revoke()
                        return
            finally:
                revoke()
        packet = {"nonce":nonce.hex, "mapping":mapping}
        if already_held:
            with ordered():
                state.value = 1
            ready(1.2)
            try:
                yield packet
            finally:
                revoke()
        else:
            worker = Thread(target=run, daemon=True, name="project-create-admission")
            worker.start()
            try:
                yield packet
            finally:
                stop.set()
                worker.join()
