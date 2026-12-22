"""Inventory project outputs, reclaim reviewed artifacts, or run a workspace-local build."""
from __future__ import annotations

import argparse
from collections import defaultdict
from contextlib import ExitStack, contextmanager
from dataclasses import dataclass
from datetime import datetime, timezone
from fnmatch import fnmatchcase
import hashlib
import json
import math
import os
from pathlib import Path
import re
import shutil
import stat
import subprocess
import sys
import time
import uuid

ROOT = Path(__file__).resolve().parents[2]
POLICY = "architecture/workspace_artifact_retention.json"
RUNS = ".tmp/managed-runs"
DAY = 86400
GIB = 1024 ** 3
BUCKETS = {"build", ".validation", ".tmp", "target", "var", "dist", "artifacts", "work", ".work", ".cache"}
LEGACY_OUTPUTS = {".notebook-build", ".test-tmp", ".w01tmp", "logs", "test_output", ".ruff_cache", ".codex-test"}
INSTALLED_DEPENDENCIES = {"node_modules", ".pnpm-store"}
PROTECTED = {".git", ".codex", ".agents", "backups", "data", "runtime_state", "uploads",
             "channel-settings-backup", "resource-data", "third_party", "assets", "test-assets"}
MARKERS = {"data", "resource-data", "testdata", "user data", "identity", "identities", "pg_version",
           "webview", ".git", "receipt.json", "yichen-release-manifest.json"}
SCRATCH_HOLD = MARKERS | {"old-data", "backups", ".yu", "credentials", "backup-inventory.json",
                          "maintenance-journal.json", "active-release.json"}
PDB = re.compile(r"([a-zA-Z0-9_]+)-[0-9a-f]{16}\.pdb")
CARGO_INCREMENTAL = "target/debug/incremental"
SPECIAL_ARCHIVE_DESCRIPTOR = "build/p24s/build/delivery-a04/installer-program.json"
CARGO_CACHE_MARKERS = MARKERS | PROTECTED | {".owner", "owner", "owner.json", "artifact-owner.json",
    "manifest.json", "installer-program.json", "result.json", ".validation", ".cargo-lock"}
CARGO_CONSUMERS = {"cargo.exe", "rustc.exe", "rustdoc.exe", "link.exe", "rust-lld.exe", "lld-link.exe",
    "cl.exe", "clang.exe", "clang-cl.exe", "gcc.exe", "cmake.exe", "ninja.exe", "make.exe", "msbuild.exe",
    "devenv.exe", "windbg.exe", "windbgx.exe", "cdb.exe", "ntsd.exe", "gdb.exe", "lldb.exe",
    "lldb-dap.exe", "lldb-vscode.exe", "codelldb.exe", "opendebugad7.exe", "msvsmon.exe",
    "vsdebugconsole.exe"}
ZONE_D = {"slots": ".work/*", "managed-scratch": f"{RUNS}/*/scratch",
          "debug-target": "target/debug", "var-test": "var/test"}
SLOT_MARKER = ".disposable-slot.json"
SLOT_NAME = re.compile(r"[a-zA-Z0-9][a-zA-Z0-9_.-]{0,99}(?<!\.)")
DEVICE_NAME = re.compile(r"(?:con|prn|aux|nul|com[0-9]|lpt[0-9])(?:\..*)?", re.I)
TEST_PROCESS = re.compile(
    r"(?<![\w-])(?:pytest|py\.test|unittest|vitest|jest|mocha|ctest|nextest|"
    r"cargo(?:\.exe)?[\"']?\s+(?:\+\S+\s+)?test|playwright|dotnet(?:\.exe)?[\"']?\s+test|"
    r"(?:[\w-]+[-_])?(?:tests?|e2e)(?:[-_][\w-]+)?\.(?:exe|ps1|py|js|mjs))(?![\w-])"
)
DEBUGGERS = {"vsjitdebugger.exe", "x32dbg.exe", "x64dbg.exe", "debugger.exe"}
GIT_OVERRIDES = {"GIT_DIR", "GIT_WORK_TREE", "GIT_COMMON_DIR", "GIT_INDEX_FILE", "GIT_LITERAL_PATHSPECS",
                 "GIT_GLOB_PATHSPECS", "GIT_NOGLOB_PATHSPECS", "GIT_ICASE_PATHSPECS"}


def linked(info):
    return stat.S_ISLNK(info.st_mode) or bool(getattr(info, "st_file_attributes", 0) & 0x400)


def plain(root, p, *, directory):
    root = root.absolute()
    if not p.is_relative_to(root) or p == root or ".." in p.parts:
        raise ValueError("path outside workspace")
    for q in reversed(p.relative_to(root).parents):
        parent = root / q
        info = parent.lstat()
        if linked(info) or not stat.S_ISDIR(info.st_mode):
            raise ValueError("non-ordinary parent: " + str(parent))
    info = p.lstat()
    if linked(info) or not (stat.S_ISDIR if directory else stat.S_ISREG)(info.st_mode):
        raise ValueError("non-ordinary target: " + str(p))
    return info


def identity(st):
    return st.st_dev, st.st_ino, st.st_size, st.st_mtime_ns


def measure(path, *, skip_names=()):
    """Logical bytes only. Do not follow junctions, open files, or repair ACLs."""
    size = 0
    skipped = 0
    todo = [path]
    while todo:
        try:
            directory = todo.pop()
            info = os.lstat(directory)
            if linked(info) or not stat.S_ISDIR(info.st_mode):
                skipped += 1
                continue
            with os.scandir(directory) as entries:
                for e in entries:
                    try:
                        if e.name.casefold() in skip_names:
                            skipped += 1
                            continue
                        info = e.stat(follow_symlinks=False)
                        if linked(info):
                            skipped += 1
                        elif stat.S_ISDIR(info.st_mode):
                            todo.append(e.path)
                        elif stat.S_ISREG(info.st_mode):
                            size += info.st_size
                        else:
                            skipped += 1
                    except OSError:
                        skipped += 1
        except OSError:
            skipped += 1
    return size, skipped


@dataclass(frozen=True)
class Target:
    path: Path
    kind: str
    signature: tuple
    size: int | None
    digest: str = ""
    keep_reason: str = ""
    receipt_signature: tuple = ()
    tree_signature: str = ""


