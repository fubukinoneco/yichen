"""Create the bounded, build-bound CPU data half of an internal NSIS installer."""
from __future__ import annotations

import argparse
from contextlib import contextmanager
import ctypes
from ctypes import wintypes
import hashlib
import json
from itertools import islice
import os
from pathlib import Path, PurePosixPath
import re
import stat
import struct
import sys
import sysconfig
import time
import uuid
import zipfile
import zlib

from release_source_inputs import ROOT, plain, read_json, write_new_json


SUFFIX = ".cpu-data.zip"
CPU_ROOTS = (
    "runtime/beichen-sidecar/_internal/runtime/gpt-sovits-minimal",
    "runtime/beichen-sidecar/_internal/core/llm_core/local_deploy/models/sovits-native",
)
FORMAT = "yichen_installer_cpu_data_zip64_v1"
BUFFER_BYTES = 1024 * 1024
U64_MAX = (1 << 64) - 1
HEX = re.compile(r"[0-9a-f]{64}\Z")
CACHE_FORMAT = "yichen_cpu_companion_content_cache_v1"
ZIP_TIME = (2026, 1, 1, 0, 0, 0)
ZIP_ATTRIBUTES = (stat.S_IFREG | 0o644) << 16


def _json_bytes(value):
    return json.dumps(value, ensure_ascii=True, sort_keys=True, separators=(",", ":")).encode("ascii")


@contextmanager
def _measure(observation, phase):
    started = time.perf_counter()
    try:
        yield
    finally:
        observation.setdefault("phase_duration_ms", {})[phase] = round((time.perf_counter() - started) * 1000, 3)


def _identity(records):
    need(os.name == "nt", "release.cpu_cache_windows_required")
    api = ctypes.WinDLL("kernel32", use_last_error=True)
    api.GetModuleFileNameW.argtypes = [wintypes.HMODULE, wintypes.LPWSTR, wintypes.DWORD]
    api.GetModuleFileNameW.restype = wintypes.DWORD
    runtime_path = ctypes.create_unicode_buffer(32768)
    runtime_length = api.GetModuleFileNameW(sys.dllhandle, runtime_path, len(runtime_path))
    need(0 < runtime_length < len(runtime_path), "release.cpu_cache_writer_identity_unavailable")
    runtime_sha = hashlib.sha256(Path(runtime_path.value).read_bytes()).hexdigest()
    origin, module_file = getattr(zlib.__spec__, "origin", None), getattr(zlib, "__file__", None)
    if origin == "built-in" and module_file is None:
        zlib_identity = {"kind": "built-in", "origin": origin, "python_runtime_sha256": runtime_sha}
    else:
        need(isinstance(module_file, str) and isinstance(origin, str) and origin not in {"built-in", "frozen"}
             and os.path.normcase(os.path.abspath(origin)) == os.path.normcase(os.path.abspath(module_file)),
             "release.cpu_cache_zlib_identity_unavailable")
        zlib_identity = {"kind": "extension", "module_filename": Path(module_file).name,
                         "module_sha256": hashlib.sha256(Path(module_file).read_bytes()).hexdigest()}
    inventory = _resource_inventory(records)
    writer = {"schema_version": 1, "format": FORMAT, "compression": "ZIP_DEFLATED", "level": 6,
              "allow_zip64": True, "force_zip64": True, "timestamp": list(ZIP_TIME),
              "create_system": 3, "external_attributes": ZIP_ATTRIBUTES, "buffer_bytes": BUFFER_BYTES,
              "implementation": sys.implementation.name, "python_version": list(sys.version_info[:3]),
              "python_abi": sysconfig.get_config_var("SOABI"), "zlib_version": zlib.ZLIB_VERSION,
              "zlib_runtime_version": zlib.ZLIB_RUNTIME_VERSION,
              "python_executable_sha256": hashlib.sha256(Path(sys.executable).read_bytes()).hexdigest(),
              "python_runtime_sha256": runtime_sha,
              "writer_source_sha256": hashlib.sha256(Path(__file__).read_bytes()).hexdigest(),
              "zipfile_source_sha256": hashlib.sha256(Path(zipfile.__file__).read_bytes()).hexdigest(),
              "zlib_implementation": zlib_identity}
    inventory_sha = hashlib.sha256(_json_bytes(inventory)).hexdigest()
    writer_sha = hashlib.sha256(_json_bytes(writer)).hexdigest()
    identity = {"schema_version": 1, "format": CACHE_FORMAT, "roots": list(CPU_ROOTS),
                "resource_inventory_sha256": inventory_sha, "writer_identity_sha256": writer_sha,
                "file_count": len(records), "uncompressed_bytes": sum(row["size_bytes"] for row in records)}
    identity["content_key"] = hashlib.sha256(_json_bytes(identity)).hexdigest()
    return identity, writer


