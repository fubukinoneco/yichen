"""Observe only the process tree of an approved installation-root cold launch."""
from __future__ import annotations

from contextlib import contextmanager, ExitStack
import ctypes
from ctypes import wintypes
import os
from pathlib import PureWindowsPath
import signal
import subprocess
import time

from release_provenance import canonical, need


ROOT_LAUNCH = "release.rolling_upgrade_root_launch_unproved"
NATIVE_READY = "release.rolling_upgrade_native_owner_unproved"
ROOT_MODE = "cold_root"


def same_path(value, expected):
    return (isinstance(value, str) and PureWindowsPath(value.removeprefix("\\\\?\\"))
            == PureWindowsPath(str(expected).removeprefix("\\\\?\\")))


def _positive(value):
    return type(value) is int and value > 0


def _pid(value):
    return _positive(value) and value <= 0xffffffff


def _zero(value):
    return type(value) is int and value == 0


def verify_root_launch(write, reopened, *, installation, desktop_image, roots, root_pin, root_manifest_sha256,
                       activation_sha256, setup_exit, setup_exit_sha256, owner_digest, prior_pid,
                       exit_binding="setup_exit_sha256"):
    """Cross-check the supervised receipts against original, independently bound inputs."""
    install = PureWindowsPath(installation)
    need(_pid(prior_pid) and _pid(setup_exit.get("pid")) and prior_pid != setup_exit["pid"]
         and _zero(setup_exit.get("exit_code")) and _positive(setup_exit.get("exited_ns")), ROOT_LAUNCH)
    seen = {prior_pid, setup_exit["pid"]}
    not_before = setup_exit["exited_ns"]
    for row in (write, reopened):
        need(isinstance(row, dict) and type(row.get("schema_version")) is int and row["schema_version"] == 2
             and same_path(row.get("installation"), install) and same_path(row.get("image"), desktop_image)
             and _pid(row.get("pid")) and row["pid"] not in seen and _zero(row.get("exit_code")), ROOT_LAUNCH)
        proof = row.get("root_launch")
        need(exit_binding in {"setup_exit_sha256", "handoff_sha256"}
             and isinstance(proof, dict) and set(proof) == {"mode", exit_binding, "activation_sha256", "roots",
             "root_image_pin", "root_manifest_sha256", "parent", "child_parent_pid", "bound_ns", "ready",
             "job_drained_ns"} and proof["mode"] == ROOT_MODE and proof[exit_binding] == setup_exit_sha256
             and proof["activation_sha256"] == activation_sha256 and canonical(proof["roots"]) == canonical(roots)
             and canonical(proof["root_image_pin"]) == canonical(root_pin)
             and proof["root_manifest_sha256"] == root_manifest_sha256, ROOT_LAUNCH)
        parent = proof["parent"]
        need(isinstance(parent, dict) and set(parent) == {"pid", "image", "started_ns", "exited_ns", "exit_code"}
             and _pid(parent["pid"]) and parent["pid"] not in seen and parent["pid"] != row["pid"]
             and _pid(proof["child_parent_pid"]) and proof["child_parent_pid"] == parent["pid"]
             and same_path(parent["image"], install / "yichen.exe") and _zero(parent["exit_code"]), ROOT_LAUNCH)
        ready = proof["ready"]
        verify_ready(ready, pid=row["pid"], data_root=install / "data", owner_digest=owner_digest)
        times = [parent.get("started_ns"), row.get("started_ns"), parent.get("exited_ns"), proof["bound_ns"],
                 ready["observed_ns"], row.get("exited_ns"), proof["job_drained_ns"]]
        need(all(_positive(ns) for ns in times) and not_before <= times[0] and times == sorted(times)
             and times[1] < times[5] and times[0] < times[2] and times[4] < times[5], ROOT_LAUNCH)
        seen.update((row["pid"], parent["pid"]))
        not_before = proof["job_drained_ns"]


def verify_ready(ready, *, pid, data_root, owner_digest):
    need(isinstance(ready, dict) and set(ready) == {"pid", "data_root", "identity_digest", "phase", "worker_mode",
         "identity_epoch", "worker_generation", "observed_ns"} and _pid(ready["pid"]) and ready["pid"] == pid
         and same_path(ready["data_root"], data_root) and ready["identity_digest"] == owner_digest
         and ready["phase"] == "normal_ready" and ready["worker_mode"] == "normal"
         and _positive(ready["identity_epoch"]) and _positive(ready["worker_generation"]), NATIVE_READY)


