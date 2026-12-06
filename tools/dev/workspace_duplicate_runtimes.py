"""Review or reclaim only explicitly paired duplicate test runtimes."""
from __future__ import annotations

import argparse
from contextlib import ExitStack, contextmanager
from dataclasses import dataclass
import hashlib
import json
import os
from pathlib import Path, PurePosixPath
import re
import shutil
import stat
import subprocess
import sys
import threading
import time

if __package__ in {None, ""}:
    sys.path.insert(0, str(Path(__file__).resolve().parents[2]))
from tools.dev import workspace_artifacts as wa


ROOT = Path(__file__).resolve().parents[2]
MANIFEST = "yichen-release-manifest.json"
MAX_MANIFEST = 16 * 1024 * 1024
HEX = re.compile(r"[0-9a-f]{64}")
CHUNK_MEMBERS = 8
MAX_OPEN_HANDLES = 512
PROCESS_SNAPSHOT_ATTEMPTS = 3


@dataclass(frozen=True)
class ColdUpgrade:
    fixture: str
    receipt_sha256: str
    seal_role: str


@dataclass(frozen=True)
class ProgramCopy:
    install: str
    scope: str
    receipt: str
    receipt_sha256: str
    kind: str


@dataclass(frozen=True)
class Pair:
    target: str
    source: str
    manifest_sha256: str
    build_id: str
    closure: ColdUpgrade | ProgramCopy | None = None
    retained_build: bool = False


PAIRS = {
    # The historical build tree has only 18 runtime members left; keep the complete installed copy.
    name: Pair(f".validation/{name}/installed-baseline/runtime", ".validation/r3f07/installed-baseline/runtime",
               "735ab226d55a2b09cd49afd209233b655b4bb712ff6f14606904fa413e5be47e",
               "6df884531a5fed15cd47075c4a4384195eafdfd480ccd676bcc65b862d0efaa3")
    for name in ("r3f10", "r3f12")
}

# A partial deletion is not an admissible new retirement attempt.
PARTIAL = {"r3f10", "r3f12"}


@dataclass(frozen=True)
class PartialPlan:
    pairs: tuple[str, ...]
    prior_receipt: str
    receipt_sha256: str
    removed_prefix_members: int
    removed_bytes_per_pair: int
    predecessor: str | None = None


PARTIAL_PLANS = {
    "r3-prefix-112-20261118": PartialPlan(
        ("r3f10", "r3f12"), ".tmp/runtime-reclamation-ab2e3568e96544318864bccff59637cf/result.json",
        "2e35e0737a2f27a6e07a169c873f02c4186d5379ea392baf6a19b7f220c20433", 112, 16312865),
    "r3-prefix-3104-20261118": PartialPlan(
        ("r3f10", "r3f12"), ".tmp/reviewed-runtime-prefix-20261118/result.json",
        "eac945c48fd0e92d15605bfc63ec1249e5d4bc386fbc2bce23e3307a10fb78de", 3104, 3874542016,
        "r3-prefix-112-20261118"),
}


@dataclass(frozen=True)
class UpgradeGroup:
    retained: str
    manifest_sha256: str
    build_id: str
    seal_role: str
    fixtures: tuple[str, ...]


COLD_UPGRADE_RECEIPTS = {
    "r3u-r01": "499c8796cea438765c5f1c6e1ea811eb93581e67e2e0ad0f96e470e5871bb123",
    "r3u-s02": "84ea7a1c7c3a3ca7e08817fc22de6c2db5057f91b68c57fcaddc348cc8d7126b",
    "r4u-r01": "df56d3756b71cd18541263b1df5eb85494e881b73be2d9e9c9409215ab4fcfa4",
    "r4u-s01": "d0427f6d637094716613ff8eca003f6e5ed0f558f50d726cd6992968ac62c0cc",
    "r5u-r01": "856f86dace8daf9f5d716b664d0e1379098c933f8b8e767a7b6168c0ea9c3ae2",
    "r5u-s01": "fa4d9b342c07980793f59518680ae4cdd62219527d83381293a52554535510fe",
    "r7u-r01": "b2c23517e074ae18c80cc509f41fcc40235ff5edbad0d65ce3eee360778ce70c",
    "r7u-s01": "10253e2de04d585e7d34c736b95bc014a5d7913de853679054c0abc5542ae18a",
}

UPGRADE_GROUPS = {
    # R7 is closed. Preserve the complete held predecessors and separate verified fresh 0.1.9.
    "round7-regular-baseline": UpgradeGroup(".validation/b19r-a05/work/old/installed-baseline",
        "f43dfeae081e13a311ded88e614401b9a350926379d6d18f400bf288c8438cb7",
        "63501c1db4ee82af153f874de9e03862a4fd932177c2fdb9acf450aa5c39131c", "baseline", ("r7u-r01",)),
    "round7-special-baseline": UpgradeGroup(".validation/b19s-a02/work/old/installed-baseline",
        "0f00f48eb7d76821046eef2847887542f3c02829243b17f398d7bea2f61c622d",
        "791534407997145f6afa9f88a2630e4fcdd1e71f91c0b34e4161b12f50c9caf3", "baseline", ("r7u-s01",)),
    "regular-018": UpgradeGroup("build/p23-a03/build/program-a03",
        "f43dfeae081e13a311ded88e614401b9a350926379d6d18f400bf288c8438cb7",
        "63501c1db4ee82af153f874de9e03862a4fd932177c2fdb9acf450aa5c39131c", "baseline",
        ("r3u-r01", "r4u-r01", "r5u-r01")),
    "special-018": UpgradeGroup("build/p24s/build/program-a04",
        "0f00f48eb7d76821046eef2847887542f3c02829243b17f398d7bea2f61c622d",
        "791534407997145f6afa9f88a2630e4fcdd1e71f91c0b34e4161b12f50c9caf3", "baseline",
        ("r3u-s02", "r4u-s01", "r5u-s01")),
    "round3-slot": UpgradeGroup(".validation/r3f07/installed-baseline",
        "735ab226d55a2b09cd49afd209233b655b4bb712ff6f14606904fa413e5be47e",
        "6df884531a5fed15cd47075c4a4384195eafdfd480ccd676bcc65b862d0efaa3", "candidate", ("r3u-r01", "r3u-s02")),
    "round4-slot": UpgradeGroup("build/r4a02",
        "5e90119ddace36e2157bf0d55af165d66b732cb2587635dd4bcb226d4ee16b0b",
        "3b946968c86a0397518dd982466d4385464799026aebe8873d60f427708ffca5", "candidate", ("r4u-r01", "r4u-s01")),
    "round5-slot": UpgradeGroup("build/r5a04",
        "ea0ae9340ec70de7957ea0c97624c51460a8394a388d221fcf2508fa8c1b6aa4",
        "faf3eee1f5fe4349787a9ade2ef6f475bc6bdda3800dff10682271917a8dbc7a", "candidate", ("r5u-r01", "r5u-s01")),
}