def _resource_inventory(records):
    return [{key: row[key] for key in ("path", "size_bytes", "sha256")} for row in records]


class _CacheRejected(ValueError):
    """A proven unusable cache before any output file has been created."""


class _WindowsCacheIO:
    """Pin ordinary local directories; deny writes to each open archive used as evidence."""

    def __init__(self):
        need(os.name == "nt", "release.cpu_cache_windows_required")
        self.api = ctypes.WinDLL("kernel32", use_last_error=True)
        self.api.CreateFileW.argtypes = [wintypes.LPCWSTR, wintypes.DWORD, wintypes.DWORD, ctypes.c_void_p,
                                         wintypes.DWORD, wintypes.DWORD, wintypes.HANDLE]
        self.api.CreateFileW.restype = wintypes.HANDLE
        self.api.CloseHandle.argtypes, self.api.CloseHandle.restype = [wintypes.HANDLE], wintypes.BOOL
        self.api.GetFinalPathNameByHandleW.argtypes = [wintypes.HANDLE, wintypes.LPWSTR, wintypes.DWORD, wintypes.DWORD]
        self.api.GetFinalPathNameByHandleW.restype = wintypes.DWORD
        self.api.MoveFileExW.argtypes = [wintypes.LPCWSTR, wintypes.LPCWSTR, wintypes.DWORD]
        self.api.MoveFileExW.restype = wintypes.BOOL
        self.api.SetFileInformationByHandle.argtypes = [wintypes.HANDLE, ctypes.c_int, ctypes.c_void_p, wintypes.DWORD]
        self.api.SetFileInformationByHandle.restype = wintypes.BOOL
        self.api.GetVolumeInformationByHandleW.argtypes = [wintypes.HANDLE, wintypes.LPWSTR, wintypes.DWORD,
            ctypes.c_void_p, ctypes.c_void_p, ctypes.c_void_p, wintypes.LPWSTR, wintypes.DWORD]
        self.api.GetVolumeInformationByHandleW.restype = wintypes.BOOL
        class FileInformation(ctypes.Structure):
            _fields_ = [("attributes", wintypes.DWORD), ("created", wintypes.FILETIME),
                        ("accessed", wintypes.FILETIME), ("written", wintypes.FILETIME),
                        ("volume", wintypes.DWORD), ("size_high", wintypes.DWORD), ("size_low", wintypes.DWORD),
                        ("links", wintypes.DWORD), ("index_high", wintypes.DWORD), ("index_low", wintypes.DWORD)]
        self.information_type = FileInformation
        self.api.GetFileInformationByHandle.argtypes = [wintypes.HANDLE, ctypes.POINTER(FileInformation)]
        self.api.GetFileInformationByHandle.restype = wintypes.BOOL
        self.directories = {}
        self.rename_sources = set()

    def close(self):
        for handle in reversed(list(self.directories.values())):
            self.api.CloseHandle(handle)
        self.directories.clear()
        self.rename_sources.clear()

    def path(self, value):
        path = Path(os.path.abspath(value))
        reserved = getattr(os.path, "isreserved", None)
        if reserved is None:
            reserved = lambda part: Path(part).is_reserved()
        need(re.fullmatch(r"[A-Za-z]:", path.drive) and not str(value).startswith(("\\\\", "//"))
             and ":" not in str(path)[2:] and all(not part.endswith((".", " ")) and not reserved(part)
                                                  for part in path.parts[1:]), "release.cpu_cache_local_path_required")
        return plain(path)

    def _open(self, path, access, share, disposition, flags):
        handle = self.api.CreateFileW("\\\\?\\" + str(path), access, share, None, disposition, flags | 0x00200000, None)
        if handle == ctypes.c_void_p(-1).value:
            raise ctypes.WinError(ctypes.get_last_error())
        try:
            info = self.information_type()
            if not self.api.GetFileInformationByHandle(handle, ctypes.byref(info)):
                raise ctypes.WinError(ctypes.get_last_error())
            need(not info.attributes & 0x400, "release.cpu_cache_path_redirected")
            buffer = ctypes.create_unicode_buffer(32768)
            length = self.api.GetFinalPathNameByHandleW(handle, buffer, len(buffer), 0)
            need(0 < length < len(buffer) and os.path.normcase(buffer.value.removeprefix("\\\\?\\"))
                 == os.path.normcase(str(path)), "release.cpu_cache_opened_path_changed")
            return handle
        except BaseException:
            self.api.CloseHandle(handle)
            raise

    def directory(self, value, *, create=False, rename_source=False):
        path = self.path(value)
        if path in self.directories:
            need(not rename_source or path in self.rename_sources, "release.cpu_cache_source_lease_required")
            return path
        if path.parent != path:
            self.directory(path.parent, create=create)
        if not path.exists() and create:
            path.mkdir()
        before = path.lstat()
        need(stat.S_ISDIR(before.st_mode), "release.cpu_cache_directory_required")
        handle = self._open(path, 0x80000000 | (0x10000 if rename_source else 0), 1, 3, 0x02000000)
        self.directories[path] = handle
        if rename_source:
            self.rename_sources.add(path)
        # The handle prevents rename/reparse changes until all dependent files are closed.
        plain(path)
        return path

    def release_directory(self, path):
        self.api.CloseHandle(self.directories.pop(path))
        self.rename_sources.discard(path)

    @contextmanager
    def file(self, value, *, create=False, delete_on_close=False):
        import msvcrt

        path = self.path(value)
        self.directory(path.parent)
        access = 0xC0000000 if create else 0x80000000
        flags = 0x80
        if delete_on_close:
            access |= 0x10000
            flags |= 0x04000000
        handle = self._open(path, access, 1, 1 if create else 3, flags)
        try:
            fd = msvcrt.open_osfhandle(handle, os.O_BINARY | (os.O_RDWR if create else os.O_RDONLY))
        except BaseException:
            self.api.CloseHandle(handle)
            raise
        with os.fdopen(fd, "w+b" if create else "rb") as stream:
            info = os.fstat(fd)
            need(stat.S_ISREG(info.st_mode) and info.st_nlink == 1
                 and not getattr(info, "st_file_attributes", 0) & 0x400, "release.cpu_cache_ordinary_file_required")
            yield stream

    def publish(self, source, destination):
        source, destination = self.path(source), self.path(destination)
        need(source.parent == destination.parent and source in self.rename_sources
             and source in self.directories, "release.cpu_cache_source_lease_required")
        parent = source.parent
        original = self.directories[parent]
        filesystem = ctypes.create_unicode_buffer(32)
        if not self.api.GetVolumeInformationByHandleW(original, None, 0, None, None, None, filesystem, len(filesystem)):
            raise ctypes.WinError(ctypes.get_last_error())
        need(filesystem.value == "NTFS", "release.cpu_cache_publication_filesystem_unsupported")

        def directory_id(handle):
            info = self.information_type()
            if not self.api.GetFileInformationByHandle(handle, ctypes.byref(info)):
                raise ctypes.WinError(ctypes.get_last_error())
            need(info.attributes & 0x10 and not info.attributes & 0x400, "release.cpu_cache_directory_required")
            return info.volume, info.index_high, info.index_low

        replacement = self._open(parent, 0x80000000, 3, 3, 0x02000000)
        try:
            need(directory_id(original) == directory_id(replacement), "release.cpu_cache_parent_identity_changed")
            if not self.api.CloseHandle(original):
                raise ctypes.WinError(ctypes.get_last_error())
        except BaseException:
            self.api.CloseHandle(replacement)
            raise
        self.directories[parent] = replacement
        # Only this parent permits WRITE sharing. Its retained deny-DELETE pin and protected source child
        # keep it nonempty and unredirectable; NTFS refuses reparse installation on a nonempty directory.
        class RenameInfo(ctypes.Structure):
            _fields_ = [("flags", wintypes.DWORD), ("root_directory", wintypes.HANDLE),
                        ("name_length", wintypes.DWORD), ("name", wintypes.WCHAR * 1)]
        name = ("\\\\?\\" + str(destination)).encode("utf-16-le")
        storage = ctypes.create_string_buffer(ctypes.sizeof(RenameInfo) + len(name) + 2)
        info = ctypes.cast(storage, ctypes.POINTER(RenameInfo)).contents
        info.flags, info.root_directory, info.name_length = 0, None, len(name)
        ctypes.memmove(ctypes.addressof(storage) + RenameInfo.name.offset, name, len(name))
        # Same source handle from initial private-directory admission, no replacement or path-based reopen.
        if not self.api.SetFileInformationByHandle(self.directories[source], 3, storage, len(storage)):
            raise ctypes.WinError(ctypes.get_last_error())


