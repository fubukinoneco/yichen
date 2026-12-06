"""Explicit reclaim plans for retired model and staging copies with retained byte sources."""
from __future__ import annotations

import argparse
from contextlib import ExitStack
from dataclasses import dataclass
import hashlib
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import time
import uuid

if __package__ in {None, ""}:
    sys.path.insert(0, str(Path(__file__).resolve().parents[2]))
from tools.dev import workspace_duplicate_runtimes as runtime


@dataclass(frozen=True)
class Copy:
    path: str
    files: int
    logical_bytes: int


@dataclass(frozen=True)
class CopyPlan:
    retained: Copy
    targets: tuple[Copy, ...]
    prior_receipt: tuple[str, str] | None = None
    activity_scopes: tuple[str, ...] = ()
    removed_prefix: int = 0


MODEL_ARCHIVE = ".validation/build-cleanup-20261017-a01"
OLD_VENDOR_CLONES = ("p18", "p19", "p20", "p21", "p22", "p23", "p23-a02")
P17_PROFILE = ".validation/p17-prof-34fd62f971e849c8a1cc41f795521666"
R17_DELIVERY = ".validation/b17/tree/build/r17-delivery"


def models(name, count, size):
    return Copy(f"{MODEL_ARCHIVE}/retired/{name}/preserved-runtime-model-assets", count, size)


PLANS = {
    "archived-models": CopyPlan(models("yichen-v0.1.0-windows-x64", 28, 9529126137), (
        models("acceptance-r26-20260919", 26, 6705271097), models("real-validation-candidate", 26, 6705271097),
        models("real-validation-candidate-offline-20260823", 26, 6705271097),
        models("yichen-v0.1.0-windows-x64-20260821-fixes", 28, 9529126137),
    ), (f"{MODEL_ARCHIVE}/plan-model-safe.json", "6651d55936e8a6f395cf937cd6d277f7e8969efd65115b774f7d6a9b9a86298b")),
    "ocr-extraction": CopyPlan(Copy("build/ocr-cuda-runtime-source", 13522, 4709048545), (
        Copy(".tmp/ocr-cuda-runtime", 13352, 4705672206),
    )),
    "r17-pure-runtime": CopyPlan(
        Copy("build/yichen-internal-0.1.2-20261107-r17/runtime", 43814, 5164052061),
        (Copy(".validation/b17/tree/build/r17-pure/runtime", 43814, 5164052061),),
        (".validation/rel17/pure-projection-build-a01.json",
         "f189430675f20623268b94cfa98d32f7634fbf4d81fb52f2d6e31f8e9f90abac"),
        ("build/yichen-internal-0.1.2-20261107-r17", ".validation/b17/tree/build/r17-pure"),
    ),
}

for _name, _count, _size in (("sensevoice-zh-int8", 5, 239555216), ("vits-aishell3-zh-int8", 8, 42138837)):
    _source = f"core/llm_core/local_deploy/models/{_name}"
    _retired = tuple(f"{MODEL_ARCHIVE}/retired/{d}" for d in
                     ("acceptance-integration-20260925-r6", "yichen-model-complete-codex-harness-20260821-235937"))
    PLANS[f"retired-sidecar-{_name}"] = CopyPlan(Copy(_source, _count, _size),
        tuple(Copy(f"{p}/runtime/beichen-sidecar/_internal/{_source}", _count, _size) for p in _retired),
        (f"{MODEL_ARCHIVE}/plan-model-safe.json", "6651d55936e8a6f395cf937cd6d277f7e8969efd65115b774f7d6a9b9a86298b"),
        _retired)

for _plan, _name, _count, _size in (
    ("old-vendor-webview", "webview2-preview-157.0.4341.24", 926, 936652447),
    ("old-vendor-postgresql", "postgresql-17.10-windows-x86_64", 1557, 124856118),
):
    PLANS[_plan] = CopyPlan(
        Copy(f"var/vendor/{_name}", _count, _size),
        tuple(Copy(f"build/{clone}/var/vendor/{_name}", _count, _size) for clone in OLD_VENDOR_CLONES),
        activity_scopes=tuple(f"build/{clone}" for clone in OLD_VENDOR_CLONES),
    )