def ownership_record(root, path, info, limit):
    """Read a small, uniquely owned marker; never accept an alias or conflicting keys."""
    if info.st_nlink != 1:
        raise ValueError("hard-linked ownership record")
    if not 0 < info.st_size <= limit:
        raise ValueError("empty or oversize ownership record")
    with path.open("rb") as stream:
        opened = os.fstat(stream.fileno())
        if opened.st_nlink != 1 or identity(opened) != identity(info):
            raise ValueError("ownership record changed on open")
        raw = stream.read(limit + 1)
    after = plain(root, path, directory=False)
    if len(raw) != info.st_size or after.st_nlink != 1 or identity(after) != identity(info):
        raise ValueError("ownership record changed during inspection")

    def unique(pairs):
        entries = dict(pairs)
        if len(entries) != len(pairs):
            raise ValueError("duplicate ownership field")
        return entries

    try:
        record = json.loads(raw, object_pairs_hook=unique)
    except (ValueError, RecursionError):
        raise ValueError("invalid ownership record") from None
    if not isinstance(record, dict):
        raise ValueError("invalid ownership record")
    return record, hashlib.sha256(raw).hexdigest()


def closed_job(record, run_id):
    return (type(record.get("schema")) is int and record["schema"] == 1 and record.get("run") == run_id
            and type(record.get("exit")) is int and record.get("job_closed") is True)


def candidates(root, policy, now, issues):
    result = []
    protected = artifact_zones(policy) if "zones" in policy else []
    for name, expected in policy["retired_install_volumes"].items():
        if not re.fullmatch(r"[rv][0-9]+d[0-9]+", name) or name in policy["protected_builds"]:
            raise ValueError("invalid retirement policy: " + name)
        receipt = root / "build" / name / "installer-program.json"
        try:
            if plain(root, receipt, directory=False).st_size > 65536:
                raise ValueError("oversize descriptor")
            raw = receipt.read_bytes()
            if hashlib.sha256(raw).hexdigest() != expected:
                raise ValueError("retired descriptor changed")
            document = json.loads(raw)
            if document["kind"] != "installer_whole_program_archive" or document["program"]["format"] != "7zip_split_zip":
                raise ValueError("wrong artifact type")
            group = []
            for i, part in enumerate(document["program"]["parts"], 1):
                if part["name"] != f"program.zip.{i:03}" or not re.fullmatch("[0-9a-f]{64}", part["sha256"]):
                    raise ValueError("unexpected volume")
                path = receipt.parent / part["name"]
                try:
                    st = plain(root, path, directory=False)
                except FileNotFoundError:
                    continue
                if st.st_nlink != 1 or st.st_size != part["size_bytes"]:
                    raise ValueError("retired volume changed")
                group.append(Target(path, "retired-volume", identity(st), st.st_size, part["sha256"]))
            result.extend(group)
        except FileNotFoundError:
            pass
        except (OSError, KeyError, ValueError) as error:
            issues.append(f"{name}: {error}")
    deps = root / "target/debug/deps"
    try:
        plain(root, deps, directory=True)
        groups = defaultdict(list)
        for path in deps.glob("*.pdb"):
            match = PDB.fullmatch(path.name)
            if match:
                st = plain(root, path, directory=False)
                groups[match[1]].append((st.st_mtime_ns, path, st))
        for entries in groups.values():
            for _, path, st in sorted(entries, reverse=True)[policy["debug_symbols_keep_per_crate"]:]:
                if st.st_nlink == 1 and now - st.st_mtime >= policy["debug_symbol_min_age_days"] * DAY:
                    result.append(Target(path, "obsolete-debug-symbol", identity(st), st.st_size))
    except FileNotFoundError:
        pass
    except (OSError, ValueError) as error:
        issues.append(f"debug symbols: {error}")
    runs = root / RUNS
    if runs.exists():
        plain(root, runs, directory=True)
        for run in runs.iterdir():
            if not re.fullmatch("[0-9a-f]{32}", run.name):
                continue
            receipt = run / "result.json"
            scratch = run / "scratch"
            try:
                st = plain(root, receipt, directory=False)
                if st.st_nlink != 1 or st.st_size > 4096 or now - st.st_mtime < policy["scratch_min_age_days"] * DAY:
                    continue
                receipt_id = identity(st)
                record, digest = ownership_record(root, receipt, st, 4096)
                if not closed_job(record, run.name):
                    continue
                st = plain(root, scratch, directory=True)
                if now - st.st_mtime < policy["scratch_min_age_days"] * DAY:
                    continue
                # Preview the same retention checks as apply. A blocked tree is not a zero-byte cache.
                try:
                    if protected:
                        check_disposable_path(root, scratch, "managed-scratch", protected)
                    size, tree = tree_safe(root, scratch)
                    reason = "failed job requires review" if record["exit"] else ""
                except (OSError, ValueError) as error:
                    size, tree = None, ""
                    reason = str(error) if isinstance(error, ValueError) else "unreadable scratch"
                result.append(Target(scratch, "finished-scratch", identity(st), size,
                                     digest=digest, keep_reason=reason,
                                     receipt_signature=receipt_id, tree_signature=tree))
            except FileNotFoundError:
                pass
            except (OSError, ValueError) as error:
                issues.append(f"{run.name}: {error}")
    return sorted(result, key=lambda target: target.path)


def inventory_state(root, path, protected):
    parts = tuple(p.casefold() for p in path.relative_to(root).parts)
    for zone, rule, pattern in protected:
        if path_matches(parts, pattern):
            state = "pinned/keep" if len(parts) >= len(pattern) else "mixed-protected/keep"
            return {"state": state, "zone": zone, "reason": rule}
    if len(parts) == 2 and parts[0] == ".work":
        if not protected:
            return {"state": "invalid-slot/keep", "reason": "retention zones unavailable"}
        try:
            purge_metadata(root, path, "slots", protected, None)
        except (OSError, ValueError, RecursionError) as error:
            missing = str(error) == "slot marker missing"
            return {"state": "unmarked/keep" if missing else "invalid-slot/keep",
                    "reason": "slot marker missing" if missing else "invalid or unreadable slot or marker"}
        return {"state": "marked-slot/review", "zone": "D", "reason": "ownership marker only; not clearance"}
    return {"state": "review/keep"}