def _write_archive(candidate, records, target, guard=None, observation=None):
    with zipfile.ZipFile(target, mode="w", compression=zipfile.ZIP_DEFLATED, allowZip64=True) as archive:
        for record in records:
            source = plain(candidate / record["path"])
            before = source.stat()
            need(stat.S_ISREG(before.st_mode) and before.st_nlink == 1 and before.st_size == record["size_bytes"],
                 "release.cpu_companion_source_changed")
            info = zipfile.ZipInfo(record["path"], date_time=ZIP_TIME)
            info.compress_type, info.create_system = zipfile.ZIP_DEFLATED, 3
            info.external_attr, info.file_size = ZIP_ATTRIBUTES, before.st_size
            info._compresslevel = 6
            digest, total = hashlib.sha256(), 0
            source_context = guard.file(source) if guard else source.open("rb")
            with source_context as incoming, archive.open(info, "w", force_zip64=True) as outgoing:
                opened = os.fstat(incoming.fileno())
                need((before.st_ino, before.st_size, before.st_mtime_ns)
                     == (opened.st_ino, opened.st_size, opened.st_mtime_ns), "release.cpu_companion_source_changed")
                while block := incoming.read(BUFFER_BYTES):
                    total += len(block)
                    if observation is not None:
                        observation["candidate_cpu_source_bytes_read"] += len(block)
                    need(total <= record["size_bytes"], "release.cpu_companion_source_changed")
                    digest.update(block)
                    outgoing.write(block)
                after = os.fstat(incoming.fileno())
            need(total == record["size_bytes"] and digest.hexdigest() == record["sha256"]
                 and (before.st_ino, before.st_size, before.st_mtime_ns) == (after.st_ino, after.st_size, after.st_mtime_ns),
                 "release.cpu_companion_source_changed")
            if observation is not None:
                observation["candidate_cpu_source_files_verified"] += 1
    target.flush()
    os.fsync(target.fileno())