PROFILE_R17 = ".validation/p17-prof-34fd62f971e849c8a1cc41f795521666"
_r7_partial = UpgradeGroup(".validation/seal019-f01/installed-baseline",
    "16e818fa312aa2e89f86278c531fadb345d5eaf7db07a4d6bddbe67dbc8709c7",
    "cd831e3000edb347933a56bf2c5ecc85e871c4b78e2875666509d31078cb5c58", "candidate", ("r7u-r01", "r7u-s01"))
PARTIAL_ONLY_PAIRS = {}
for _fixture in _r7_partial.fixtures:
    PARTIAL_ONLY_PAIRS[_fixture] = Pair(
        f".validation/{_fixture}/w/o/installed-baseline/.r/{_r7_partial.build_id[:16]}/runtime",
        f"{_r7_partial.retained}/runtime", _r7_partial.manifest_sha256, _r7_partial.build_id,
        ColdUpgrade(_fixture, COLD_UPGRADE_RECEIPTS[_fixture], "candidate"))
PARTIAL_PLANS["r7-slot-prefix-23528-20261124"] = PartialPlan(
    _r7_partial.fixtures, ".tmp/r7-slots-runtime-retire-20261124/result.json",
    "4a909c13bf90677441cd4521563ea6d12b61adacd7d3ad7d5018cb22a9ac3327", 23528, 4724789333)
PROGRAM_GROUPS = {
    "r17-program": (
        "build/yichen-internal-0.1.2-20261107-r17/runtime", "041af031c4d3592ae7ce6cdf58b33792d07275fc4d9a8164ce35e0d8830125cf",
        "4af344040449ecc39e295eb48fcfe1b55d38c4b97d8822be10a0b5d329df8102",
        (ProgramCopy(".validation/f17/fresh/installed-baseline", ".validation/f17/fresh", ".validation/f17/fresh/receipt.json",
                     "bdad30c60ae41039a7105c9fedaeb7b2fb986720e82aa030e6ce0e7810a35d77", "fresh"),
         *(ProgramCopy(f"{PROFILE_R17}/{leaf}", PROFILE_R17, f"{PROFILE_R17}/profile.jsonl",
                       "6f821b0d9587bf77640add077b87b4ae0b3245ba53b19eccf276c8d237715377", "profile")
           for leaf in ("dat", "fresh", "payload"))),
    ),
    "mainline-019-fresh": (
        "build/mainline-019-test-20261112/runtime", "7d0030adcc8af22826e2db21e375b4fb37a085320f7d7cd535ae92af20c92249",
        "fc6c41457de5ac6c93339c57ee4f587de166a5061974382a4bbdef55a06e0c38",
        (ProgramCopy(".validation/mainline-019-fresh-20261112/installed-baseline", ".validation/mainline-019-fresh-20261112",
                     ".validation/mainline-019-fresh-20261112/receipt.json",
                     "718238b7c1d8e911ac92fa48fb261483b71e72777dff7241a1fa95d4f5a3ff27", "fresh"),),
    ),
}


def require(condition, message):
    if not condition:
        raise ValueError(message)


def selected(ids, partial_plan=None, reviewed_group=None):
    if reviewed_group is not None:
        require(not ids and partial_plan is None and reviewed_group in (UPGRADE_GROUPS | PROGRAM_GROUPS),
                "a reviewed program group cannot be mixed with individual or partial pairs")
        if reviewed_group in PROGRAM_GROUPS:
            source, seal, build, copies = PROGRAM_GROUPS[reviewed_group]
            return [(copy.install, Pair(copy.install + "/runtime", source, seal, build, copy, True)) for copy in copies]
        spec = UPGRADE_GROUPS[reviewed_group]
        require(spec.seal_role in {"baseline", "candidate"}, "unexpected upgrade seal role")
        return [
            (fixture, Pair(f".validation/{fixture}/w/o/installed-baseline"
                           + (f"/.r/{spec.build_id[:16]}" if spec.seal_role == "candidate" else "") + "/runtime",
                           spec.retained + "/runtime", spec.manifest_sha256, spec.build_id,
                           ColdUpgrade(fixture, COLD_UPGRADE_RECEIPTS[fixture], spec.seal_role), spec.retained.startswith("build/")))
            for fixture in spec.fixtures
        ]
    require(bool(ids) and len(ids) == len(set(ids)), "explicit unique pair IDs required")
    candidates = PAIRS if partial_plan is None else PAIRS | PARTIAL_ONLY_PAIRS
    require(all(name in candidates for name in ids), "pair is not in the explicit allowlist")
    if partial_plan is None:
        require(not set(ids) & PARTIAL, "partially retired pair requires a new reviewed plan")
    else:
        require(partial_plan in PARTIAL_PLANS and tuple(ids) == PARTIAL_PLANS[partial_plan].pairs
                and set(ids) <= (PARTIAL | PARTIAL_ONLY_PAIRS.keys()), "reviewed partial plan requires its exact ordered pair IDs")
    pairs = [(name, candidates[name]) for name in ids]
    targets = {pair.target for _, pair in pairs}
    require(not targets & {pair.source for pair in (PAIRS | PARTIAL_ONLY_PAIRS).values()}, "retained source cannot be a deletion target")
    return pairs


def paths(root, pair):
    root = root.absolute()
    target, source = root / pair.target, root / pair.source
    require(PurePosixPath(pair.target).name == PurePosixPath(pair.source).name == "runtime"
            and target != source and not target.is_relative_to(source) and not source.is_relative_to(target),
            "invalid runtime pair")
    for path in (target, source):
        wa.plain(root, path, directory=True)
    return target, source


def unique_json(raw):
    def unique(pairs):
        result = dict(pairs)
        require(len(result) == len(pairs), "duplicate JSON property")
        return result
    return json.loads(raw, object_pairs_hook=unique)