def catalog(root, policy, sizes):
    protected = artifact_zones(policy) if "zones" in policy else []
    for key in ("TEMP", "TMP", "TMPDIR", "CARGO_TARGET_DIR", "npm_config_cache", "PIP_CACHE_DIR", "YICHEN_HOST_FIXTURE_TEMP"):
        value = os.environ.get(key)
        if value:
            path = Path(value)
            yield {"environment": key, "location": str(path), "state":
                   "workspace-route" if path.is_absolute() and path.is_relative_to(root) and ".." not in path.parts
                   else "outside-or-relative/report-only"}
    for entry in sorted(root.iterdir()):
        try:
            info = entry.lstat()
        except OSError:
            yield {"path": entry.name, "state": "unreadable/keep"}
            continue
        if linked(info):
            yield {"path": entry.name, "state": "link/keep"}
            continue
        if not stat.S_ISDIR(info.st_mode):
            row = {"path": entry.name, "state": "root-file/keep"}
            if sizes and stat.S_ISREG(info.st_mode):
                row["logical_bytes"] = info.st_size
            yield row
            continue
        label = ("protected" if entry.name in PROTECTED else "managed/mixed" if entry.name in BUCKETS
                 else "tool-dependencies/keep" if entry.name in INSTALLED_DEPENDENCIES
                 else "legacy-review" if entry.name in LEGACY_OUTPUTS or entry.name.startswith((".tmp", ".g1", ".pytest", "tmp-"))
                 else "unregistered/keep")
        if entry.name not in BUCKETS:
            row = {"path": entry.name, **inventory_state(root, entry, protected)}
            if row["state"] == "review/keep" or label in {"protected", "tool-dependencies/keep"}:
                row["state"] = label
            if sizes and label in {"legacy-review", "tool-dependencies/keep"}:
                row["logical_bytes"], row["unmeasured"] = measure(entry)
            yield row
            continue
        try:
            children = sorted(entry.iterdir())
        except OSError:
            yield {"path": entry.name, "state": "unreadable/keep"}
            continue
        yield {"path": entry.name, "state": label}
        for path in children:
            try:
                info = path.lstat()
            except OSError:
                yield {"path": path.relative_to(root).as_posix(), "state": "unreadable/keep"}
                continue
            if linked(info):
                yield {"path": path.relative_to(root).as_posix(), "state": "link/keep"}
                continue
            row = {"path": path.relative_to(root).as_posix(), **inventory_state(root, path, protected)}
            if entry.name == ".validation" and stat.S_ISDIR(info.st_mode):
                ledger = path / "windows-test-closeout.json"
                try:
                    record = plain(root, ledger, directory=False)
                except FileNotFoundError:
                    pass
                except (OSError, ValueError):
                    row["closeout"] = "unreadable/keep"
                else:
                    row["closeout"] = "registered/review" if record.st_nlink == 1 else "linked/keep"
                    row["registration"] = ledger.relative_to(root).as_posix()
            if entry.name == "build" and path.name in policy["protected_builds"]:
                row["state"] = "pinned/keep"
            if sizes:
                row["logical_bytes"], row["unmeasured"] = measure(path) if stat.S_ISDIR(info.st_mode) else (info.st_size, 0)
            yield row


def active_processes():
    if os.name != "nt":
        raise ValueError("apply is supported only on the reviewed Windows host")
    ps = ("$ErrorActionPreference='Stop'; @(Get-CimInstance Win32_Process | "
          "Select-Object Name,ProcessId,ExecutablePath,CommandLine) | ConvertTo-Json -Compress")
    data = subprocess.run(["pwsh", "-NoProfile", "-Command", ps], check=True,
                          capture_output=True, encoding="utf-8").stdout
    rows = json.loads(data)
    if not isinstance(rows, list) or not rows:
        raise ValueError("process inventory unavailable")
    return rows


def compact_catalog(rows):
    groups = defaultdict(int)
    for row in rows:
        if "environment" in row or "closeout" in row or row["state"] == "pinned/keep":
            yield row
        else:
            parent, sep, _ = row["path"].partition("/")
            groups[(parent if sep else ".", row["state"])] += 1
    for (parent, state), count in sorted(groups.items()):
        yield {"scope": parent, "state": state, "listed_entries": count}


def busy(target, rows, root):
    rel = target.path.relative_to(root).as_posix().lower()
    scope = rel if target.kind == "finished-scratch" else rel.rsplit("/", 1)[0]
    if target.kind == "finished-scratch":
        scope = scope.rsplit("/", 1)[0]
    for row in rows:
        if row["ProcessId"] == os.getpid():
            continue
        name = row["Name"].lower()
        if target.kind == "cargo-incremental" and name in CARGO_CONSUMERS:
            return True
        if target.kind == "obsolete-debug-symbol" and name in {"cargo.exe","rustc.exe","link.exe","rust-lld.exe","lld-link.exe","devenv.exe","windbg.exe"}:
            return True
        if target.kind == "retired-volume" and name in {"7z.exe","7za.exe","yichen-updater.exe","yichen-isolated-setup.exe"}:
            return True
        location = (str(row.get("ExecutablePath") or "") + " " + str(row.get("CommandLine") or "")).replace("\\", "/").lower()
        if scope in location:
            return True
    return False


def tree_safe(root, folder):
    """Bind membership and metadata without opening a scratch payload."""
    pending, size = [folder], 0
    signature = hashlib.sha256()
    while pending:
        base = pending.pop()
        plain(root, base, directory=True)
        for child in sorted(base.iterdir()):
            if child.name.casefold() in SCRATCH_HOLD:
                raise ValueError("retained marker in scratch")
            info = child.lstat()
            if linked(info):
                raise ValueError("non-ordinary entry in scratch")
            if stat.S_ISDIR(info.st_mode):
                pending.append(child)
            elif stat.S_ISREG(info.st_mode) and info.st_nlink == 1:
                size += info.st_size
            else:
                raise ValueError("non-ordinary or hard-linked entry in scratch")
            row = (child.relative_to(folder).as_posix(), info.st_mode, identity(info))
            signature.update(json.dumps(row, ensure_ascii=True).encode("ascii") + b"\n")
    return size, signature.hexdigest()


def remove(root, target):
    if target.keep_reason:
        raise ValueError(target.keep_reason)
    directory = target.kind == "finished-scratch"
    info = plain(root, target.path, directory=directory)
    if identity(info) != target.signature or (not directory and info.st_nlink != 1):
        raise ValueError("identity or contents changed after inventory")
    if directory:
        receipt = plain(root, target.path.parent / "result.json", directory=False)
        if (identity(receipt) != target.receipt_signature or receipt.st_nlink != 1
                or ownership_record(root, target.path.parent / "result.json", receipt, 4096)[1] != target.digest):
            raise ValueError("job receipt changed after inventory")
        if (tree_safe(root, target.path) != (target.size, target.tree_signature)
                or identity(plain(root, target.path, directory=True)) != target.signature):
            raise ValueError("scratch contents changed after inventory")
        shutil.rmtree(target.path)
    else:
        if target.digest:
            with target.path.open("rb") as stream:
                if hashlib.file_digest(stream, "sha256").hexdigest() != target.digest:
                    raise ValueError("volume no longer matches retained receipt")
        after = plain(root, target.path, directory=False)
        if identity(after) != target.signature or after.st_nlink != 1:
            raise ValueError("target changed before delete")
        target.path.unlink()


def canonical_plain(root, path, *, directory):
    info = plain(root, path, directory=directory)
    if path.resolve(strict=True) != path:
        raise ValueError("noncanonical path: " + str(path))
    return info


def valid_slot_name(name):
    return bool(SLOT_NAME.fullmatch(name)) and not DEVICE_NAME.fullmatch(name)