def _validate_cached_archive(stream, records, observation):
    total = sum(row["size_bytes"] for row in records)
    maximum = total + total // 1000 + sum(2 * len(row["path"].encode("utf-8")) + 4096 for row in records) + 65536
    try:
        need(0 < os.fstat(stream.fileno()).st_size <= maximum, "release.cpu_cache_archive_size_invalid")
        # Bound the directory allocation before ZipFile parses it. This stdlib reader/version is part of the key.
        end = zipfile._EndRecData(stream)
        directory_bound = sum(46 + len(row["path"].encode("utf-8")) + 32 for row in records)
        need(end is not None and end[zipfile._ECD_ENTRIES_TOTAL] == len(records)
             and 0 < end[zipfile._ECD_SIZE] <= directory_bound and not end[zipfile._ECD_COMMENT],
             "release.cpu_cache_archive_directory_invalid")
        stream.seek(0)
        with zipfile.ZipFile(stream) as archive:
            entries = archive.infolist()
            need(not archive.comment and len(entries) == len(records) and entries[0].header_offset == 0,
                 "release.cpu_cache_archive_entries_invalid")
            for info, record in zip(entries, records):
                need(info.filename == info.orig_filename == record["path"] and not info.is_dir()
                     and info.file_size == record["size_bytes"] and info.compress_type == zipfile.ZIP_DEFLATED
                     and info.create_system == 3 and info.external_attr == ZIP_ATTRIBUTES and info.date_time == ZIP_TIME
                     and info.extract_version == 45 and not info.comment and not (info.flag_bits & ~0x800),
                     "release.cpu_cache_archive_entries_invalid")
                digest, count = hashlib.sha256(), 0
                with archive.open(info) as incoming:
                    while block := incoming.read(BUFFER_BYTES):
                        count += len(block)
                        observation["archive_uncompressed_bytes_read"] += len(block)
                        need(count <= record["size_bytes"], "release.cpu_cache_archive_content_invalid")
                        digest.update(block)
                need(count == record["size_bytes"] and digest.hexdigest() == record["sha256"],
                     "release.cpu_cache_archive_content_invalid")
                observation["archive_uncompressed_bytes_verified"] += count
                observation["archive_files_verified"] += 1
    except (ValueError, zipfile.BadZipFile, RuntimeError, EOFError, zlib.error, struct.error) as error:
        code = str(error) if isinstance(error, ValueError) and str(error).startswith("release.cpu_cache_") else "release.cpu_cache_archive_invalid"
        raise _CacheRejected(code) from error
    stream.seek(0)


def _copy_archive(stream, output, guard, observation):
    digest, length = hashlib.sha256(), 0
    before = os.fstat(stream.fileno())
    stream.seek(0)
    with guard.file(output, create=True) as target:
        while block := stream.read(BUFFER_BYTES):
            length += len(block)
            need(length <= before.st_size, "release.cpu_cache_archive_changed")
            target.write(block)
            digest.update(block)
            observation["archive_bytes_copied_and_hashed"] += len(block)
        target.flush()
        os.fsync(target.fileno())
        need(os.fstat(target.fileno()).st_nlink == 1, "release.cpu_cache_output_alias")
    after = os.fstat(stream.fileno())
    need(length == before.st_size and (before.st_ino, before.st_size, before.st_mtime_ns)
         == (after.st_ino, after.st_size, after.st_mtime_ns), "release.cpu_cache_archive_changed")
    return digest.hexdigest(), length