_webview = PLANS["old-vendor-webview"]
PLANS["old-vendor-webview-remainder"] = CopyPlan(
    _webview.retained, tuple(Copy(copy.path, 814, 884835584) for copy in _webview.targets),
    (".validation/detached-artifact-reclaim-e869af6ea84a4fbcabf2658d941ae383.jsonl",
     "1c186c20cdb3f2036c76fb1f45d2f790702bcb2569df83a15afdf7292cc7dde4"),
    _webview.activity_scopes, removed_prefix=112,
)

_webview_probe_programs = (
    ".validation/public-page-native-20261119-a01/program",
    ".validation/public-page-native-20261119-a01/program02",
    ".validation/public-page-native-20261119-a01/program03",
    ".validation/browser-module-rebuild-20261111-a01/program",
)
PLANS["old-webview-probe-runtimes"] = CopyPlan(
    Copy("var/vendor/webview2-preview-157.0.4341.24/windows-x86_64", 926, 936652447),
    tuple(Copy(f"{path}/runtime/webview2", 926, 936652447) for path in _webview_probe_programs),
    activity_scopes=_webview_probe_programs,
)

SENSEVOICE = "core/llm_core/local_deploy/models/sensevoice-zh-int8/model.int8.onnx"
FILE_PLANS = {
    "p17-profile-archive": (f"{P17_PROFILE}/assembled-program.zip", 3295024091,
        "cf9871b53516a1a20c303454f9e4e0dd570a58b458fac86661d87807133e7ef4", (P17_PROFILE, R17_DELIVERY)),
    "p18-sensevoice-stage": (f"build/p18/build/runtime/beichen-sidecar/_internal/{SENSEVOICE}", 239233841,
        "c71f0ce00bec95b07744e116345e33d8cbbe08cef896382cf907bf4b51a2cd51", ("build/p18", SENSEVOICE)),
    "r7-retired-archive": (".validation/r7u-s01/w/o/archive-staging/assembled-program.zip", 3221121035,
        "2522b7d7c97cf5a791db2ba71f92b4e8c913ab5b52f54cbf4f438d820f1a26c8", (".validation/r7u-s01",)),
    "b19-held-duplicate-input": (".validation/b19s-a02/work/old/archive-staging/assembled-program.zip", 3221121035,
        "2522b7d7c97cf5a791db2ba71f92b4e8c913ab5b52f54cbf4f438d820f1a26c8", (".validation/b19s-a02", ".validation/r3u-s01")),
}


def check_inventory(root, copy):
    path = root / copy.path
    runtime.wa.canonical_plain(root, path, directory=True)
    files, dirs, identity = runtime.tree_members(path, root)
    sizes = {name: identity[path / name][2] for name in files}
    runtime.require(len(sizes) == copy.files and sum(sizes.values()) == copy.logical_bytes,
                    "reviewed copy inventory changed: " + copy.path)
    return path, sizes, dirs, identity


def default_stream_only(path, *, directory=False):
    import ctypes
    from ctypes import wintypes

    class StreamData(ctypes.Structure):
        _fields_ = [("size", ctypes.c_longlong), ("name", wintypes.WCHAR * 296)]

    kernel = ctypes.WinDLL("kernel32", use_last_error=True)
    first, more, close = kernel.FindFirstStreamW, kernel.FindNextStreamW, kernel.FindClose
    first.argtypes = (wintypes.LPCWSTR, ctypes.c_int, ctypes.POINTER(StreamData), wintypes.DWORD)
    first.restype = wintypes.HANDLE
    more.argtypes = (wintypes.HANDLE, ctypes.POINTER(StreamData))
    more.restype = wintypes.BOOL
    close.argtypes = (wintypes.HANDLE,)
    close.restype = wintypes.BOOL
    data = StreamData()
    state = first("\\\\?\\" + str(path), 0, ctypes.byref(data), 0)
    if state == wintypes.HANDLE(-1).value:
        error = ctypes.get_last_error()
        if directory and error == 38:
            return
        raise ctypes.WinError(error)
    try:
        runtime.require(data.name == "::$DATA", "retained alternate stream: " + str(path))
        runtime.require(not more(state, ctypes.byref(data)), "retained alternate stream: " + str(path))
        if ctypes.get_last_error() != 38:  # ERROR_HANDLE_EOF
            raise ctypes.WinError(ctypes.get_last_error())
    finally:
        close(state)