def artifact_zones(policy):
    zones = policy.get("zones")
    if not isinstance(zones, dict) or zones.get("D") != ZONE_D:
        raise ValueError("missing or invalid Zone D policy")
    protected = []
    for zone in ("A", "B", "C"):
        paths = zones.get(zone)
        if not isinstance(paths, list) or not paths:
            raise ValueError(f"missing or invalid Zone {zone} policy")
        for path in paths:
            if not isinstance(path, str) or not re.fullmatch(r"[\w.*-]+(?:/[\w.*-]+)*", path, re.ASCII):
                raise ValueError(f"invalid Zone {zone} path")
            parts = tuple(path.casefold().split("/"))
            if any(part in {".", ".."} for part in parts) or (zone != "C" and "*" in path):
                raise ValueError(f"invalid Zone {zone} path: {path}")
            protected.append((zone, path, parts))
    return protected


def path_matches(parts, pattern):
    return all(fnmatchcase(part, rule) for part, rule in zip(parts, pattern))


def check_disposable_path(root, path, kind, protected):
    info = plain(root, path, directory=True)
    resolved = path.resolve(strict=True)
    if resolved == root or not resolved.is_relative_to(root):
        raise ValueError("resolved path outside workspace")
    if resolved != path:
        raise ValueError("noncanonical Zone D target")
    parts = tuple(part.casefold() for part in resolved.relative_to(root).parts)
    pattern = ZONE_D[kind].split("/")
    if len(parts) != len(pattern) or not path_matches(parts, pattern):
        raise ValueError("not a whitelisted Zone D target")
    for zone, rule, pattern in protected:
        if path_matches(parts, pattern):
            raise ValueError(f"overlaps protected Zone {zone}: {rule}")
    return info


def create_slot(root, policy, name, owner, purpose):
    if not valid_slot_name(name):
        raise ValueError("invalid slot name")
    root = root.resolve()
    protected = artifact_zones(policy)
    path = root / ".work" / name
    # Check ownership before creating even the parent directory.
    parts = (".work", name.casefold())
    if any(path_matches(parts, pattern) for _, _, pattern in protected):
        raise ValueError("slot overlaps a protected zone")
    path.parent.mkdir(exist_ok=True)
    canonical_plain(root, path.parent, directory=True)
    path.mkdir()  # Do not adopt or overwrite a pre-existing directory.
    check_disposable_path(root, path, "slots", protected)
    with (path / SLOT_MARKER).open("x", encoding="utf-8") as marker:
        json.dump({"schema": 1, "slot": name, "owner": owner, "purpose": purpose,
                   "created_at_utc": datetime.now(timezone.utc).isoformat()}, marker)
        marker.write("\n")
    print(path)
    return 0


def purge_targets(root, scopes):
    for kind, pattern in ZONE_D.items():
        if kind not in scopes:
            continue
        parent, sep, suffix = pattern.partition("/*")
        if not sep:
            yield root / pattern, kind, None
            continue
        folder = root / parent
        try:
            canonical_plain(root, folder, directory=True)
            with os.scandir(folder) as entries:
                children = sorted(entry.name for entry in entries
                                  if entry.is_dir(follow_symlinks=False) or entry.is_symlink()
                                  or getattr(entry, "is_junction", lambda: False)())
        except FileNotFoundError:
            continue
        except (OSError, ValueError) as error:
            yield folder, kind, str(error)
            continue
        for child in children:
            yield folder / child / suffix.lstrip("/"), kind, None


def purge_metadata(root, path, kind, protected, cutoff):
    info = check_disposable_path(root, path, kind, protected)
    stamps = [identity(info)]
    newest = info.st_mtime
    if kind in {"slots", "managed-scratch"}:
        marker = path / SLOT_MARKER if kind == "slots" else path.parent / "result.json"
        try:
            record_stat = plain(root, marker, directory=False)
        except FileNotFoundError:
            raise ValueError("slot marker missing" if kind == "slots" else "job receipt missing") from None
        record, digest = ownership_record(root, marker, record_stat, 16384)
        if kind == "slots":
            if (type(record.get("schema")) is not int or record["schema"] != 1
                    or record.get("slot") != path.name or not valid_slot_name(path.name)
                    or any(not isinstance(record.get(key), str) for key in ("owner", "purpose", "created_at_utc"))):
                raise ValueError("invalid slot marker")
        elif record.get("job_closed") is not True:
            raise ValueError("job not closed")
        elif (re.fullmatch("[0-9a-f]{32}", path.parent.name) or record.keys() & {"schema", "run", "exit"}):
            # Keep legacy named closed fixtures distinct from managed v1 jobs.
            if not closed_job(record, path.parent.name):
                raise ValueError("invalid managed job receipt")
            if record["exit"] != 0:
                raise ValueError("failed job requires review")
        stamps.append((identity(record_stat), digest))
        newest = max(newest, record_stat.st_mtime)
    if cutoff is not None and newest > cutoff:
        raise ValueError("below minimum age")
    return tuple(stamps)


def directory_delete_probe():
    if os.name != "nt":
        return lambda path: None
    import ctypes
    from ctypes import wintypes

    kernel = ctypes.WinDLL("kernel32", use_last_error=True)
    open_directory = kernel.CreateFileW
    open_directory.argtypes = [wintypes.LPCWSTR, wintypes.DWORD, wintypes.DWORD, wintypes.LPVOID,
                               wintypes.DWORD, wintypes.DWORD, wintypes.HANDLE]
    open_directory.restype = wintypes.HANDLE
    close = kernel.CloseHandle
    close.argtypes = [wintypes.HANDLE]
    close.restype = wintypes.BOOL
    invalid = ctypes.c_void_p(-1).value

    def check(path):
        name = os.fspath(path)
        if not name.startswith("\\\\?\\"):
            name = "\\\\?\\UNC\\" + name[2:] if name.startswith("\\\\") else "\\\\?\\" + name
        # Ask for DELETE access, not delete-on-close. This detects a process
        # holding a directory without delete sharing, even from an unrelated argv.
        handle = open_directory(name, 0x10000, 7, None, 3, 0x02200000, None)
        if handle == invalid:
            error = ctypes.get_last_error()
            message = "busy directory" if error in {32, 33} else ctypes.FormatError(error).strip()
            raise OSError(0, message, os.fspath(path), error)
        close(handle)

    return check


