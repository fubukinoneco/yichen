"""Keep a Windows sidecar's private protocol pipes out of child startup."""

from contextlib import ExitStack, contextmanager
import os


@contextmanager
def isolated_child_stdio():
    if os.name != "nt":
        yield
        return

    import ctypes
    from ctypes import wintypes
    import msvcrt

    api = ctypes.WinDLL("kernel32", use_last_error=True)
    get_std, set_std = api.GetStdHandle, api.SetStdHandle
    get_std.argtypes, get_std.restype = (wintypes.DWORD,), wintypes.HANDLE
    set_std.argtypes, set_std.restype = (wintypes.DWORD, wintypes.HANDLE), wintypes.BOOL
    stdin, stdout = wintypes.DWORD(-10), wintypes.DWORD(-11)

    def install(slot, handle):
        if not set_std(slot, handle):
            raise ctypes.WinError(ctypes.get_last_error())

    # Python's already-open streams still serve the host. A spawned child
    # must not initialize its own stdio against the parent's pending pipe read.
    with ExitStack() as stack:
        for slot, mode in ((stdin, "rb"), (stdout, "wb")):
            original = get_std(slot)
            stream = stack.enter_context(open(os.devnull, mode, buffering=0))
            install(slot, msvcrt.get_osfhandle(stream.fileno()))
            stack.callback(install, slot, original)
        yield