def project_ready(status, runtime, pid, data, person, owner_digest, observed_ns):
    # Do not copy a full bridge response (or the person identifier) to evidence.
    need(isinstance(status, dict) and type(status.get("schema_version")) is int and status["schema_version"] == 1
         and _pid(status.get("pid")) and status["pid"] == pid and same_path(status.get("data_root"), data)
         and isinstance(runtime, dict) and runtime.get("person_id") == person
         and runtime.get("phase") == "normal_ready" and runtime.get("worker_mode") == "normal"
         and _positive(runtime.get("identity_epoch")) and _positive(runtime.get("worker_generation"))
         and _positive(observed_ns), NATIVE_READY)
    return {"pid": pid, "data_root": str(data), "identity_digest": owner_digest, "observed_ns": observed_ns,
            **{key: runtime[key] for key in ("phase", "worker_mode", "identity_epoch", "worker_generation")}}


def filetime_ns(ticks):
    return (ticks - 116444736000000000) * 100


class _StartupInfo(ctypes.Structure):
    _fields_ = [("cb", wintypes.DWORD), ("reserved", wintypes.LPWSTR), ("desktop", wintypes.LPWSTR),
                ("title", wintypes.LPWSTR), ("x", wintypes.DWORD), ("y", wintypes.DWORD), ("cx", wintypes.DWORD),
                ("cy", wintypes.DWORD), ("x_chars", wintypes.DWORD), ("y_chars", wintypes.DWORD),
                ("fill", wintypes.DWORD), ("flags", wintypes.DWORD), ("show", wintypes.WORD),
                ("reserved_size", wintypes.WORD), ("reserved_bytes", wintypes.LPVOID),
                ("stdin", wintypes.HANDLE), ("stdout", wintypes.HANDLE), ("stderr", wintypes.HANDLE)]


class _StartupInfoEx(ctypes.Structure):
    _fields_ = [("basic", _StartupInfo), ("attributes", wintypes.LPVOID)]


class _ProcessInfo(ctypes.Structure):
    _fields_ = [("process", wintypes.HANDLE), ("thread", wintypes.HANDLE), ("pid", wintypes.DWORD),
                ("thread_id", wintypes.DWORD)]


class _ProcessBasic(ctypes.Structure):
    _fields_ = [("status", wintypes.LONG), ("peb", wintypes.LPVOID), ("affinity", ctypes.c_size_t),
                ("priority", wintypes.LONG), ("pid", ctypes.c_size_t), ("parent_pid", ctypes.c_size_t)]


class _JobPids(ctypes.Structure):
    _fields_ = [("assigned", wintypes.DWORD), ("listed", wintypes.DWORD), ("pids", ctypes.c_size_t * 256)]


def _bind(dll, name, result, *arguments):
    function = getattr(dll, name)
    function.argtypes = arguments
    function.restype = result
    return function


class _ProcessAPI:
    def __init__(self):
        api = ctypes.WinDLL("kernel32", use_last_error=True)
        handle, dword, boolean, ptr = wintypes.HANDLE, wintypes.DWORD, wintypes.BOOL, wintypes.LPVOID
        wide, wide_in = wintypes.LPWSTR, wintypes.LPCWSTR
        uintp, sizep = ctypes.POINTER(dword), ctypes.POINTER(ctypes.c_size_t)
        self.create_job = _bind(api, "CreateJobObjectW", handle, ptr, wide_in)
        self.close = _bind(api, "CloseHandle", boolean, handle)
        self.init_attributes = _bind(api, "InitializeProcThreadAttributeList", boolean, ptr, dword, dword, sizep)
        self.update_attributes = _bind(api, "UpdateProcThreadAttribute", boolean, ptr, dword, ctypes.c_size_t,
                                       ptr, ctypes.c_size_t, ptr, sizep)
        self.delete_attributes = _bind(api, "DeleteProcThreadAttributeList", None, ptr)
        self.create_process = _bind(api, "CreateProcessW", boolean, wide_in, wide, ptr, ptr, boolean, dword,
                                    ptr, wide_in, ctypes.POINTER(_StartupInfo), ctypes.POINTER(_ProcessInfo))
        self.resume = _bind(api, "ResumeThread", dword, handle)
        self.discard_unstarted = _bind(api, "TerminateProcess", boolean, handle, wintypes.UINT)
        self.query_job = _bind(api, "QueryInformationJobObject", boolean, handle, ctypes.c_int, ptr, dword, uintp)
        self.is_in_job = _bind(api, "IsProcessInJob", boolean, handle, handle, ctypes.POINTER(boolean))
        self.open_process = _bind(api, "OpenProcess", handle, dword, boolean, dword)
        self.image = _bind(api, "QueryFullProcessImageNameW", boolean, handle, dword, wide, uintp)
        self.wait = _bind(api, "WaitForSingleObject", dword, handle, dword)
        self.exit_code = _bind(api, "GetExitCodeProcess", boolean, handle, uintp)
        self.times = _bind(api, "GetProcessTimes", boolean, handle, *([ctypes.POINTER(wintypes.FILETIME)] * 4))
        self.basic = _bind(ctypes.WinDLL("ntdll"), "NtQueryInformationProcess", wintypes.LONG,
                           handle, wintypes.LONG, ptr, dword, uintp)