def ordinary(info, directory):
    require(not wa.linked(info) and (stat.S_ISDIR if directory else stat.S_ISREG)(info.st_mode),
            "non-ordinary runtime member")
    if not directory:
        require(info.st_nlink > 0, "file link count unavailable")
        require(info.st_nlink == 1, "hard-linked runtime member")


def read_pinned(pins, path, limit):
    pins.pin(path, directory=False)
    before = pins.opened_identity(path)
    require(0 < before[2] <= limit, "invalid proof file size")
    with pins.stream(path) as stream:
        raw = stream.read(limit + 1)
    require(len(raw) == before[2] and pins.opened_identity(path) == before, "proof file changed while reading")
    return raw


def cold_upgrade_profiles(receipt, source_case, seal_role, build_id, manifest):
    require(receipt["status"] in {"UPGRADE_COMMITTED_READBACK_RECORDED", "UPGRADE_COMMITTED_SCOPED_READBACK"}
            and receipt["source"] == source_case and receipt["no_external_provider_or_accounts"] is True
            and receipt["seals"][f"{seal_role}_build"] == build_id
            and receipt["seals"][f"{seal_role}_manifest_sha256"] == manifest
            and all(receipt["exit"][stage]["normal_exit"] is True and receipt["exit"][stage]["cold_proved"] is True
                    for stage in ("baseline", "upgraded")), "fixture is not a cold committed exact upgrade")
    profiles = receipt["shell_profiles"]
    require(len(profiles) == 2 and all(profile["cold_proved"] is True and
            re.fullmatch(r"io\.yichen\.desktop\.localtest\.[0-9a-f]{16}", profile["identifier"]) for profile in profiles),
            "fixture shell profile cold proof is incomplete")
    return [profile["identifier"] for profile in profiles]


def prove_closed_upgrade(root, pins, pair):
    fixture = pair.closure.fixture
    require(re.fullmatch(r"r[0-9]+u-[rs][0-9]+", fixture), "unreviewed upgrade scope")
    path = root / ".validation" / fixture / "e/receipt.json"
    wa.canonical_plain(root, path, directory=False)
    raw = read_pinned(pins, path, MAX_MANIFEST)
    require(hashlib.sha256(raw).hexdigest() == pair.closure.receipt_sha256, "cold upgrade receipt changed: " + fixture)
    receipt = unique_json(raw)
    profiles = cold_upgrade_profiles(receipt, "special" if "-s" in fixture else "regular", pair.closure.seal_role,
                                     pair.build_id, pair.manifest_sha256)
    candidate = receipt["seals"]["candidate_build"]
    require(isinstance(candidate, str) and HEX.fullmatch(candidate), "invalid exact upgraded program slot")
    install = root / ".validation" / fixture / "w/o/installed-baseline"
    return profiles, (install / "yichen.exe", install / ".r" / candidate[:16] / "yichen.exe")


def prove_program_copy(root, pins, pair):
    copy = pair.closure
    path = root / copy.receipt
    wa.canonical_plain(root, path, directory=False)
    raw = read_pinned(pins, path, MAX_MANIFEST)
    require(hashlib.sha256(raw).hexdigest() == copy.receipt_sha256, "program-only receipt changed: " + copy.scope)
    install = root / copy.install
    if copy.kind == "fresh":
        record = unique_json(raw)
        require(record["kind"] == "internal_release_fresh_acceptance" and record["status"] == "passed"
                and type(record["application_starts"]) is int and record["application_starts"] == 0
                and record["old_data_inherited"] is False and Path(record["installed_program"]) == install
                and record["build_id"] == pair.build_id and record["manifest_sha256"] == pair.manifest_sha256,
                "fresh acceptance is not the exact unlaunched copy")
    else:
        require(copy.kind == "profile", "unknown reviewed program copy")
        rows = [unique_json(line) for line in raw.splitlines()]
        started, outcome = rows[0], rows[-1]
        require(started["event"] == "started" and started["detail"]["build_id"] == pair.build_id
                and started["detail"]["scope"] == "cached public program only; no installation, activation, or Data"
                and Path(started["detail"]["output_root"].removeprefix("\\\\?\\")) == root / copy.scope
                and outcome["event"] == "outcome" and outcome["ok"] is True, "program-only copy profile is not complete")
    return (), (install / "yichen.exe",)


def prove_prior_retirement(root, pins, plan, chosen):
    earlier_count = earlier_bytes = 0
    if plan.predecessor is not None:
        predecessor = PARTIAL_PLANS[plan.predecessor]
        require(predecessor.pairs == plan.pairs, "prior plan changed target identities")
        prove_prior_retirement(root, pins, predecessor, chosen)
        earlier_count, earlier_bytes = predecessor.removed_prefix_members, predecessor.removed_bytes_per_pair
    path = root / plan.prior_receipt
    wa.canonical_plain(root, path, directory=False)
    raw = read_pinned(pins, path, 65536)
    require(hashlib.sha256(raw).hexdigest() == plan.receipt_sha256, "prior partial receipt changed")
    receipt = unique_json(raw)
    require(receipt["kind"] == "explicit_duplicate_runtime_only" and receipt["mode"] == "apply"
            and receipt["status"] == "stopped/keep-remainder" and receipt.get("partial_plan") == plan.predecessor,
            "prior receipt is not the reviewed interrupted retirement")
    require([row["pair_id"] for row in receipt["results"]] == list(plan.pairs), "prior receipt pair IDs differ")
    for (_, pair), row in zip(chosen, receipt["results"], strict=True):
        require(row["target"] == pair.target and row["retained_source"] == pair.source
                and row["manifest_sha256"] == pair.manifest_sha256 and row["build_id"] == pair.build_id
                and row["state"] == "deleting/runtime-only" and row.get("previously_deleted_files", 0) == earlier_count
                and row["files_deleted"] == plan.removed_prefix_members - earlier_count
                and row["logical_bytes_deleted"] == plan.removed_bytes_per_pair - earlier_bytes,
                "prior receipt does not bind this exact partial installation")


def remaining_inventory(expected, partial):
    files, directories = expected
    if partial is None:
        return expected
    names = sorted(files)
    require(0 < partial.removed_prefix_members < len(names), "invalid reviewed prior prefix")
    previously_removed = names[:partial.removed_prefix_members]
    require(sum(files[name][0] for name in previously_removed) == partial.removed_bytes_per_pair,
            "prior prefix bytes differ from seal")
    return {name: files[name] for name in names[partial.removed_prefix_members:]}, directories