def purge_size(path, check_directory):
    """Measure and validate the same tree in one pass, without opening payloads."""
    size = 0
    pending = [path]
    while pending:
        folder = pending.pop()
        info = os.lstat(folder)
        if linked(info) or not stat.S_ISDIR(info.st_mode):
            raise ValueError(f"non-ordinary directory: {folder}")
        check_directory(folder)
        with os.scandir(folder) as entries:
            for entry in entries:
                info = entry.stat(follow_symlinks=False)
                if linked(info):
                    raise ValueError(f"reparse point or symlink: {entry.path}")
                if stat.S_ISDIR(info.st_mode):
                    pending.append(entry.path)
                elif stat.S_ISREG(info.st_mode):
                    size += info.st_size
                else:
                    raise ValueError(f"non-ordinary entry: {entry.path}")
    return size


def purge_busy(root, path, kind, rows):
    scope = path.parent if kind == "managed-scratch" else path
    relative = scope.relative_to(root).as_posix().casefold()
    needle = re.compile(r"(?<![\w.-])" + re.escape(relative) + r"(?=$|[/\s\"';,])")
    for row in rows:
        if row["ProcessId"] == os.getpid():
            continue
        original_name = row["Name"].casefold()
        name = original_name if original_name.endswith(".exe") else original_name + ".exe"
        command = (row.get("CommandLine") or "").replace("\\", "/").casefold()
        executable = (row.get("ExecutablePath") or "").replace("\\", "/").casefold()
        if (needle.search(command) or needle.search(executable)
                or kind == "debug-target" and (name in CARGO_CONSUMERS or name in DEBUGGERS)
                or kind == "var-test" and (TEST_PROCESS.search(name + " " + command)
                                          or "/target/debug/deps/" in executable)):
            return f"active process: {name} (PID {row['ProcessId']})"
    return None


def purge_processes():
    rows = active_processes()
    if (not rows or any(not isinstance(row, dict) or type(row.get("ProcessId")) is not int
                        or not isinstance(row.get("Name"), str)
                        or any(row.get(key) is not None and not isinstance(row[key], str)
                               for key in ("CommandLine", "ExecutablePath")) for row in rows)):
        raise ValueError("invalid process inventory")
    return rows


def purge_tracked(root):
    try:
        (root / ".git").lstat()
    except FileNotFoundError:
        return set()
    git_env = {key: value for key, value in os.environ.items() if key.upper() not in GIT_OVERRIDES}
    raw = subprocess.check_output(["git", "ls-files", "-z", "--", ".work", ".tmp", "target", "var"],
                                  cwd=root, env=git_env)
    return {name.decode("utf-8", errors="surrogateescape").casefold() for name in raw.split(b"\0") if name}


def retry_readonly(root, target, function, filename, exc_info):
    error = exc_info[1]
    path = Path(filename)
    if (not isinstance(error, PermissionError) or function not in {os.unlink, os.rmdir}
            or not path.is_relative_to(target)):
        raise error
    directory = function is os.rmdir
    info = canonical_plain(root, path, directory=directory)
    if info.st_mode & stat.S_IWRITE or (not directory and info.st_nlink != 1):
        raise error
    path.chmod(info.st_mode | stat.S_IWRITE)
    function(path)


def named_slots(root, names, protected, cutoff):
    if (not names or not all(valid_slot_name(name) for name in names)
            or len({name.casefold() for name in names}) != len(names)):
        raise ValueError("expected distinct exact slot names")
    # Reject the entire selection before deletion on a missing, protected or
    # noncanonical name. Retain the ownership stamps while other slots are scanned.
    candidates = {path.name: path for path, _, error in purge_targets(root, {"slots"}) if not error}
    if not all(name in candidates for name in names):
        raise ValueError("named slot missing or spelling differs")
    return {candidates[name]: purge_metadata(root, candidates[name], "slots", protected, cutoff)
            for name in names}


def purge(root, policy, scopes, min_age_hours, apply, slot_names=None):
    root = root.resolve()
    protected = artifact_zones(policy)
    before = shutil.disk_usage(root).free
    cutoff = time.time() - min_age_hours * 3600 if min_age_hours else None
    if slot_names is not None and scopes != {"slots"}:
        raise ValueError("named slots cannot include other scopes")
    selected = named_slots(root, slot_names, protected, cutoff) if slot_names is not None else None
    targets = (purge_targets(root, scopes) if selected is None else
               ((path, "slots", None) for path in selected))
    tracked = purge_tracked(root)
    check_directory = directory_delete_probe()
    processes = None
    count = size = skipped = failed = 0
    print(f"Purge {'apply' if apply else 'preview (no deletion)'}")
    print(f"{'Targets':<63} {'Logical GiB':>12}  Status")
    for path, kind, discovery_error in targets:
        label = path.relative_to(root).as_posix()
        try:
            if discovery_error:
                raise ValueError(discovery_error)
            try:
                signature = purge_metadata(root, path, kind, protected, cutoff)
            except FileNotFoundError:
                if selected is not None:
                    raise ValueError("named slot disappeared") from None
                continue
            if selected is not None and selected[path] != signature:
                raise ValueError("named slot ownership changed")
            folded = label.casefold()
            if any(p == folded or p.startswith(folded + "/") or folded.startswith(p + "/") for p in tracked):
                raise ValueError("tracked path in or above target")
            if processes is None:
                processes = purge_processes()
            reason = purge_busy(root, path, kind, processes)
            if reason:
                raise ValueError(reason)
            measured = purge_size(path, check_directory)
            if apply:
                # Refresh after the potentially long scan, then revalidate the target and receipt.
                reason = purge_busy(root, path, kind, purge_processes())
                if reason:
                    raise ValueError(reason)
                if purge_metadata(root, path, kind, protected, cutoff) != signature:
                    raise ValueError("target changed after inventory")
                try:
                    shutil.rmtree(path, onerror=lambda f, p, e: retry_readonly(root, path, f, p, e))
                except OSError:
                    failed += 1
                    raise
            count += 1
            size += measured
            print(f"{label:<63} {measured / GIB:>12.6f}  {'deleted' if apply else 'eligible'}")
        except (OSError, ValueError, subprocess.SubprocessError) as error:
            skipped += 1
            print(f"{label:<63} {'-':>12}  skipped: {error}")
            if selected is not None:
                break
    after = shutil.disk_usage(root).free
    print(f"Targets: {count} | Logical GiB: {size / GIB:.6f} ({size:,} bytes) | "
          f"Drive Free Before vs. After: {before / GIB:.3f} -> {after / GIB:.3f} GiB | Skipped: {skipped}")
    return int(bool(failed or (selected is not None and skipped)))


def nonnegative_hours(value):
    hours = float(value)
    if not math.isfinite(hours) or hours < 0:
        raise argparse.ArgumentTypeError("age must be finite and non-negative")
    return hours