def _cached_companion(candidate, output, records, root, policy, observation):
    with _measure(observation, "content_identity"):
        identity, writer = _identity(records)
    observation.update(identity, writer=writer, policy=policy, mode="started", candidate_verification_reused=False,
                       cache_metadata_is_authority=False)
    guard = _WindowsCacheIO()
    try:
        root = guard.path(root)
        need(root.is_relative_to(ROOT / "var" / "release-cache") or root.is_relative_to(ROOT / ".tmp"),
             "release.cpu_cache_outside_owned_build_cache")
        need(not root.is_relative_to(candidate) and not candidate.is_relative_to(root)
             and not output.is_relative_to(root), "release.cpu_cache_scope_invalid")
        guard.directory(root, create=True)
        guard.directory(output.parent)
        guard.directory(candidate)
        entry = root / identity["content_key"]
        observation["cache_entry"] = str(entry)
        if entry.exists():
            guard.directory(entry)
            need({item.name for item in islice(entry.iterdir(), 3)} == {"index.json", "payload.cpu-data.zip"},
                 "release.cpu_cache_entry_incomplete")
        try:
            lock = guard.file(root / (identity["content_key"] + ".lock"), create=True, delete_on_close=True)
            try:
                lock.__enter__()
            except FileExistsError as error:
                raise ValueError("release.cpu_cache_entry_in_use") from error
            try:
                if entry.exists():
                    guard.directory(entry)
                    need({item.name for item in islice(entry.iterdir(), 3)} == {"index.json", "payload.cpu-data.zip"},
                         "release.cpu_cache_entry_incomplete")
                    with guard.file(entry / "index.json") as index, guard.file(entry / "payload.cpu-data.zip") as archive:
                        with _measure(observation, "cache_metadata_validation"):
                            try:
                                need(os.fstat(index.fileno()).st_size <= 8192, "release.cpu_cache_index_invalid")
                                need(index.read(8193) == _json_bytes(identity), "release.cpu_cache_index_invalid")
                            except (ValueError, UnicodeError) as error:
                                raise _CacheRejected("release.cpu_cache_index_invalid") from error
                        with _measure(observation, "cache_archive_validation"):
                            _validate_cached_archive(archive, records, observation)
                        with _measure(observation, "archive_copy_and_hash"):
                            digest, length = _copy_archive(archive, output, guard, observation)
                    observation.update(mode="hit_verified")
                    return digest, length
                temporary = root / (".pending-" + identity["content_key"] + "-" + uuid.uuid4().hex)
                temporary.mkdir()
                guard.directory(temporary, rename_source=True)
                with guard.file(temporary / "payload.cpu-data.zip", create=True) as archive:
                    with _measure(observation, "archive_write"):
                        _write_archive(candidate, records, archive, guard, observation)
                    with guard.file(temporary / "index.json", create=True) as index:
                        index.write(_json_bytes(identity))
                        index.flush()
                        os.fsync(index.fileno())
                    with _measure(observation, "archive_copy_and_hash"):
                        digest, length = _copy_archive(archive, output, guard, observation)
                # Close child files after the same-handle output proof, but retain the original directory lease for publication.
                with _measure(observation, "cache_publish"):
                    guard.publish(temporary, entry)
                observation.update(mode="miss_created")
                return digest, length
            finally:
                lock.__exit__(None, None, None)
        except _CacheRejected as error:
            observation.update(mode="cache_rejected", rejection_code=str(error))
            need(not output.exists(), "release.cpu_cache_rejection_after_output_started")
            if policy == "strict":
                raise
            # This is construction only. Keep the source/output directory guards; never retry after an output write.
            digest, length = _uncached_companion(candidate, output, records, guard, observation)
            observation.update(mode="cache_rejected_uncached")
            return digest, length
    finally:
        guard.close()


def _uncached_companion(candidate, output, records, guard, observation):
    target_context = guard.file(output, create=True) if guard else output.open("xb")
    with target_context as target:
        with _measure(observation, "archive_write"):
            _write_archive(candidate, records, target, guard, observation)
        if guard:
            target.seek(0)
            with _measure(observation, "archive_hash"):
                digest = hashlib.file_digest(target, "sha256").hexdigest()
            return digest, os.fstat(target.fileno()).st_size
    with output.open("rb") as stream:
        with _measure(observation, "archive_hash"):
            digest = hashlib.file_digest(stream, "sha256").hexdigest()
    return digest, output.stat().st_size


def _read_metadata_stream(stream, limit):
    need(os.fstat(stream.fileno()).st_size <= limit, "release.cpu_prebuilt_metadata_too_large")
    raw = stream.read(limit + 1)
    need(len(raw) <= limit, "release.cpu_prebuilt_metadata_too_large")

    def unique(pairs):
        result = {}
        for key, value in pairs:
            need(key not in result, "release.cpu_prebuilt_metadata_duplicate_key")
            result[key] = value
        return result

    value = json.loads(raw.decode("utf-8-sig"), object_pairs_hook=unique)
    need(isinstance(value, dict), "release.cpu_prebuilt_metadata_invalid")
    return value, hashlib.sha256(raw).hexdigest()