def assert_untracked(root, paths):
    relative = [path.relative_to(root).as_posix() for path in paths]
    # Include ancestors as literal pathspecs so an index entry above the target also blocks removal.
    ancestors = {parent.as_posix().casefold() for name in relative for parent in PurePosixPath(name).parents if parent.parts}
    git_overrides = {"GIT_DIR", "GIT_WORK_TREE", "GIT_COMMON_DIR", "GIT_INDEX_FILE", "GIT_LITERAL_PATHSPECS",
                     "GIT_GLOB_PATHSPECS", "GIT_NOGLOB_PATHSPECS", "GIT_ICASE_PATHSPECS"}
    env = {key: value for key, value in os.environ.items() if key.upper() not in git_overrides}
    tracked = subprocess.check_output(["git", "ls-files", "-z", "--", *[f":(icase,literal){name}" for name in ancestors]],
                                      cwd=root, env=env)
    for raw in filter(None, tracked.split(b"\0")):
        entry = raw.decode("utf-8", errors="surrogateescape").casefold()
        require(entry not in ancestors and all(entry != name.casefold() and not entry.startswith(name.casefold() + "/")
                                               for name in relative), "tracked artifact or ancestor: " + entry)


def expected_inventory(raw, pair):
    require(hashlib.sha256(raw).hexdigest() == pair.manifest_sha256, "original manifest changed")
    manifest = unique_json(raw)
    require(manifest.get("build_id") == pair.build_id and manifest.get("platform") == "windows-x86_64",
            "sealed identity mismatch")
    files, folded = {}, set()
    for row in manifest["program_files"]:
        name = row["path"]
        if not isinstance(name, str) or not name.startswith("runtime/"):
            continue
        relative = name[len("runtime/"):]
        parts = relative.split("/")
        require(relative and all(part not in {"", ".", ".."} and not part.endswith((".", " ")) for part in parts)
                and not any(char in relative for char in "\\:\0") and not any(ord(char) < 32 for char in relative)
                and relative.casefold() not in folded and type(row["size_bytes"]) is int and row["size_bytes"] >= 0
                and isinstance(row["sha256"], str) and HEX.fullmatch(row["sha256"]), "invalid sealed runtime inventory")
        folded.add(relative.casefold())
        files[relative] = (row["size_bytes"], row["sha256"])
    require(bool(files), "sealed runtime inventory is empty")
    directories = {""}
    for name in files:
        directories.update(str(parent) for parent in PurePosixPath(name).parents if str(parent) != ".")
    for name in manifest.get("runtime_directories", []):
        if isinstance(name, str) and name.startswith("runtime/"):
            relative = name[len("runtime/"):]
            require(relative in directories, "uncomposed runtime directory")
    require(not files.keys() & directories, "file/directory inventory conflict")
    return files, directories


def metadata(root, pair):
    target, source = paths(root, pair)
    raw = []
    for path in (source.parent / MANIFEST, target.parent / MANIFEST):
        info = wa.plain(root, path, directory=False)
        require(info.st_nlink == 1 and 0 < info.st_size <= MAX_MANIFEST, "invalid manifest file")
        with Pins(root) as pins:
            pins.pin(path, directory=False)
            with pins.stream(path) as stream:
                value = stream.read(MAX_MANIFEST + 1)
        require(len(value) == info.st_size and wa.identity(path.lstat()) == wa.identity(info), "manifest changed while reading")
        raw.append(value)
    require(raw[0] == raw[1], "target and retained original manifests differ")
    return target, source, raw[0], expected_inventory(raw[0], pair)


def list_candidates(root=ROOT):
    """Manifest/ancestor metadata only: no runtime traversal, hashing or process query."""
    result = []
    for name, pair in PAIRS.items():
        row = {"pair_id": name, "target": pair.target, "retained_source": pair.source,
               "status": "candidate", "proof": "unverified/keep"}
        if name in PARTIAL:
            row.update(status="blocked", reason="partially retired; preserve remainder and receipt")
            result.append(row)
            continue
        try:
            _, _, _, (files, _) = metadata(root, pair)
            row.update(expected_files=len(files), expected_logical_bytes=sum(size for size, _ in files.values()))
        except (OSError, ValueError, KeyError, TypeError) as error:
            row.update(status="blocked", reason=str(error))
        result.append(row)
    return result