class _Process:
    def __init__(self, api, handle, pid):
        self.api, self.handle, self.pid = api, handle, pid

    def image(self):
        image = ctypes.create_unicode_buffer(32768)
        size = wintypes.DWORD(len(image))
        need(self.api.image(self.handle, 0, image, ctypes.byref(size)), ROOT_LAUNCH)
        return image.value

    def clock(self):
        times = [wintypes.FILETIME() for _ in range(4)]
        need(self.api.times(self.handle, *map(ctypes.byref, times)), ROOT_LAUNCH)
        return tuple(filetime_ns((value.dwHighDateTime << 32) | value.dwLowDateTime) for value in times[:2])

    def alive(self):
        state = self.api.wait(self.handle, 0)
        need(state in (0, 258), ROOT_LAUNCH)
        return state == 258

    def parent_pid(self):
        basic = _ProcessBasic()
        need(self.api.basic(self.handle, 0, ctypes.byref(basic), ctypes.sizeof(basic), None) == 0
             and basic.pid == self.pid and _pid(basic.parent_pid), ROOT_LAUNCH)
        return basic.parent_pid

    def exited(self, image, seconds):
        need(self.api.wait(self.handle, int(seconds * 1000)) == 0, ROOT_LAUNCH)
        code = wintypes.DWORD()
        need(self.api.exit_code(self.handle, ctypes.byref(code)), ROOT_LAUNCH)
        started, exited = self.clock()
        need(0 < started <= exited and _zero(code.value), ROOT_LAUNCH)
        return {"pid": self.pid, "image": image, "started_ns": started, "exited_ns": exited, "exit_code": code.value}


class _PrivateLaunch:
    def __init__(self, api, handle, root, root_image):
        self.api, self.handle, self.root, self.root_image = api, handle, root, root_image
        self._bound_children = set()

    def _pids(self):
        result = _JobPids()
        # JobObjectBasicProcessIdList. Never take a system-wide process snapshot.
        need(self.api.query_job(self.handle, 3, ctypes.byref(result), ctypes.sizeof(result), None)
             and result.assigned == result.listed <= len(result.pids), ROOT_LAUNCH)
        return result.pids[:result.listed]

    @contextmanager
    def desktop(self, expected, *, parent=None):
        parent = self.root if parent is None else parent
        # Only an already bound parent with a retained handle can qualify a child.
        need(parent is self.root or (isinstance(parent, _Process) and parent in self._bound_children), ROOT_LAUNCH)
        with ExitStack() as handles:
            matches = []
            for pid in self._pids():
                if pid in (self.root.pid, parent.pid):
                    continue
                handle = self.api.open_process(0x101000, False, pid)  # SYNCHRONIZE | QUERY_LIMITED_INFORMATION
                if not handle:
                    continue
                handles.callback(self.api.close, handle)
                member = wintypes.BOOL()
                need(self.api.is_in_job(handle, self.handle, ctypes.byref(member)), ROOT_LAUNCH)
                process = _Process(self.api, handle, pid)
                # Recheck membership before reading anything else: a listed process can exit and a PID can be reused.
                if member.value and process.alive() and process.parent_pid() == parent.pid:
                    image = process.image()
                    if same_path(image, expected):
                        matches.append((process, image))
            need(len(matches) == 1 and matches[0][0].alive(), ROOT_LAUNCH)
            child, image = matches[0]
            self._bound_children.add(child)
            try:
                yield child, image
            finally:
                self._bound_children.remove(child)

    def drain(self, seconds):
        until = time.monotonic() + seconds
        while self._pids():
            need(time.monotonic() < until, ROOT_LAUNCH)
            time.sleep(0.25)
        return time.time_ns()