def source_digest(pins, path):
    before = pins.opened_identity(path)
    with pins.stream(path) as stream:
        sha = hashlib.file_digest(stream, "sha256").hexdigest()
    runtime.require(pins.opened_identity(path) == before, "source changed while hashing detached copy")
    return sha


def assert_idle(activity):
    # Resolve a process caught in exit before proceeding; persistent unknowns still block.
    for attempt in range(3):
        try:
            activity.check()
            return
        except ValueError as error:
            if attempt == 2 or str(error) not in {"relevant native process location unavailable",
                                                   "possible fixture WebView command line unavailable"}:
                raise
            time.sleep(0.1)


def reclaim_file(plan_id, apply, *, root):
    relative, size, sha, scopes = FILE_PLANS[plan_id]
    target = root / relative
    journal_path = journal = None
    row = {"path": relative, "logical_bytes": size, "sha256": sha, "state": "checking/keep"}
    report = {"kind": "reviewed_detached_artifact_file", "plan": plan_id, "targets": [row],
              "drive_free_before_bytes": shutil.disk_usage(root).free}
    with ExitStack() as stack:
        try:
            runtime.require(not apply or os.name == "nt", "detached copy apply requires Windows deletion handles")
            runtime.require(root.resolve(strict=True) == root, "noncanonical workspace root")
            pins = stack.enter_context(runtime.Pins(root))
            runtime.wa.canonical_plain(root, target, directory=False)
            pins.pin(target, directory=False, delete=apply)
            runtime.require(pins.opened_identity(target)[2] == size, "target size changed")
            row["state"] = "candidate/unhashed"
            if apply:
                runtime.assert_untracked(root, [target])
                evidence = root / ".validation"
                runtime.wa.canonical_plain(root, evidence, directory=True)
                journal_path = evidence / ("detached-artifact-reclaim-" + uuid.uuid4().hex + ".jsonl")
                journal = stack.enter_context(journal_path.open("x", encoding="utf-8"))
                runtime.wa.append_cleanup_receipt(journal, {"event": "started", **report})
                print(json.dumps({"detached_reclaim_receipt": str(journal_path)}), flush=True)
                activity = stack.enter_context(runtime.NativeActivity(root, [root / path for path in scopes]))
                assert_idle(activity)
                if plan_id == "p17-profile-archive":
                    descriptor = root / R17_DELIVERY / "installer-program.json"
                    raw = runtime.read_pinned(pins, descriptor, 65536)
                    runtime.require(hashlib.sha256(raw).hexdigest() ==
                                    "cdbc70f86a89a920996d659d90090fedea95957906abb1dbc69ad82c96ecd5b0",
                                    "retained archive descriptor changed")
                    archive = runtime.unique_json(raw)["program"]
                    runtime.require(archive["size_bytes"] == size and archive["sha256"] == sha,
                                    "retained archive identity mismatch")
                    runtime.wa.verify_split_source(pins, descriptor.parent, archive)
                elif plan_id == "b19-held-duplicate-input":
                    # Only the byte-identical staging input; preserve the failed upgraded installation and its backups.
                    retained = root / scopes[1] / "w/o/archive-staging/assembled-program.zip"
                    for meta in (target.with_name("installer-program.json"), retained.with_name("installer-program.json")):
                        raw = runtime.read_pinned(pins, meta, 65536)
                        runtime.require(hashlib.sha256(raw).hexdigest() == "eb9eab2dfa77452f4b5ef2e75a41e5d651c635f1f0a46ec86ae351ef4f8eaf91", "archive metadata changed")
                    for name, digest in (("receipt.json", "12b71902e1b1e6cbc54a029ec68f9caa99508041c4448a1d4650f2dadd959f0b"),
                                         ("predecessor-archive-unpack.json", "99f81635f34bfa989088c64249ea175df387d8f1404d9a84b1248a3a814363bf")):
                        raw = runtime.read_pinned(pins, root / scopes[0] / "evidence" / name, runtime.MAX_MANIFEST)
                        runtime.require(hashlib.sha256(raw).hexdigest() == digest, "held fixture receipt changed")
                    pins.pin(retained, directory=False)
                    default_stream_only(retained)
                    pins.hash(retained, size, sha)
                elif plan_id == "r7-retired-archive":
                    # The source distribution was explicitly retired. Keep the original descriptor and cold receipt.
                    descriptor = runtime.read_pinned(pins, target.with_name("installer-program.json"), 65536)
                    runtime.require(hashlib.sha256(descriptor).hexdigest() ==
                                    "eb9eab2dfa77452f4b5ef2e75a41e5d651c635f1f0a46ec86ae351ef4f8eaf91",
                                    "retired 0.1.8 descriptor changed")
                    retired = runtime.unique_json(descriptor)
                    raw_receipt = runtime.read_pinned(pins, root / scopes[0] / "e/receipt.json", runtime.MAX_MANIFEST)
                    runtime.require(hashlib.sha256(raw_receipt).hexdigest() ==
                                    "10253e2de04d585e7d34c736b95bc014a5d7913de853679054c0abc5542ae18a",
                                    "R7 cold receipt changed")
                    runtime.cold_upgrade_profiles(runtime.unique_json(raw_receipt), "special", "baseline",
                                                  retired["build_id"], retired["manifest_sha256"])
                else:
                    retained = root / SENSEVOICE
                    runtime.wa.canonical_plain(root, retained, directory=False)
                    pins.pin(retained, directory=False)
                    pins.hash(retained, size, sha)
                default_stream_only(target)
                pins.hash(target, size, sha)
                assert_idle(activity)
                pins.unlink(target)
                row["state"] = "deleted/byte-identical-only"
            report["status"] = "completed" if apply else "candidates/unhashed"
        except (OSError, ValueError, KeyError, TypeError, subprocess.SubprocessError, KeyboardInterrupt) as error:
            report.update(status="stopped/keep-remainder", error=str(error) or type(error).__name__)
        finally:
            report["drive_free_after_bytes"] = shutil.disk_usage(root).free
            if journal:
                runtime.wa.append_cleanup_receipt(journal, {"event": "outcome", **report})
    report["receipt"] = str(journal_path) if journal_path else None
    return report