@contextmanager
def _prebuilt_source(manifest, source_installer, *, root=None):
    """Keep the old pair's metadata and ZIP pinned; its bytes are not authorized by its name or receipt."""
    root = Path(root or ROOT).absolute()
    records = selected_files(manifest)
    guard = _WindowsCacheIO()
    try:
        installer = guard.path(Path(source_installer).absolute())
        need(installer.is_relative_to(root / "build") and installer.suffix.lower() == ".exe",
             "release.cpu_prebuilt_source_outside_build")
        need(not {part.casefold() for part in installer.relative_to(root).parts} & {"data", "resource-data"},
             "release.cpu_prebuilt_personal_data_forbidden")
        plain(installer)
        info = installer.lstat()
        need(stat.S_ISREG(info.st_mode) and info.st_nlink == 1, "release.cpu_prebuilt_installer_invalid")
        receipt_path = Path(str(installer) + ".json")
        with guard.file(receipt_path) as receipt_stream:
            compiled, receipt_sha = _read_metadata_stream(receipt_stream, 1024 * 1024)
            need(type(compiled.get("schema_version")) is int and compiled["schema_version"] == 2
                 and compiled.get("kind") == "fresh_or_managed_program_update_test_installer"
                 and compiled.get("status") == "compiled_not_runtime_accepted"
                 and compiled.get("output") == str(installer) and compiled.get("length") == info.st_size
                 and HEX.fullmatch(str(compiled.get("sha256", ""))), "release.cpu_prebuilt_receipt_invalid")
            need(isinstance(compiled.get("source_root"), str), "release.cpu_prebuilt_receipt_invalid")
            candidate = guard.path(Path(compiled["source_root"]).absolute())
            need(candidate.is_relative_to(root / "build"), "release.cpu_prebuilt_source_outside_build")
            need(not {part.casefold() for part in candidate.relative_to(root).parts} & {"data", "resource-data"},
                 "release.cpu_prebuilt_personal_data_forbidden")
            manifest_path = candidate / "yichen-release-manifest.json"
            with guard.file(manifest_path) as manifest_stream:
                previous, manifest_sha = _read_metadata_stream(manifest_stream, 128 * 1024 * 1024)
                binding = companion_binding(compiled, installer, previous)
                need(binding is not None and _resource_inventory(selected_files(previous)) == _resource_inventory(records),
                     "release.cpu_prebuilt_resource_inventory_changed")
                archive_path = Path(str(installer) + SUFFIX)
                with guard.file(archive_path) as archive:
                    need(os.fstat(archive.fileno()).st_size == binding["length"], "release.cpu_prebuilt_archive_length_changed")
                    descriptor = {"source_installer": str(installer), "source_receipt_path": str(receipt_path),
                        "source_receipt_sha256": receipt_sha, "source_manifest_path": str(manifest_path),
                        "source_manifest_sha256": manifest_sha, "source_build_id": previous["build_id"],
                        "source_archive": str(archive_path), "source_archive_sha256": binding["sha256"],
                        "source_archive_length": binding["length"], "source_exe_bytes_reverified": False,
                        "resource_inventory_sha256": hashlib.sha256(_json_bytes(_resource_inventory(records))).hexdigest(),
                        "file_count": len(records), "uncompressed_bytes": sum(row["size_bytes"] for row in records)}
                    yield guard, archive, descriptor
    finally:
        guard.close()


def prebuilt_source_binding(manifest, source_installer, *, root=None):
    """Read-only metadata/stat preflight, explicitly not ZIP-content validation or installation approval."""
    with _prebuilt_source(manifest, source_installer, root=root) as (_, _, descriptor):
        return {**descriptor, "payload_bytes_verified": False}


def _prebuilt_companion(manifest, output, records, source_installer, observation):
    with _prebuilt_source(manifest, source_installer) as (guard, archive, descriptor):
        observation.update(schema_version=1, mode="prebuilt_validation_started", prebuilt_source=descriptor,
            file_count=len(records), uncompressed_bytes=sum(row["size_bytes"] for row in records),
            resource_inventory_sha256=descriptor["resource_inventory_sha256"], candidate_verification_reused=False,
            cache_metadata_is_authority=False, source_runtime_acceptance_inherited=False)
        with _measure(observation, "prebuilt_archive_validation"):
            _validate_cached_archive(archive, records, observation)
        with _measure(observation, "archive_copy_and_hash"):
            digest, length = _copy_archive(archive, output, guard, observation)
        need(digest == descriptor["source_archive_sha256"] and length == descriptor["source_archive_length"],
             "release.cpu_prebuilt_archive_binding_changed")
        observation.update(mode="prebuilt_verified_copy")
        return digest, length