def _resume_bound_root(api, job, info, expected):
    root = _Process(api, info.process, info.pid)
    try:
        member = wintypes.BOOL()
        need(_pid(info.pid) and api.is_in_job(info.process, job, ctypes.byref(member)) and member.value, ROOT_LAUNCH)
        image = root.image()
        need(same_path(image, expected), ROOT_LAUNCH)
    except BaseException:
        # CreateProcessW just created this handle suspended. No entry point has run;
        # discard this object rather than resume an unproved image. Never use a PID.
        need(api.discard_unstarted(info.process, 1) and api.wait(info.process, 5000) == 0, ROOT_LAUNCH)
        raise
    resumed = api.resume(info.thread)
    if resumed > 1:  # Failure or a count that still leaves this unstarted root suspended.
        need(api.discard_unstarted(info.process, 1) and api.wait(info.process, 5000) == 0, ROOT_LAUNCH)
    need(resumed == 1, ROOT_LAUNCH)
    return root, image


@contextmanager
def _finish_start_before_interrupt():
    # Never abandon our suspended root between the two native calls on Ctrl+C.
    interrupted = False

    def mark_interrupt(*_):
        nonlocal interrupted
        interrupted = True

    previous = signal.signal(signal.SIGINT, mark_interrupt)
    try:
        yield
    finally:
        signal.signal(signal.SIGINT, previous)
    if interrupted:
        raise KeyboardInterrupt


@contextmanager
def launch_private_job(image, cwd, environment, *, arguments=()):
    """Associate the root atomically and let all admitted processes exit normally."""
    need(os.name == "nt" and image.is_absolute() and cwd.is_absolute(), ROOT_LAUNCH)
    api = _ProcessAPI()
    job = api.create_job(None, None)  # Unnamed and not inheritable. No other tree is enrolled.
    need(job, ROOT_LAUNCH)
    with ExitStack() as handles:
        handles.callback(api.close, job)
        length = ctypes.c_size_t()
        need(not api.init_attributes(None, 1, 0, ctypes.byref(length))
             and ctypes.get_last_error() == 122 and 0 < length.value <= 16384, ROOT_LAUNCH)
        attrs = (ctypes.c_size_t * ((length.value + ctypes.sizeof(ctypes.c_size_t) - 1) // ctypes.sizeof(ctypes.c_size_t)))()
        need(api.init_attributes(attrs, 1, 0, ctypes.byref(length)), ROOT_LAUNCH)
        try:
            jobs = (wintypes.HANDLE * 1)(job)
            # PROC_THREAD_ATTRIBUTE_JOB_LIST. Failed assignment must not launch an unobserved root.
            need(api.update_attributes(attrs, 0, 0x0002000d, jobs, ctypes.sizeof(jobs), None, None), ROOT_LAUNCH)
            startup = _StartupInfoEx()
            startup.basic.cb = ctypes.sizeof(startup)
            startup.attributes = ctypes.cast(attrs, wintypes.LPVOID)
            command = ctypes.create_unicode_buffer(subprocess.list2cmdline([str(image), *arguments]))
            env = ctypes.create_unicode_buffer("\0".join(f"{name}={environment[name]}" for name in
                                               sorted(environment, key=str.upper)) + "\0")
            process = _ProcessInfo()
            # EXTENDED_STARTUPINFO_PRESENT | CREATE_UNICODE_ENVIRONMENT | CREATE_NO_WINDOW | CREATE_SUSPENDED.
            # A forwarding root can exit before its image is queryable without this start barrier.
            with _finish_start_before_interrupt():
                need(api.create_process(str(image), command, None, None, False, 0x08080404, env, str(cwd),
                                        ctypes.byref(startup.basic), ctypes.byref(process)), ROOT_LAUNCH)
                handles.callback(api.close, process.process)
                try:
                    root, root_image = _resume_bound_root(api, job, process, image)
                finally:
                    api.close(process.thread)
        finally:
            api.delete_attributes(attrs)
        yield _PrivateLaunch(api, job, root, root_image)