@contextmanager
def cargo_debug_lock(root):
    if os.name != "nt":
        raise ValueError("Cargo incremental apply is supported only on Windows")
    import ctypes
    from ctypes import wintypes
    import msvcrt

    path = (root / CARGO_INCREMENTAL).with_name(".cargo-lock")
    expected = canonical_plain(root, path, directory=False)
    if expected.st_nlink != 1:
        raise ValueError("Cargo lock has multiple hard links")
    kernel = ctypes.WinDLL("kernel32", use_last_error=True)
    lock, unlock = kernel.LockFile, kernel.UnlockFile
    for operation in (lock, unlock):
        operation.argtypes = [wintypes.HANDLE] + [wintypes.DWORD] * 4
        operation.restype = wintypes.BOOL
    with path.open("rb", buffering=0) as stream:
        if not identity(expected) == identity(os.fstat(stream.fileno())) == identity(plain(root, path, directory=False)):
            raise ValueError("Cargo lock changed while opening")
        handle = msvcrt.get_osfhandle(stream.fileno())
        # LockFile is exclusive and nonblocking; this overlaps Cargo's whole-file LockFileEx.
        span = (0, 0, 0xFFFFFFFF, 0xFFFFFFFF)
        if not lock(handle, *span):
            raise ctypes.WinError(ctypes.get_last_error())
        try:
            yield
        finally:
            unlock(handle, *span)


def inspect_cargo_incremental(root, path):
    info = canonical_plain(root, path, directory=True)
    git_env = {key: value for key, value in os.environ.items() if key.upper() not in GIT_OVERRIDES}
    tracked = subprocess.check_output(["git", "ls-files", "-z", "--", ":(icase,literal)target"],
                                      cwd=root, env=git_env)
    for raw in filter(None, tracked.split(b"\0")):
        name = raw.decode("utf-8", errors="surrogateescape").casefold()
        if name == CARGO_INCREMENTAL or name.startswith(CARGO_INCREMENTAL + "/") or CARGO_INCREMENTAL.startswith(name + "/"):
            raise ValueError("tracked path in or above Cargo cache: " + name)
    size = 0
    todo = [path]
    while todo:
        with os.scandir(todo.pop()) as entries:
            for entry in entries:
                if entry.name.rstrip(" .").casefold() in CARGO_CACHE_MARKERS:
                    raise ValueError("retained marker in Cargo cache: " + entry.path)
                st = entry.stat(follow_symlinks=False)
                if linked(st) or not (stat.S_ISDIR(st.st_mode) or stat.S_ISREG(st.st_mode)):
                    raise ValueError("non-ordinary entry in Cargo cache: " + entry.path)
                if stat.S_ISDIR(st.st_mode):
                    todo.append(entry.path)
                else:
                    size += st.st_size
    return Target(path, "cargo-incremental", identity(info), size)


def append_cleanup_receipt(stream, record):
    print(json.dumps(record, ensure_ascii=True), file=stream, flush=True)
    os.fsync(stream.fileno())


def verify_split_source(pins, folder, archive):
    aggregate = hashlib.sha256()
    for part in archive["parts"]:
        path = folder / part["name"]
        pins.pin(path, directory=False)
        before = pins.opened_identity(path)
        if before[2] != part["size_bytes"]:
            raise ValueError("retained split volume size changed: " + part["name"])
        digest = hashlib.sha256()
        with pins.stream(path) as stream:
            while block := stream.read(1024 * 1024):
                digest.update(block)
                aggregate.update(block)
        if pins.opened_identity(path) != before or digest.hexdigest() != part["sha256"]:
            raise ValueError("retained split volume changed: " + part["name"])
    if aggregate.hexdigest() != archive["sha256"]:
        raise ValueError("retained volumes do not reconstruct the exact staged archive")


def clean_reviewed_upgrade_archives(root, policy, apply, *, process_reader=None):
    from tools.dev import workspace_duplicate_runtimes as runtime

    rows, issues = [], []
    before = shutil.disk_usage(root).free
    receipt_path = None
    with ExitStack() as stack:
        journal = None
        try:
            runtime.require(not apply or os.name == "nt", "staged archive apply requires Windows deletion handles")
            runtime.require(root.resolve(strict=True) == root, "noncanonical workspace root")
            policy = policy["reviewed_special_predecessor_staging"]
            source = root / SPECIAL_ARCHIVE_DESCRIPTOR
            canonical_plain(root, source, directory=False)
            pins = stack.enter_context(runtime.Pins(root))
            raw = runtime.read_pinned(pins, source, 65536)
            runtime.require(hashlib.sha256(raw).hexdigest() == policy["descriptor_sha256"], "retained descriptor changed")
            descriptor = runtime.unique_json(raw)
            archive = descriptor["program"]
            runtime.require(descriptor["kind"] == "installer_whole_program_archive" and descriptor["version"] == "0.1.8"
                            and archive["format"] == "7zip_split_zip" and archive["name"] == "program.zip"
                            and runtime.HEX.fullmatch(archive["sha256"]), "wrong retained archive type")
            parts = archive["parts"]
            runtime.require(bool(parts) and all(part["name"] == f"program.zip.{i:03}"
                            and type(part["size_bytes"]) is int and part["size_bytes"] > 0 and runtime.HEX.fullmatch(part["sha256"])
                            for i, part in enumerate(parts, 1)) and sum(p["size_bytes"] for p in parts) == archive["size_bytes"],
                            "invalid retained split volume inventory")
            scopes, tokens, targets = [], [], []
            for fixture, cold_receipt in policy["cold_fixture_receipts"].items():
                runtime.require(re.fullmatch(r"r[0-9]+u-s[0-9]+", fixture), "unreviewed staging scope")
                scope = root / ".validation" / fixture
                path = scope / "w/o/archive-staging/assembled-program.zip"
                row = {"path": path.relative_to(root).as_posix(), "state": "missing", "bytes": 0}
                rows.append(row)
                try:
                    canonical_plain(root, path, directory=False)
                except FileNotFoundError:
                    continue
                row["state"] = "checking/keep"
                original = runtime.read_pinned(pins, scope / "e/receipt.json", runtime.MAX_MANIFEST)
                runtime.require(hashlib.sha256(original).hexdigest() == cold_receipt, "cold fixture receipt changed: " + fixture)
                tokens.extend(runtime.cold_upgrade_profiles(runtime.unique_json(original), "special", "baseline",
                                                            descriptor["build_id"], descriptor["manifest_sha256"]))
                runtime.require(runtime.read_pinned(pins, path.with_name("installer-program.json"), 65536) == raw,
                                "staging descriptor is not the retained original: " + fixture)
                pins.pin(path, directory=False, delete=apply)
                size = pins.opened_identity(path)[2]
                runtime.require(size == archive["size_bytes"], "staged archive size changed: " + fixture)
                row.update(state="candidate/unhashed", bytes=size)
                scopes.append(scope)
                targets.append((path, row))
            if apply and targets:
                runtime.assert_untracked(root, [path for path, _ in targets])
                evidence = root / ".validation"
                canonical_plain(root, evidence, directory=True)
                receipt_path = evidence / ("upgrade-archive-reclaim-" + uuid.uuid4().hex + ".jsonl")
                journal = stack.enter_context(receipt_path.open("x", encoding="utf-8"))
                append_cleanup_receipt(journal, {"schema": 1, "event": "started", "drive_free_before_bytes": before,
                    "targets": rows, "retained_descriptor": SPECIAL_ARCHIVE_DESCRIPTOR,
                    "retained_descriptor_sha256": policy["descriptor_sha256"], "archive_sha256": archive["sha256"]})
                print(json.dumps({"upgrade_archive_receipt": str(receipt_path)}), flush=True)
                activity = runtime.Activity([], root, process_reader, guard=lambda observed: runtime.assert_idle(observed, root, scopes, tokens))
                activity.check()
                verify_split_source(pins, source.parent, archive)
                for path, _ in targets:
                    pins.hash(path, archive["size_bytes"], archive["sha256"])
                for path, row in targets:
                    activity.check()
                    pins.unlink(path)
                    row["state"] = "deleted/archive-copy-only"
                    append_cleanup_receipt(journal, {"schema": 1, "event": "deleted", **row})
        except (OSError, ValueError, KeyError, TypeError, subprocess.SubprocessError, KeyboardInterrupt) as error:
            issues.append(str(error) or type(error).__name__)
        after = shutil.disk_usage(root).free
        if journal:
            append_cleanup_receipt(journal, {"schema": 1, "event": "outcome", "drive_free_after_bytes": after,
                                             "targets": rows, "issues": issues})
    for row in rows:
        print(json.dumps(row))
    print(json.dumps({"mode": "apply" if apply else "plan", "issues": issues, "receipt": str(receipt_path) if receipt_path else None,
                      "logical_bytes_deleted": sum(row["bytes"] for row in rows if row["state"] == "deleted/archive-copy-only"),
                      "drive_free_change_bytes": after - before}))
    return int(bool(issues))