class Pins:
    """Windows handles exclude writes and replacement through the entire proof."""
    _count = 0
    _count_lock = threading.Lock()
    _reader_lock = threading.Lock()

    def __init__(self, root):
        self.root = root.absolute()
        self.nodes = {}
        self.windows = os.name == "nt"
        if self.windows:
            import ctypes
            from ctypes import wintypes
            self.ctypes, self.wintypes = ctypes, wintypes
            self.kernel = ctypes.WinDLL("kernel32", use_last_error=True)
            self.kernel.CreateFileW.argtypes = (wintypes.LPCWSTR, wintypes.DWORD, wintypes.DWORD, wintypes.LPVOID,
                                               wintypes.DWORD, wintypes.DWORD, wintypes.HANDLE)
            self.kernel.CreateFileW.restype = wintypes.HANDLE
            self.kernel.CloseHandle.argtypes = (wintypes.HANDLE,)
            self.kernel.CloseHandle.restype = wintypes.BOOL
            self.kernel.GetCurrentProcess.restype = wintypes.HANDLE
            self.kernel.DuplicateHandle.argtypes = (wintypes.HANDLE, wintypes.HANDLE, wintypes.HANDLE,
                                                    ctypes.POINTER(wintypes.HANDLE), wintypes.DWORD, wintypes.BOOL, wintypes.DWORD)
            self.kernel.DuplicateHandle.restype = wintypes.BOOL
            self.kernel.SetFileInformationByHandle.argtypes = (wintypes.HANDLE, ctypes.c_int, wintypes.LPVOID, wintypes.DWORD)
            self.kernel.SetFileInformationByHandle.restype = wintypes.BOOL
            class Information(ctypes.Structure):
                _fields_ = [("attributes", wintypes.DWORD), ("created", wintypes.FILETIME),
                            ("accessed", wintypes.FILETIME), ("written", wintypes.FILETIME),
                            ("volume", wintypes.DWORD), ("size_high", wintypes.DWORD), ("size_low", wintypes.DWORD),
                            ("links", wintypes.DWORD), ("index_high", wintypes.DWORD), ("index_low", wintypes.DWORD)]
            class FileId(ctypes.Structure):
                _fields_ = [("volume", ctypes.c_ulonglong), ("identifier", ctypes.c_ubyte * 16)]
            self.information_type, self.file_id_type = Information, FileId
            self.kernel.GetFileInformationByHandle.argtypes = (wintypes.HANDLE, ctypes.POINTER(Information))
            self.kernel.GetFileInformationByHandle.restype = wintypes.BOOL
            self.kernel.GetFileInformationByHandleEx.argtypes = (wintypes.HANDLE, ctypes.c_int, wintypes.LPVOID, wintypes.DWORD)
            self.kernel.GetFileInformationByHandleEx.restype = wintypes.BOOL

    def __enter__(self):
        self.pin(self.root, directory=True)
        return self

    def close(self, path):
        node = self.nodes.pop(path)
        try:
            if self.windows:
                require(self.kernel.CloseHandle(node[0]), "native handle close failed")
            else:
                os.close(node[0])
        finally:
            with self._count_lock:
                Pins._count -= 1

    def __exit__(self, *_):
        for path in reversed(list(self.nodes)):
            self.close(path)

    def pin(self, path, *, directory, delete=False, exclusive=False):
        require(path.is_relative_to(self.root), "pin outside workspace")
        require(not exclusive or (self.windows and not directory and not delete and path not in self.nodes),
                "fixture launcher guard must hold a fresh read-only Windows file handle")
        if path in self.nodes:
            return self.nodes[path]
        if path != self.root:
            self.pin(path.parent, directory=True)
        before = path.lstat()
        ordinary(before, directory)
        with self._count_lock:
            require(Pins._count < MAX_OPEN_HANDLES, "bounded native handle budget exceeded")
            Pins._count += 1
        try:
            if self.windows:
                access = (0x80 if directory else 0x80000000) | (0x10000 if delete else 0)
                sharing = 0 if exclusive else 1  # Exclude replacement, writes, and any new launcher opens.
                flags = 0x00200000 | (0x02000000 if directory else 0)
                handle = self.kernel.CreateFileW("\\\\?\\" + str(path), access, sharing, None, 3, flags, None)
                if handle == self.wintypes.HANDLE(-1).value:
                    raise OSError(self.ctypes.get_last_error(), "cannot pin ordinary runtime member", str(path))
            else:
                handle = os.open(path, os.O_RDONLY | getattr(os, "O_NOFOLLOW", 0)
                                 | (getattr(os, "O_DIRECTORY", 0) if directory else 0))
        except BaseException:
            with self._count_lock:
                Pins._count -= 1
            raise
        self.nodes[path] = (handle, wa.identity(before), directory)
        try:
            after = path.lstat()
            ordinary(after, directory)
            require(wa.identity(after) == wa.identity(before), "member changed while pinning")
            self.opened_identity(path)
            return self.nodes[path]
        except BaseException:
            self.close(path)
            raise

    def opened_identity(self, path):
        handle, expected, directory = self.nodes[path]
        if self.windows:
            info, file_id = self.information_type(), self.file_id_type()
            if not self.kernel.GetFileInformationByHandle(handle, self.ctypes.byref(info)):
                raise self.ctypes.WinError(self.ctypes.get_last_error())
            if not self.kernel.GetFileInformationByHandleEx(handle, 18, self.ctypes.byref(file_id), self.ctypes.sizeof(file_id)):
                raise self.ctypes.WinError(self.ctypes.get_last_error())
            require(not info.attributes & 0x400 and bool(info.attributes & 0x10) == directory,
                    "opened member is not ordinary")
            if not directory:
                require(info.links == 1, "hard-linked opened runtime member")
            written = (info.written.dwHighDateTime << 32) | info.written.dwLowDateTime
            actual = (file_id.volume, int.from_bytes(file_id.identifier, "little"),
                      (info.size_high << 32) | info.size_low, (written - 116444736000000000) * 100)
        else:
            info = os.fstat(handle)
            ordinary(info, directory)
            actual = wa.identity(info)
        require(actual[:2] == expected[:2] if directory else actual == expected, "opened member identity differs")
        return actual

    @contextmanager
    def stream(self, path):
        # One CRT reader globally; all native handles, including its duplicate, share the cap.
        with self._reader_lock:
            with self._count_lock:
                require(Pins._count < MAX_OPEN_HANDLES, "bounded native handle budget exceeded")
                Pins._count += 1
            try:
                handle = self.nodes[path][0]
                if self.windows:
                    import msvcrt
                    process = self.kernel.GetCurrentProcess()
                    duplicate = self.wintypes.HANDLE()
                    require(self.kernel.DuplicateHandle(process, handle, process, self.ctypes.byref(duplicate), 0, False, 2),
                            "cannot duplicate pinned reader")
                    try:
                        fd = msvcrt.open_osfhandle(duplicate.value, os.O_RDONLY | os.O_BINARY)
                    except BaseException:
                        self.kernel.CloseHandle(duplicate)
                        raise
                else:
                    fd = os.dup(handle)
                with os.fdopen(fd, "rb") as stream:
                    stream.seek(0)
                    yield stream
            finally:
                with self._count_lock:
                    Pins._count -= 1

    def hash(self, path, size, digest):
        before = self.opened_identity(path)
        require(before[2] == size, "runtime file size differs from seal")
        with self.stream(path) as stream:
            require(hashlib.file_digest(stream, "sha256").hexdigest() == digest, "runtime file hash differs from seal")
        require(self.opened_identity(path) == before, "runtime file changed while hashing")

    def unlink(self, path):
        require(not self.nodes[path][2] and wa.identity(path.lstat()) == self.nodes[path][1], "delete identity changed")
        self.opened_identity(path)
        self.dispose(path)

    def dispose(self, path):
        if self.windows:
            value = self.ctypes.c_ubyte(1)
            if not self.kernel.SetFileInformationByHandle(self.nodes[path][0], 4, self.ctypes.byref(value), self.ctypes.sizeof(value)):
                raise self.ctypes.WinError(self.ctypes.get_last_error())
            self.close(path)
        else:
            os.unlink(path.name, dir_fd=self.nodes[path.parent][0])
            self.close(path)

    def rmdir(self, path):
        require(self.nodes[path][2] and wa.identity(path.lstat())[:2] == self.nodes[path][1][:2], "directory identity changed")
        require(self.windows, "exact directory deletion requires Windows")
        self.opened_identity(path)
        # FileDispositionInfo refuses nonempty directories; no path-based removal or recursion.
        self.dispose(path)