def reclaim(plan_id, apply, *, root=runtime.ROOT, process_reader=None):
    plan = PLANS[plan_id]
    before = shutil.disk_usage(root).free
    journal_path = None
    report = {"kind": "reviewed_detached_artifact_copies", "plan": plan_id, "mode": "apply" if apply else "plan",
              "retained_source": plan.retained.path, "drive_free_before_bytes": before, "targets": []}
    with ExitStack() as stack:
        journal = None
        try:
            runtime.require(not apply or os.name == "nt", "detached copy apply requires Windows deletion handles")
            runtime.require(root.resolve(strict=True) == root, "noncanonical workspace root")
            pins = stack.enter_context(runtime.Pins(root))
            if plan.prior_receipt:
                path, sha = plan.prior_receipt
                raw = runtime.read_pinned(pins, root / path, runtime.MAX_MANIFEST)
                runtime.require(hashlib.sha256(raw).hexdigest() == sha, "retirement evidence changed")
            source, sizes, directories, source_ids = check_inventory(root, plan.retained)
            pins.pin(source, directory=True)
            removed = set(sorted(sizes)[:plan.removed_prefix])
            copies = []
            for item in plan.targets:
                target, members, dirs, ids = check_inventory(root, item)
                runtime.require(not source.is_relative_to(target) and not target.is_relative_to(source)
                                and all(not target.is_relative_to(old) and not old.is_relative_to(target) for old, *_ in copies),
                                "detached copy paths overlap")
                runtime.require(dirs <= directories and members.items() <= sizes.items(), "unique member in detached copy: " + item.path)
                if plan.removed_prefix:
                    runtime.require(sizes.keys() - members.keys() == removed and dirs == directories,
                                    "remaining file or directory set changed: " + item.path)
                pins.pin(target, directory=True)
                row = {"path": item.path, "state": "candidate/unhashed", "files": item.files, "logical_bytes": item.logical_bytes,
                       "files_deleted": 0, "logical_bytes_deleted": 0}
                report["targets"].append(row)
                copies.append((target, members, dirs, ids, row))
            if apply:
                runtime.assert_untracked(root, [target for target, *_ in copies])
                evidence = root / ".validation"
                runtime.wa.canonical_plain(root, evidence, directory=True)
                journal_path = evidence / ("detached-artifact-reclaim-" + uuid.uuid4().hex + ".jsonl")
                journal = stack.enter_context(journal_path.open("x", encoding="utf-8"))
                runtime.wa.append_cleanup_receipt(journal, {"event": "started", **report})
                print(json.dumps({"detached_reclaim_receipt": str(journal_path)}), flush=True)
                scopes = [source, *(root / path for path in plan.activity_scopes),
                          *(target for target, *_ in copies)]
                activity = (stack.enter_context(runtime.NativeActivity(root, scopes)) if process_reader is None else
                            runtime.Activity([], root, process_reader, guard=lambda rows: runtime.assert_idle(rows, root, scopes)))
                names = sorted(set().union(*(members.keys() for _, members, *_ in copies)))
                for start in range(0, len(names), runtime.CHUNK_MEMBERS):
                    assert_idle(activity)
                    with runtime.Pins(root) as chunk:
                        proved = []
                        for name in names[start:start + runtime.CHUNK_MEMBERS]:
                            original = source / name
                            runtime.pin_expected(chunk, original, source_ids, delete=False)
                            default_stream_only(original)
                            sha = source_digest(chunk, original)
                            for target, members, _, ids, row in copies:
                                if name in members:
                                    path = target / name
                                    runtime.pin_expected(chunk, path, ids, delete=True)
                                    default_stream_only(path)
                                    chunk.hash(path, members[name], sha)
                                    proved.append((path, members[name], row))
                        assert_idle(activity)
                        for path, size, row in proved:
                            chunk.unlink(path)
                            row["state"] = "deleting/byte-identical-only"
                            row["files_deleted"] += 1
                            row["logical_bytes_deleted"] += size
                for target, _, dirs, ids, row in copies:
                    for name in sorted(dirs, key=lambda x: (x.count("/"), len(x)), reverse=True):
                        path = target / name
                        if path in pins.nodes:
                            pins.close(path)
                        with runtime.Pins(root) as directory:
                            directory.pin(path, directory=True, delete=True)
                            runtime.check_identity(path, ids, True)
                            default_stream_only(path, directory=True)
                            directory.rmdir(path)
                    row["state"] = "deleted/byte-identical-only"
                runtime.require(check_inventory(root, plan.retained)[-1] == source_ids, "retained copy changed during proof")
            report["status"] = "completed" if apply else "candidates/unhashed"
        except (OSError, ValueError, KeyError, TypeError, subprocess.SubprocessError, KeyboardInterrupt) as error:
            report.update(status="stopped/keep-remainder", error=str(error) or type(error).__name__)
        finally:
            report["drive_free_after_bytes"] = shutil.disk_usage(root).free
            if journal:
                runtime.wa.append_cleanup_receipt(journal, {"event": "outcome", **report})
    report["receipt"] = str(journal_path) if journal_path else None
    return report


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("plan", choices=tuple(PLANS) + tuple(FILE_PLANS))
    parser.add_argument("--apply", action="store_true")
    arguments = parser.parse_args()
    result = (reclaim_file(arguments.plan, arguments.apply, root=runtime.ROOT) if arguments.plan in FILE_PLANS
              else reclaim(arguments.plan, arguments.apply))
    print(json.dumps(result, indent=2))
    sys.exit(int(result["status"] == "stopped/keep-remainder"))