def clean_cargo_incremental(root, apply):
    path = root / CARGO_INCREMENTAL
    before = shutil.disk_usage(root).free
    row = {"path": CARGO_INCREMENTAL, "kind": "cargo-incremental", "state": "missing", "bytes": 0}
    issues = []
    deleting = False
    receipt_path = None
    receipt = None
    with ExitStack() as stack:
        try:
            if not root.is_absolute() or ".." in root.parts or root.resolve(strict=True) != root:
                raise ValueError("noncanonical workspace root")
            try:
                canonical_plain(root, path, directory=True)
            except FileNotFoundError:
                pass
            else:
                if apply:
                    evidence = root / ".validation"
                    evidence.mkdir(exist_ok=True)
                    canonical_plain(root, evidence, directory=True)
                    receipt_path = evidence / ("cargo-incremental-" + uuid.uuid4().hex + ".jsonl")
                    receipt = stack.enter_context(receipt_path.open("x", encoding="utf-8"))
                    append_cleanup_receipt(receipt, {"schema": 1, "event": "started", "absolute_path": str(path),
                                                     "drive_free_before_bytes": before})
                    print(json.dumps({"cargo_incremental_receipt": str(receipt_path)}), flush=True)
                    stack.enter_context(cargo_debug_lock(root))
                else:
                    canonical_plain(root, path.with_name(".cargo-lock"), directory=False)
                target = inspect_cargo_incremental(root, path)
                row.update(state="eligible", bytes=target.size)
                if apply:
                    if busy(target, active_processes(), root):
                        raise ValueError("active Cargo, compiler, build or debug process")
                    if target.signature != identity(canonical_plain(root, path, directory=True)):
                        raise ValueError("Cargo cache changed after inspection")
                    deleting = True
                    shutil.rmtree(path)
                    row["state"] = "deleted"
        except (OSError, ValueError, subprocess.SubprocessError, KeyboardInterrupt) as error:
            row["state"] = "failed/keep-remainder" if deleting else "blocked/keep"
            issues.append(str(error) or type(error).__name__)
        after = shutil.disk_usage(root).free
        if receipt is not None:
            try:
                append_cleanup_receipt(receipt, {"schema": 1, "event": "outcome", **row,
                                                 "drive_free_after_bytes": after, "issues": issues})
            except OSError as error:
                issues.append(f"receipt could not record outcome: {error}")
    print(json.dumps(row))
    print(json.dumps({"mode": "apply" if apply else "plan", "deleted_items": int(row["state"] == "deleted"),
                      "eligible_logical_GiB": round(row["bytes"] / GIB, 3),
                      "drive_free_change_GiB": round((after - before) / GIB, 3), "duplicate_run": None,
                      "cargo_incremental_run": {"receipt": str(receipt_path) if receipt else None,
                                                "status": row["state"]} if apply else None,
                      "issues": issues}))
    return int(bool(issues))