def tree_members(root, workspace):
    files, directories, signatures = set(), {""}, {}
    with Pins(workspace) as pins:
        pending = [(root, False)]
        while pending:
            parent, closing = pending.pop()
            if closing:
                pins.close(parent)
                continue
            pins.pin(parent, directory=True)
            signatures[parent] = pins.nodes[parent][1][:2]
            pending.append((parent, True))
            with os.scandir(parent) as entries:
                for entry in entries:
                    path = Path(entry.path)
                    # Windows DirEntry's enumeration cache omits file IDs/link counts.
                    info = path.lstat()
                    require(not wa.linked(info), "runtime reparse member")
                    name = path.relative_to(root).as_posix()
                    if stat.S_ISDIR(info.st_mode):
                        directories.add(name)
                        pending.append((path, False))
                    else:
                        ordinary(info, False)
                        files.add(name)
                        signatures[path] = wa.identity(info)
    require(len({name.casefold() for name in files | directories}) == len(files | directories), "runtime case alias")
    return files, directories, signatures


def assert_tree(root, workspace, expected, *, retained_build=False):
    files, directories = expected
    actual_files, actual_dirs, signatures = tree_members(root, workspace)
    # A build tree can retain generated empty directories that are not in its installed archive.
    matching_dirs = directories <= actual_dirs if retained_build else actual_dirs == directories
    require(actual_files == files.keys() and matching_dirs, "runtime member set differs from seal: " + str(root))
    return signatures


def check_identity(path, signatures, directory):
    current = path
    while current in signatures:
        info = current.lstat()
        is_dir = current != path or directory
        ordinary(info, is_dir)
        actual = wa.identity(info)[:2] if is_dir else wa.identity(info)
        require(actual == signatures[current], "runtime member identity changed after inventory")
        current = current.parent


def pin_expected(pins, path, signatures, *, delete):
    pins.pin(path, directory=False, delete=delete)
    current = path
    while current in signatures:
        _, expected, directory = pins.nodes[current]
        actual = expected[:2] if directory else expected
        require(actual == signatures[current], "runtime member identity changed after inventory")
        current = current.parent


def activity_scopes(pair, root):
    if isinstance(pair.closure, ColdUpgrade):
        fixture = root / ".validation" / pair.closure.fixture
    elif isinstance(pair.closure, ProgramCopy):
        fixture = root / pair.closure.scope
    else:
        fixture = (root / pair.target).parent.parent
    return [fixture, (root / pair.source).parent]


def busy(pair, rows, root):
    assert_idle(rows, root, activity_scopes(pair, root))


def assert_idle(rows, root, scopes, tokens=()):
    prefixes = [name for scope in scopes for name in
                (str(scope).replace("\\", "/").casefold(), scope.relative_to(root).as_posix().casefold())]
    require(isinstance(rows, list) and bool(rows), "process inventory unavailable")
    for row in rows:
        require(isinstance(row, dict) and type(row.get("ProcessId")) is int and isinstance(row.get("Name"), str),
                "invalid process inventory")
        if row["ProcessId"] == os.getpid():
            continue
        executable, command = row.get("ExecutablePath"), row.get("CommandLine")
        location = (str(executable or "") + " " + str(command or "")).replace("\\", "/").casefold()
        if any(prefix in location for prefix in prefixes) or any(token.casefold() in location for token in tokens):
            raise ValueError("paired fixture/source has an active process")
        if row["Name"].casefold().startswith("yichen") or row["Name"].casefold() in {"postgres.exe", "msedgewebview2.exe"}:
            require(bool(executable) or bool(command), "relevant process location unavailable")