def need(condition, code):
    if not condition:
        raise ValueError(code)


def is_cpu_path(name: str) -> bool:
    return any(name.startswith(root + "/") for root in CPU_ROOTS)


def selected_files(manifest):
    need(isinstance(manifest, dict) and manifest.get("schema_version") == 2 and manifest.get("package_profile") == "internal"
         and manifest.get("release_channel") == "internal" and manifest.get("temporary_auth_bypass_capable") is False
         and HEX.fullmatch(str(manifest.get("build_id", ""))), "release.cpu_companion_internal_seal_required")
    records, names = [], set()
    need(isinstance(manifest.get("program_files"), list), "release.cpu_companion_inventory_invalid")
    for row in manifest["program_files"]:
        need(isinstance(row, dict), "release.cpu_companion_inventory_invalid")
        name = row.get("path")
        need(isinstance(name, str), "release.cpu_companion_inventory_invalid")
        parts = PurePosixPath(name).parts
        need(name == "/".join(parts) and not name.startswith("/") and "\\" not in name and ":" not in name
             and all(part not in {"", ".", ".."} and not part.endswith((".", " ")) for part in parts)
             and name.casefold() not in names, "release.cpu_companion_inventory_invalid")
        names.add(name.casefold())
        if is_cpu_path(name):
            need(type(row.get("size_bytes")) is int and 0 <= row["size_bytes"] <= U64_MAX
                 and HEX.fullmatch(str(row.get("sha256", ""))), "release.cpu_companion_inventory_invalid")
            records.append(row)
        elif any(part.casefold() in {"gpt-sovits-minimal", "sovits-native"} for part in parts):
            raise ValueError("release.cpu_companion_exclusion_alias")
    need(all(any(row["path"].startswith(root + "/") for row in records) for root in CPU_ROOTS),
         "release.cpu_companion_both_roots_required")
    need(sum(row["size_bytes"] for row in records) <= U64_MAX, "release.cpu_companion_size_overflow")
    return sorted(records, key=lambda row: row["path"])


def create_companion(candidate: Path, output: Path, *, assets_local_only: bool, cache_root=None,
                     cache_policy="prefer", cache_observation=None, source_installer=None):
    observation = cache_observation if cache_observation is not None else {}
    observation.update(candidate_cpu_source_bytes_read=0, candidate_cpu_source_files_verified=0,
                       archive_uncompressed_bytes_read=0, archive_uncompressed_bytes_verified=0,
                       archive_files_verified=0, archive_bytes_copied_and_hashed=0,
                       phase_duration_ms={key: None for key in ("content_identity", "cache_metadata_validation",
                           "cache_archive_validation", "prebuilt_archive_validation", "archive_write",
                           "archive_copy_and_hash", "archive_hash", "cache_publish", "total")})
    with _measure(observation, "total"):
        need(assets_local_only is True, "release.cpu_companion_explicit_local_only_required")
        candidate, output = plain(candidate.absolute()), plain(output.absolute())
        need(candidate.is_dir() and output.parent.is_dir() and not output.exists()
             and str(output).endswith(SUFFIX) and not output.is_relative_to(candidate),
             "release.cpu_companion_create_only_output_required")
        manifest = read_json(candidate / "yichen-release-manifest.json")
        records = selected_files(manifest)
        need(cache_policy in {"prefer", "strict", "off"}, "release.cpu_cache_policy_invalid")
        need(source_installer is None or cache_root is None, "release.cpu_prebuilt_and_cache_are_exclusive")
        if source_installer is not None:
            archive_digest, length = _prebuilt_companion(manifest, output, records, source_installer, observation)
        elif cache_root is not None and cache_policy != "off":
            archive_digest, length = _cached_companion(candidate, output, records, Path(cache_root), cache_policy, observation)
        else:
            archive_digest, length = _uncached_companion(candidate, output, records, None, observation)
            observation.update(schema_version=1, mode="disabled", candidate_verification_reused=False)
        return {"schema_version": 1, "format": FORMAT, "file_suffix": SUFFIX, "build_id": manifest["build_id"],
                "sha256": archive_digest, "length": length, "uncompressed_bytes": sum(row["size_bytes"] for row in records),
                "file_count": len(records), "roots": list(CPU_ROOTS), "internal_user_assets_local_only_approved": True,
                "public_redistribution_approved": False, "model_inference_tested": False}