def run_local(root, command):
    if command[:1] == ["--"]:
        command = command[1:]
    if not command:
        raise ValueError("missing build/test command")
    for p in (root / ".tmp", root / RUNS, root / ".cache", root / ".cache/npm", root / ".cache/pip", root / "target"):
        p.mkdir(exist_ok=True)
        plain(root, p, directory=True)
    run = root / RUNS / uuid.uuid4().hex
    run.mkdir()
    scratch = run / "scratch"
    scratch.mkdir()
    outputs = {name: str(scratch) for name in ("TEMP","TMP","TMPDIR")}
    outputs.update(CARGO_TARGET_DIR=str(root / "target"), PYTHONPYCACHEPREFIX=str(scratch / "pycache"),
                   npm_config_cache=str(root / ".cache/npm"), PIP_CACHE_DIR=str(root / ".cache/pip"),
                   YICHEN_ARTIFACT_OUTPUT=str(scratch), YICHEN_ARTIFACT_EVIDENCE=str(run / "evidence"))
    (run / "evidence").mkdir()
    owned = {name.casefold() for name in outputs}
    env = {key: val for key, val in os.environ.items() if key.casefold() not in owned}
    env.update(outputs)
    print("Managed run:", run, flush=True)
    if os.name != "nt":
        code = subprocess.run(command, cwd=root, env=env, check=False).returncode
        job_closed = False
    else:
        sys.path.insert(0, str(ROOT))
        from core.shared.local_llm.windows_process import WindowsKillOnCloseJob
        # The relay cannot start the command before it is inside the job.
        job = WindowsKillOnCloseJob()
        try:
            with subprocess.Popen([sys.executable, "-B", __file__, "_relay", *command],
                                  stdin=subprocess.PIPE, cwd=root, env=env) as child:
                try:
                    job.assign(child)
                except BaseException:
                    child.stdin.close()
                    raise
                child.communicate(b"Y")
                code = child.returncode
        finally:
            job.close()
        job_closed = True
    with (run / "result.json").open("x", encoding="utf-8") as out:
        json.dump({"schema": 1, "run": run.name, "exit": code, "job_closed": job_closed}, out)
    return code


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    commands = parser.add_subparsers(dest="action", required=True)
    ls = commands.add_parser("list")
    ls.add_argument("--sizes", action="store_true", help="measure logical sizes, do not open files or follow links")
    ls.add_argument("--details", action="store_true", help="show each inventoried path instead of grouping by scope")
    clean = commands.add_parser("clean")
    clean.add_argument("--apply", action="store_true", help="delete eligible items (default: plan only)")
    scope = clean.add_mutually_exclusive_group()
    scope.add_argument("--duplicates", action="store_true", help="include fully verified retired fixture runtime copies")
    scope.add_argument("--cargo-incremental", action="store_true", help="only reclaim the workspace debug incremental cache")
    scope.add_argument("--reviewed-upgrade-archives", action="store_true", help="only reclaim reviewed, independently verified 0.1.8 staging ZIP copies")
    commands.add_parser("run").add_argument("command", nargs=argparse.REMAINDER)
    slot = commands.add_parser("slot", help="create a marked disposable work directory")
    slot.add_argument("name")
    slot.add_argument("--owner", default="")
    slot.add_argument("--purpose", default="")
    purge_cli = commands.add_parser("purge", help="measure or remove whitelisted disposable trees")
    purge_cli.add_argument("--slot-name", action="append", help="only this exact slot (repeatable, no other scopes)")
    for kind, pattern in ZONE_D.items():
        purge_cli.add_argument(f"--{kind}", action="store_true", help=f"include {pattern}")
    purge_cli.add_argument("--all-disposable", action="store_true", help="include all scopes (also the default)")
    purge_cli.add_argument("--min-age-hours", type=nonnegative_hours, default=0)
    purge_cli.add_argument("--apply", action="store_true", help="delete eligible targets (default: preview only)")
    args = parser.parse_args()
    if args.action == "run":
        return run_local(ROOT, args.command)
    if args.action == "clean" and args.cargo_incremental:
        return clean_cargo_incremental(ROOT, args.apply)
    policy = json.loads((ROOT / POLICY).read_text(encoding="utf-8"))
    if args.action in {"slot", "purge"}:
        try:
            if args.action == "slot":
                return create_slot(ROOT, policy, args.name, args.owner, args.purpose)
            scopes = {kind for kind in ZONE_D if getattr(args, kind.replace("-", "_"))}
            if args.slot_name is not None:
                if scopes or args.all_disposable:
                    raise ValueError("--slot-name cannot be combined with scope switches")
                return purge(ROOT, policy, {"slots"}, args.min_age_hours, args.apply, args.slot_name)
            return purge(ROOT, policy, set(ZONE_D) if args.all_disposable or not scopes else scopes,
                         args.min_age_hours, args.apply)
        except (OSError, ValueError, subprocess.SubprocessError) as error:
            print(f"{args.action}: {error}", file=sys.stderr)
            return 1
    if args.action == "clean" and args.reviewed_upgrade_archives:
        sys.path.insert(0, str(ROOT))
        return clean_reviewed_upgrade_archives(ROOT, policy, args.apply)
    issues = []
    eligible = candidates(ROOT, policy, time.time(), issues)
    duplicates = []
    if args.action == "list" or getattr(args, "duplicates", False):
        import workspace_duplicate_runtimes as duplicate_tool
        duplicates = duplicate_tool.list_candidates(root=ROOT)
        for row in duplicates:
            print(json.dumps(row, default=str, ensure_ascii=True))
    if args.action == "list":
        inventory = catalog(ROOT, policy, args.sizes)
        for row in inventory if args.details or args.sizes else compact_catalog(inventory):
            print(json.dumps(row, ensure_ascii=True))
    apply = args.action == "clean" and args.apply
    before = shutil.disk_usage(ROOT).free
    rows = active_processes() if apply else []
    tracked = subprocess.check_output(["git", "ls-files", "-z", "--", "build", "target", RUNS], cwd=ROOT)
    tracked = {p.decode("utf-8").casefold() for p in tracked.split(b"\0") if p}
    removed = 0
    eligible_bytes = 0
    duplicate_run = None
    for target in eligible:
        path = target.path.relative_to(ROOT).as_posix()
        state = "eligible"
        if target.keep_reason:
            state = "blocked/keep"
        elif any(p == path.casefold() or p.startswith(path.casefold() + "/") for p in tracked):
            state = "tracked/keep"
        elif apply and busy(target, rows, ROOT):
            state = "active/keep"
        elif apply:
            try:
                remove(ROOT, target)
                state = "deleted"
                removed += 1
            except (OSError, ValueError) as error:
                state = "failed/keep-remainder"
                issues.append(f"{path}: {error}")
        if state in {"eligible", "deleted"}:
            eligible_bytes += target.size
        row = {"path": path, "kind": target.kind, "state": state, "bytes": target.size}
        if target.keep_reason:
            row["reason"] = target.keep_reason
        print(json.dumps(row))
    if apply and args.duplicates:
        ids = [row["pair_id"] for row in duplicates if row.get("status") == "candidate"]
        if ids:
            plain(ROOT, ROOT / ".tmp", directory=True)
            evidence = ROOT / ".tmp" / ("runtime-reclamation-" + uuid.uuid4().hex)
            print(json.dumps({"duplicate_receipt": str(evidence)}, ensure_ascii=True), flush=True)
            report = duplicate_tool.apply_pairs(ids, evidence, root=ROOT)
            duplicate_run = {"evidence": str(evidence), "status": report["status"],
                             "files_deleted": sum(row["files_deleted"] for row in report["results"]),
                             "bytes_deleted": sum(row["logical_bytes_deleted"] for row in report["results"])}
            if report["status"] != "completed":
                issues.append("Duplicate cleanup was not completed; retained files and per-target status are in its receipt")
    print(json.dumps({"mode": "apply" if apply else "plan", "deleted_items": removed,
                      "eligible_logical_bytes": eligible_bytes,
                      "eligible_logical_GiB": round(eligible_bytes/GIB, 3),
                      "drive_free_change_GiB": round((shutil.disk_usage(ROOT).free-before)/GIB, 3),
                      "duplicate_run": duplicate_run, "issues": issues}, ensure_ascii=True))
    return int(bool(issues))


if __name__ == "__main__":
    if sys.argv[1:2] == ["_relay"]:
        if sys.stdin.buffer.read(1) != b"Y":
            sys.exit(1)
        sys.exit(subprocess.run(sys.argv[2:], stdin=subprocess.DEVNULL).returncode)
    sys.exit(main())