def process_ids():
    import ctypes
    from ctypes import wintypes
    api = ctypes.WinDLL("psapi", use_last_error=True).EnumProcesses
    api.argtypes = (ctypes.POINTER(wintypes.DWORD), wintypes.DWORD, ctypes.POINTER(wintypes.DWORD))
    api.restype = wintypes.BOOL
    values = (wintypes.DWORD * 65536)()
    used = wintypes.DWORD()
    require(api(values, ctypes.sizeof(values), ctypes.byref(used)) and used.value < ctypes.sizeof(values),
            "live process IDs unavailable")
    return frozenset(values[:used.value // ctypes.sizeof(wintypes.DWORD)])


class Activity:
    def __init__(self, pairs, root, reader, *, guard=None):
        self.pairs, self.root = pairs, root
        self.reader = reader or wa.active_processes
        self.guard = guard
        self.cacheable = reader is None and os.name == "nt"
        self.stamp, self.rows = None, None

    def check(self):
        stamp = process_ids() if self.cacheable else object()
        if stamp != self.stamp:
            for _ in range(PROCESS_SNAPSHOT_ATTEMPTS):
                try:
                    rows = self.reader()
                except Exception as error:
                    raise ValueError(f"process inventory failed ({type(error).__name__})") from error
                for _, pair in self.pairs:
                    busy(pair, rows, self.root)
                if self.guard is not None:
                    self.guard(rows)
                observed = process_ids() if self.cacheable else stamp
                if not self.cacheable or observed <= {row.get("ProcessId") for row in rows}:
                    self.stamp, self.rows = observed, rows
                    return
                # Unrelated short-lived PIDs can invalidate a snapshot; require a fresh complete one.
            raise ValueError("process inventory changed during observation")


NATIVE_OBSERVER = """
$ErrorActionPreference = 'Stop'
[Console]::InputEncoding = [Text.UTF8Encoding]::new($false)
[Console]::OutputEncoding = [Text.UTF8Encoding]::new($false)
Add-Type -Path $env:YICHEN_ARTIFACT_OBSERVER_SOURCE
$bases = [string[]]@(([Console]::ReadLine() | ConvertFrom-Json))
while ($null -ne [Console]::ReadLine()) {
    $scan = [YichenTestObservation.NativeProcessMetadata]::Snapshot($bases)
    [Console]::WriteLine((ConvertTo-Json -InputObject $scan -Depth 4 -Compress))
}
"""


def native_snapshot_ids(snapshot, live, prefixes):
    require(snapshot.get("snapshot_complete") is True and isinstance(snapshot.get("rows"), list)
            and bool(snapshot["rows"]), "native process inventory unavailable")
    ids = set()
    for row in snapshot["rows"]:
        pid, name = row.get("pid"), row.get("name")
        require(type(pid) is int and isinstance(name, str) and pid not in ids, "invalid native process inventory")
        ids.add(pid)
        if pid not in live or pid == os.getpid():
            continue
        image = str(row.get("executable") or "").replace("\\", "/").casefold()
        require(row.get("command_scope_match") is False and not any(prefix in image for prefix in prefixes),
                "paired fixture/source has an active process")
        name = name.casefold()
        if name.startswith("yichen") or name in {"postgres.exe", "pg_ctl.exe"}:
            require(row.get("same_snapshot_process") is True and row.get("command_line_available") is True
                    and row.get("alive") is True, "relevant native process location unavailable")
        if name == "msedgewebview2.exe":
            require(row.get("command_line_available") is True and row.get("alive") is True,
                    "possible fixture WebView command line unavailable")
    return ids


class NativeActivity:
    """Reuse one read-only Toolhelp observer, rather than creating a new PID to refresh every snapshot."""
    def __init__(self, root, scopes, tokens=()):
        self.root = root
        self.prefixes = sorted({x.replace("\\", "/").casefold() for scope in scopes for x in
                                (str(scope), scope.relative_to(root).as_posix())})
        self.tokens = list(tokens)
        self.stamp, self.checked_at = None, 0.0

    def __enter__(self):
        source = self.root / "tools/verify/readonly-process-metadata.cs"
        wa.canonical_plain(self.root, source, directory=False)
        tmp = self.root / ".tmp"
        wa.canonical_plain(self.root, tmp, directory=True)
        overrides = {"TEMP": str(tmp), "TMP": str(tmp), "YICHEN_ARTIFACT_OBSERVER_SOURCE": str(source)}
        env = {key: value for key, value in os.environ.items() if key.upper() not in overrides}
        self.process = subprocess.Popen(["pwsh", "-NoLogo", "-NoProfile", "-NonInteractive", "-Command", NATIVE_OBSERVER],
                                        cwd=self.root, env={**env, **overrides}, stdin=subprocess.PIPE,
                                        stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, text=True, encoding="utf-8",
                                        creationflags=subprocess.CREATE_NO_WINDOW)
        bases = sorted(set(self.prefixes) | {path.replace("/", "\\") for path in self.prefixes} | set(self.tokens))
        try:
            self.process.stdin.write(json.dumps(bases) + "\n")
            self.process.stdin.flush()
        except BaseException:
            self.__exit__()
            raise
        return self

    def __exit__(self, *_):
        try:
            try:
                self.process.stdin.close()
            except OSError:
                pass
            try:
                self.process.wait(timeout=5)
            except subprocess.TimeoutExpired:
                self.process.kill()  # Only this process's private, read-only observer.
                self.process.wait()
        finally:
            self.process.stdout.close()

    def check(self):
        if process_ids() == self.stamp and time.monotonic() - self.checked_at < 1:
            return
        self.process.stdin.write("check\n")
        self.process.stdin.flush()
        raw = self.process.stdout.readline()
        require(bool(raw), "native process observer stopped")
        live = process_ids()
        covered = native_snapshot_ids(unique_json(raw), live, self.prefixes)
        # The atomic snapshot must be complete; a later global PID birth triggers another check,
        # not a failed snapshot. Launchers and each file being reclaimed also have OS sharing guards.
        self.stamp, self.checked_at = live & covered, time.monotonic()


def write_new(path, value):
    with path.open("x", encoding="utf-8") as stream:
        stream.write(json.dumps(value, ensure_ascii=True, indent=2) + "\n")
        stream.flush()
        os.fsync(stream.fileno())


def run_pairs(ids, *, apply, root=ROOT, evidence=None, process_reader=None, partial_plan=None, reviewed_group=None):
    chosen = selected(ids, partial_plan, reviewed_group)
    partial = PARTIAL_PLANS[partial_plan] if partial_plan else None
    root = root.absolute()
    activity = Activity(chosen, root, process_reader)
    evidence_pins = None
    require(not apply or os.name == "nt", "runtime deletion requires the reviewed Windows host")
    if apply:
        if partial or reviewed_group:
            assert_untracked(root, [root / pair.target for _, pair in chosen])
        require(evidence is not None, "new evidence directory required for apply")
        evidence = evidence.absolute()
        require(evidence.is_relative_to(root / ".tmp") and evidence != root / ".tmp", "evidence must be under workspace .tmp")
        wa.plain(root, evidence.parent, directory=True)
        evidence_pins = Pins(root)
        try:
            evidence_pins.pin(evidence.parent, directory=True)
            evidence.mkdir()
            evidence_pins.pin(evidence, directory=True)
            write_new(evidence / "intent.json", {"kind": "explicit_duplicate_runtime_only", "pairs": [name for name, _ in chosen],
                      "reviewed_group": reviewed_group,
                      "partial_plan": partial_plan, "prior_receipt": partial.prior_receipt if partial else None,
                      "targets": [pair.target for _, pair in chosen], "retained_sources": sorted({pair.source for _, pair in chosen})})
        except BaseException:
            evidence_pins.__exit__()
            raise
    report = {"kind": "explicit_duplicate_runtime_only", "mode": "apply" if apply else "verify", "results": [],
              "chunk_members": CHUNK_MEMBERS, "max_pinned_native_handles": MAX_OPEN_HANDLES,
              "partial_plan": partial_plan, "reviewed_group": reviewed_group, "drive_free_before_bytes": shutil.disk_usage(root).free,
              "failure_contract": "Stop without replay; only byte-proved members may already be deleted. A partial tree cannot pass a new full inventory."}
    try:
        with ExitStack() as stack:
            base_pins = stack.enter_context(Pins(root))
            if partial:
                prove_prior_retirement(root, base_pins, partial, chosen)
            if partial or reviewed_group:
                scopes = [scope for _, pair in chosen for scope in activity_scopes(pair, root)]
                tokens, launchers = [], set()
                for _, pair in chosen:
                    if isinstance(pair.closure, ColdUpgrade):
                        profiles, fixture_launchers = prove_closed_upgrade(root, base_pins, pair)
                        tokens.extend(profiles)
                        launchers.update(fixture_launchers)
                    elif isinstance(pair.closure, ProgramCopy):
                        _, fixture_launchers = prove_program_copy(root, base_pins, pair)
                        launchers.update(fixture_launchers)
                    else:
                        launchers.add((root / pair.target).parent / "yichen.exe")
                if process_reader is None and os.name == "nt":
                    activity = stack.enter_context(NativeActivity(root, scopes, tokens))
                else:
                    activity.guard = lambda observed: assert_idle(observed, root, scopes, tokens)
            activity.check()
            if apply and (partial or reviewed_group):
                for path in sorted(launchers):
                    wa.canonical_plain(root, path, directory=False)
                    base_pins.pin(path, directory=False, exclusive=True)
                report["launchers_held_read_only"] = len(launchers)
            groups = {}
            for name, pair in chosen:
                row = {"pair_id": name, "target": pair.target, "retained_source": pair.source,
                       "manifest_sha256": pair.manifest_sha256, "build_id": pair.build_id,
                       "state": "checking/keep", "files_verified": 0, "files_deleted": 0, "logical_bytes_deleted": 0}
                report["results"].append(row)
                target, source, raw, expected = metadata(root, pair)
                remaining = remaining_inventory(expected, partial)
                for runtime in (source, target):
                    base_pins.pin(runtime, directory=True)
                    base_pins.pin(runtime.parent / MANIFEST, directory=False)
                    with base_pins.stream(runtime.parent / MANIFEST) as stream:
                        require(stream.read(MAX_MANIFEST + 1) == raw, "original manifest changed")
                key = (source, pair.manifest_sha256)
                if key not in groups:
                    groups[key] = {"expected": expected, "remaining": remaining,
                                   "source_signatures": assert_tree(source, root, expected, retained_build=pair.retained_build),
                                   "retained_build": pair.retained_build, "targets": []}
                group = groups[key]
                require(group["expected"] == expected, "retained source declaration differs between targets")
                group["targets"].append((target, assert_tree(target, root, remaining), row))
                if partial:
                    row["previously_deleted_files"] = partial.removed_prefix_members
            report["source_files_hashed"] = 0
            for (source, _), group in groups.items():
                files, directories = group["expected"]
                remaining, _ = group["remaining"]
                names = sorted(files)
                for at in range(0, len(names), CHUNK_MEMBERS):
                    activity.check()
                    with Pins(root) as pins:
                        members = []
                        for relative in names[at:at + CHUNK_MEMBERS]:
                            size, digest = files[relative]
                            original = source / relative
                            pin_expected(pins, original, group["source_signatures"], delete=False)
                            pins.hash(original, size, digest)
                            report["source_files_hashed"] += 1
                            copies = []
                            if relative in remaining:
                                for target, signatures, row in group["targets"]:
                                    path = target / relative
                                    pin_expected(pins, path, signatures, delete=apply)
                                    pins.hash(path, size, digest)
                                    row["files_verified"] += 1
                                    copies.append((path, row, size))
                            members.append(copies)
                        activity.check()
                        if apply:
                            # Every source handle in this chunk is still writer/deleter excluding.
                            for copies in members:
                                for path, row, size in copies:
                                    row["state"] = "deleting/runtime-only"
                                    pins.unlink(path)
                                    row["files_deleted"] += 1
                                    row["logical_bytes_deleted"] += size
                            if report["source_files_hashed"] % 8192 == 0:
                                print(json.dumps({"reviewed_group": reviewed_group, "source_files_hashed": report["source_files_hashed"],
                                                  "files_deleted": sum(row["files_deleted"] for row in report["results"])}), flush=True)
                for target, signatures, row in group["targets"]:
                    row.update(files=len(remaining), logical_bytes=sum(size for size, _ in remaining.values()))
                    if apply:
                        for relative in sorted(directories, key=lambda name: (name.count("/"), len(name)), reverse=True):
                            path = target / relative
                            check_identity(path, signatures, True)
                            if path in base_pins.nodes:
                                base_pins.close(path)
                            with Pins(root) as pins:
                                pins.pin(path, directory=True, delete=True)
                                check_identity(path, signatures, True)
                                pins.rmdir(path)
                        row["state"] = "deleted/runtime-only"
                    else:
                        row["state"] = "verified/not-deleted"
                require(assert_tree(source, root, group["expected"], retained_build=group["retained_build"]) == group["source_signatures"],
                        "retained source metadata changed after proof consumption")
            report.update(status="completed", source_hash_passes=len(groups))
    except (OSError, ValueError, KeyError, TypeError, subprocess.SubprocessError) as error:
        report.update(status="stopped/keep-remainder", error=str(error))
    except BaseException:
        report.update(status="interrupted/keep-remainder", error="unexpected interruption; do not replay a partial tree")
        raise
    finally:
        report["drive_free_after_bytes"] = shutil.disk_usage(root).free
        if apply:
            try:
                write_new(evidence / "result.json", report)
            finally:
                evidence_pins.__exit__()
    return report


def verify_pairs(ids, *, root=ROOT, process_reader=None):
    return run_pairs(ids, apply=False, root=root, process_reader=process_reader)


def apply_pairs(ids, evidence, *, root=ROOT, process_reader=None):
    return run_pairs(ids, apply=True, root=root, evidence=evidence, process_reader=process_reader)


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("mode", choices=("list", "verify", "apply"), nargs="?", default="list")
    parser.add_argument("--pair", action="append", default=[])
    parser.add_argument("--evidence", type=Path)
    scope = parser.add_mutually_exclusive_group()
    scope.add_argument("--partial-plan", choices=PARTIAL_PLANS)
    scope.add_argument("--reviewed-group", choices=tuple(UPGRADE_GROUPS) + tuple(PROGRAM_GROUPS))
    args = parser.parse_args(argv)
    if args.mode == "list":
        require(not args.pair and args.evidence is None and args.partial_plan is None and args.reviewed_group is None,
                "list does not accept execution arguments")
        print(json.dumps(list_candidates(), ensure_ascii=True, indent=2))
        return 0
    report = run_pairs(args.pair, apply=args.mode == "apply", evidence=args.evidence, partial_plan=args.partial_plan,
                       reviewed_group=args.reviewed_group)
    print(json.dumps(report, ensure_ascii=True, indent=2))
    return int(report["status"] != "completed")


if __name__ == "__main__":
    try:
        sys.exit(main())
    except (OSError, ValueError, KeyError, TypeError) as error:
        sys.exit(f"Duplicate runtime cleanup stopped: {error}")