def companion_binding(compiled, installer: Path, manifest=None):
    """Validate metadata/existence; consumers hash their open stream before extraction or publication."""
    value = compiled.get("cpu_data_companion")
    if value is None:
        return None
    fields = {"schema_version", "format", "file_suffix", "build_id", "sha256", "length", "uncompressed_bytes", "file_count", "roots",
              "internal_user_assets_local_only_approved", "public_redistribution_approved", "model_inference_tested"}
    need(isinstance(value, dict) and set(value) == fields and type(value.get("schema_version")) is int
         and value["schema_version"] == 1 and value.get("format") == FORMAT
         and value.get("file_suffix") == SUFFIX and value.get("build_id") == compiled.get("build_id")
         and HEX.fullmatch(str(value.get("build_id", ""))) and HEX.fullmatch(str(value.get("sha256", "")))
         and value.get("roots") == list(CPU_ROOTS) and value.get("internal_user_assets_local_only_approved") is True
         and value.get("public_redistribution_approved") is False and value.get("model_inference_tested") is False
         and compiled.get("package_profile") == "internal" and compiled.get("release_channel") == "internal",
         "release.cpu_companion_binding_invalid")
    for key in ("length", "uncompressed_bytes", "file_count"):
        need(type(value.get(key)) is int and 0 < value[key] <= U64_MAX, "release.cpu_companion_binding_invalid")
    if manifest is not None:
        records = selected_files(manifest)
        need(value["file_count"] == len(records) and value["uncompressed_bytes"] == sum(row["size_bytes"] for row in records)
             and value["build_id"] == manifest["build_id"], "release.cpu_companion_inventory_binding_changed")
    archive = plain(Path(str(installer) + SUFFIX))
    try:
        metadata = archive.stat()
    except OSError as error:
        raise ValueError("release.cpu_companion_unavailable_or_changed") from error
    need(stat.S_ISREG(metadata.st_mode) and metadata.st_nlink == 1 and metadata.st_size == value["length"],
         "release.cpu_companion_unavailable_or_changed")
    return value


def cpu_readiness(report, binding):
    need(binding is not None and report.get("schema_version") == 1 and report.get("profile") == "cpu"
         and report.get("core_ready") is True and report.get("cpu_sovits_required_files_ready") is True
         and report.get("inference_tested") is False, "release.cpu_required_files_not_ready")
    return {"core_ready": True, "cpu_sovits_required_files_ready": True,
            "selected_profile_ready": report.get("selected_profile_ready") is True,
            "internal_user_assets_local_only_approved": binding["internal_user_assets_local_only_approved"],
            "public_redistribution_approved": False, "model_inference_tested": False,
            "selected_voice_and_reference_verified": False,
            "selected_optional_not_ready": [{key: row.get(key) for key in ("id", "state", "reason_code", "redistribution")}
                                            for row in report.get("artifacts", [])
                                            if row.get("selected") is True and row.get("state") != "satisfied"]}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--candidate-root", type=Path, required=True)
    parser.add_argument("--output", type=Path, required=True)
    parser.add_argument("--assets-local-only", action="store_true", required=True)
    parser.add_argument("--cache-root", type=Path)
    parser.add_argument("--source-installer", type=Path)
    parser.add_argument("--cache-policy", choices=("prefer", "strict", "off"), default="prefer")
    parser.add_argument("--cache-observation-output", type=Path)
    args = parser.parse_args()
    need(args.output.absolute().is_relative_to(ROOT / "build")
         and args.candidate_root.absolute().is_relative_to(ROOT / "build"), "release.cpu_companion_outside_build")
    need((args.cache_root is None and args.source_installer is None) or args.cache_observation_output is not None,
         "release.cpu_cache_observation_required")
    if args.cache_observation_output:
        audit = plain(args.cache_observation_output.absolute())
        need(any(audit.is_relative_to(ROOT / name) for name in ("build", ".validation", ".tmp"))
             and not {part.casefold() for part in audit.relative_to(ROOT).parts} & {"data", "resource-data"}
             and audit.parent.is_dir() and not audit.exists()
             and not audit.is_relative_to(args.candidate_root.absolute()), "release.cpu_cache_observation_create_only_required")
    observation = {"schema_version": 1}
    try:
        result = create_companion(args.candidate_root, args.output, assets_local_only=args.assets_local_only,
                                  cache_root=args.cache_root, cache_policy=args.cache_policy, cache_observation=observation,
                                  source_installer=args.source_installer)
        observation.update(status="completed", archive_sha256=result["sha256"], archive_length=result["length"])
    except BaseException as error:
        code = str(error) if isinstance(error, ValueError) and str(error).startswith("release.") else "release.cpu_companion_build_failed"
        observation.update(status="failed", error_code=code)
        raise
    finally:
        if args.cache_observation_output:
            write_new_json(audit, observation)
    print(json.dumps(result, sort_keys=True))


if __name__ == "__main__":
    main()
