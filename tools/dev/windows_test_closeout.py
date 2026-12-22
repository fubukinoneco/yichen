"""Report the registered outputs of one Windows test package; never clean them."""
from __future__ import annotations

import argparse
from collections import defaultdict
import hashlib
import json
import os
from pathlib import Path
import re
import sys

if __name__ == "__main__":
    sys.dont_write_bytecode = True
    import workspace_artifacts as wa
else:
    from . import workspace_artifacts as wa


PHASE = {
    "mirror_dependency": "prepare", "mirror_target": "build", "program": "build",
    "full_volume": "archive", "package_control": "archive", "installer": "installer",
    "verify_install": "verify", "verify_stage": "verify", "fresh_install": "fresh",
    "upgrade_slot": "upgrade", "upgrade_backup": "upgrade", "online_delta": "online",
    "online_control": "online",
}
PHASE_ORDER = ("plan", "prepare", "gate", "build", "archive", "verify", "installer", "fresh", "upgrade", "online", "unassigned")
EXTRA_PHASE = {
    "build_evidence": "build", "package_evidence": "installer", "mirror_work": "build",
    "gate_evidence": "gate", "online_evidence": "online",
    "verify_evidence": "verify", "fresh_evidence": "fresh", "notices": "installer",
    "bundle_evidence": "installer", "bundle_volume": "installer",
    "upgrade_temporary": "upgrade", "upgrade_control": "upgrade", "upgrade_tasks": "upgrade",
    "setup_review": "upgrade", "online_review": "online",
}
MEDIA = {"full_volume", "package_control", "installer", "online_delta", "online_control",
         "package_evidence", "bundle_volume"}
FILES = MEDIA - {"package_evidence"} | {
    "build_evidence", "online_evidence", "verify_evidence", "fresh_evidence", "notices",
    "setup_review", "online_review", "bundle_evidence",
}
MEASURE_DIRS = {"mirror_dependency", "mirror_target", "mirror_work", "program", "verify_stage", "managed_scratch"}
MIRROR_PATHS = {
    "mirror_dependency": ("node_modules", ".cache", "var/build-tools", "var/vendor"),
    "mirror_work": ("var/build", "var/test", "build/bdist.win-amd64", "build/lib",
                    "build/runtime", "build/yichen-desktop-ui"),
    "gate_evidence": (".validation/native",),
    "online_evidence": (".validation/delta-evidence.json",),
    "mirror_target": ("target",),
}
REASONS = {
    "closed": {"reproducible", "temporary"},
    "retired": {"reviewed_retirement"},
    "retained": {"exact_input", "unique_source", "media", "evidence", "protected_data", "recovery_point"},
    "referenced": {"next_recipe", "rolling_upgrade", "pending_gate"},
    "open": {"failed", "active", "unverified"},
}
MANIFEST = "yichen-release-manifest.json"
DESCRIPTOR = "installer-program.json"
DELTA_INDEX = "update-delta.json"
HEX = re.compile(r"[0-9a-f]{64}")
RUN_ID = re.compile(r"[0-9a-f]{32}")
DS = re.compile(r"ds-(?:stage-)?([0-9a-f]{12})")
VOLUME = re.compile(r"program\.zip(?:\.[0-9]{3})?")
DELTA_VOLUME = re.compile(r"delta-[0-9]{3}\.bin")
BUNDLE_VOLUME = re.compile(r"YiChen-[a-zA-Z0-9.+-]+-Windows-x64-Setup\.zip(?:\.[0-9]{3})?")
BUNDLE_PROOF = "bundle-integrity.json"
NOTE_FILES = {"update.json", "update.json.minisig"}
DELTA_FILES = {DELTA_INDEX, DELTA_INDEX + ".minisig", "delta-manifest.json"}
ONLINE_CONTROLS = NOTE_FILES | DELTA_FILES
SMOKE = re.compile(r"desktop-launch-smoke-[a-f0-9]{32}")
UPGRADE_STATE = re.compile(r"yc-[0-9a-f]{12}")
MIXED_UPGRADE = {"upgrade_slot", "upgrade_backup", "upgrade_temporary", "upgrade_control", "upgrade_tasks"}
SENSITIVE = {
    ".git", ".agents", ".codex", ".aws", ".secrets", ".ssh", ".minisign", ".gnupg",
    "data", "resource-data", "user data", "identity", "identities", "old-data", "credentials",
    "pg_version", "webview", "pgdata", "uploads", "backups",
}
PART = re.compile(r"[a-zA-Z0-9_. -]{1,120}")
OWNER = re.compile(r"[a-zA-Z0-9][a-zA-Z0-9_.-]{0,63}")
METADATA_LIMIT = 32 * 1024**2


def relative(value):
    if not isinstance(value, str) or len(value) > 900 or any(
        not PART.fullmatch(part) or part != part.strip() or part.endswith(".")
        or wa.DEVICE_NAME.fullmatch(part) or part.casefold() in SENSITIVE
        for part in value.split("/")
    ):
        raise ValueError("expected an ordinary workspace-relative path with '/' separators")
    return Path(value)


def ordinary(root, path, *, directory):
    try:
        info = wa.plain(root, root / path, directory=directory)
    except ValueError:
        raise ValueError("linked or non-ordinary path or ancestor") from None
    if not directory and info.st_nlink != 1:
        raise ValueError("hard-linked file")
    return info


def pairs(items):
    obj = dict(items)
    if len(obj) != len(items):
        raise ValueError("duplicate JSON keys")
    return obj


def metadata(root, path, limit=METADATA_LIMIT):
    info = ordinary(root, path, directory=False)
    if not 0 < info.st_size <= limit:
        raise ValueError("empty or oversized metadata")
    with (root / path).open("rb") as stream:
        opened = os.fstat(stream.fileno())
        if wa.identity(opened) != wa.identity(info) or opened.st_nlink != 1:
            raise ValueError("metadata identity changed")
        raw = stream.read(limit + 1)
    if len(raw) != info.st_size or wa.identity(ordinary(root, path, directory=False)) != wa.identity(info):
        raise ValueError("metadata changed during read")
    try:
        obj = json.loads(raw, object_pairs_hook=pairs)
    except (UnicodeError, RecursionError, ValueError):
        raise ValueError("invalid JSON metadata") from None
    if not isinstance(obj, dict):
        raise ValueError("metadata must be a JSON object")
    return obj, hashlib.sha256(raw).hexdigest()


def fresh_build(path, mirror, round_root):
    # The executing verifier owns both its .validation evidence and build inputs.
    # Support a short standalone evidence root or an explicitly scoped round.
    for owner in (mirror, Path()):
        validation = owner / ".validation"
        fresh = validation / round_root.name / "fresh"
        if path.parent.parent == validation or path.parent == fresh or path.parent.parent == fresh:
            return owner / "build"
    return None


def scoped(kind, path, program, mirror, round_root):
    parent, name, parts = path.parent, path.name, path.parts
    if path == program:
        return kind == "program"
    media = parent.parent in {mirror / "build", round_root / "media"} and parent != program
    validation = {Path(".validation"), mirror / ".validation"}
    if kind == "notices":
        return (media or parent in {round_root, mirror / "build", round_root / "media"}) and (
            name.startswith("YiChen-") and name.endswith("-Notices-and-Sources.zip"))
    if kind == "package_evidence" and parent == round_root / "packaging":
        return True
    if kind == "online_evidence" and parent == round_root and name == "delta-evidence.json":
        return True
    if kind == "bundle_evidence":
        return path == round_root / BUNDLE_PROOF
    if kind == "bundle_volume":
        return parent == round_root / "media/bundle" and bool(BUNDLE_VOLUME.fullmatch(name))
    if kind in MEDIA:
        if not media:
            return False
        return {
            "full_volume": bool(VOLUME.fullmatch(name)), "installer": path.suffix == ".exe",
            "package_control": name in {DESCRIPTOR, "installer-program-verification.json", "archive-files.txt"}
            or name.endswith(".exe.json"),
            "online_delta": bool(DELTA_VOLUME.fullmatch(name)),
            "online_control": name in ONLINE_CONTROLS or bool(VOLUME.fullmatch(name)),
            "package_evidence": name.endswith(".exe.packaging-evidence"),
        }.get(kind, False)
    if kind in MIRROR_PATHS:
        return path in [mirror / label for label in MIRROR_PATHS[kind]] or (
            kind == "mirror_dependency" and parent == mirror / ".validation"
            and re.fullmatch(r"nsis-[0-9]+(?:\.[0-9]+)+", name) is not None
        )
    if kind in {"verify_install", "verify_stage"}:
        return parent in validation and bool(DS.fullmatch(name)) and (
            name.startswith("ds-stage-") == (kind == "verify_stage")
        )
    if kind == "verify_evidence":
        return (name == "sealed-program-install.json" and bool(SMOKE.fullmatch(parent.name))
                and parent.parent in {Path("runtime_state"), mirror / "runtime_state"})
    if kind in {"fresh_evidence", "fresh_install"}:
        expected = "receipt.json" if kind == "fresh_evidence" else "installed-baseline"
        return name == expected and fresh_build(path, mirror, round_root) is not None
    return {
        "build_evidence": path == program.with_name(program.name + ".source-inputs.json"),
        "upgrade_slot": len(parts) == 2 and parts[0] == ".work",
        "upgrade_backup": len(parts) == 4 and parts[0] == ".work" and parts[2:] == ("i", ".yu"),
        "upgrade_temporary": len(parts) == 3 and parts[0] == ".work" and bool(re.fullmatch("t-[0-9a-f]{8}", name)),
        "upgrade_control": len(parts) == 3 and parts[0] == ".work" and bool(UPGRADE_STATE.fullmatch(name)),
        "upgrade_tasks": (len(parts) == 4 and parts[0] == ".work" and name == "update"
                          and bool(UPGRADE_STATE.fullmatch(parent.name))),
        "setup_review": parent.is_relative_to(round_root) and name == "review.json",
        "online_review": parent.is_relative_to(round_root) and name == "online-rehearsal.json",
    }.get(kind, False)


def same_candidate(header, candidate):
    return isinstance(header, dict) and all(
        header.get(key) == candidate[key] for key in ("version", "build_id", "manifest_sha256"))


def is_digest(value):
    return isinstance(value, str) and bool(HEX.fullmatch(value))


def children(root, path):
    try:
        ordinary(root, path, directory=True)
    except FileNotFoundError:
        return []
    return sorted((item.relative_to(root) for item in (root / path).iterdir()), key=lambda p: p.as_posix())


def upgrade_paths(root, slot):
    """A rolling installation shares helpers and old temp across hops. Never list their contents."""
    for path in children(root, slot):
        if re.fullmatch("t-[0-9a-f]{8}", path.name):
            yield "upgrade_temporary", path
        elif UPGRADE_STATE.fullmatch(path.name):
            yield "upgrade_control", path
            tasks = path / "update"
            try:
                ordinary(root, tasks, directory=True)
            except FileNotFoundError:
                continue
            yield "upgrade_tasks", tasks
        elif path.name.startswith(("t-", "yc-")):
            raise ValueError("unrecognized rolling-installation sibling; preserve for review")


def issue_text(error):
    if isinstance(error, FileNotFoundError):
        return "missing path or evidence"
    if isinstance(error, OSError):
        return "path or evidence unreadable"
    return str(error)


def registration_path(registration):
    ledger = relative(registration)
    if len(ledger.parts) != 3 or ledger.parts[0] != ".validation" or ledger.name != "windows-test-closeout.json":
        raise ValueError("registration must be .validation/<round>/windows-test-closeout.json")
    return ledger


def read_candidate(root, name):
    manifest = relative(name)
    program, mirror = manifest.parent, manifest.parent.parent.parent
    if (manifest.name != MANIFEST or program.parent.name != "build" or not mirror.parts
            or not ((len(mirror.parts) == 2 and mirror.parts[0] == "build")
                    or (len(mirror.parts) in {3, 4} and mirror.parts[0] == ".validation" and mirror.name == "tree"))):
        raise ValueError("candidate manifest is not in a frozen mirror's build output")
    seal, digest = metadata(root, manifest)
    version, build_id = seal.get("version"), seal.get("build_id")
    if (not isinstance(version, str) or not re.fullmatch(r"[0-9]+\.[0-9]+\.[0-9]+(?:[-+][0-9a-zA-Z.-]+)?", version)
            or not isinstance(build_id, str) or not HEX.fullmatch(build_id) or seal.get("platform") != "windows-x86_64"
            or not isinstance(seal.get("program_files"), list) or not seal["program_files"]):
        raise ValueError("wrong sealed candidate")
    return program, mirror, seal, {"manifest": name, "build_id": build_id, "manifest_sha256": digest}


def mirror_paths(root, mirror):
    paths = {mirror / p for names in MIRROR_PATHS.values() for p in names}
    paths.update(p for p in children(root, mirror / ".validation")
                 if p.name.startswith(("nsis-", "ds-")))
    return paths


def receipt_path(root, value):
    """Convert a producer's absolute local path; never follow a redirect or echo a foreign path."""
    if not isinstance(value, str):
        raise ValueError("missing absolute producer path")
    path = Path(value.removeprefix("\\\\?\\") if os.name == "nt" else value)
    if not path.is_absolute() or not path.is_relative_to(root):
        raise ValueError("external or relative producer path; report separately without measuring")
    return relative(path.relative_to(root).as_posix())


def review_path(root, value):
    # The rolling gate accepts workspace-relative references as well as local absolute paths.
    if isinstance(value, str) and not Path(value).anchor:
        return relative(Path(value).as_posix())
    return receipt_path(root, value)


def verify_pair(path):
    job = DS.fullmatch(path.name)[1]
    return path.with_name(f"ds-{job}"), path.with_name(f"ds-stage-{job}")


def review_slots(root, path, kind, candidate):
    """Read only the review index and referenced file attributes, never the installed workspace."""
    record, _ = metadata(root, path, 2 << 20)
    setup = kind == "setup_review"
    expected = "public_windows_setup_rehearsal" if setup else "public_windows_online_rehearsal"
    if (record.get("schema_version") != (2 if setup else 1) or record.get("kind") != expected
            or not same_candidate(record.get("target"), candidate)):
        raise ValueError("rehearsal index does not bind this candidate")
    cases = record.get("cases") if setup else [record]
    if not isinstance(cases, list) or not cases or len(cases) > 128:
        raise ValueError("missing or excessive rehearsal inventory")
    slots = set()
    for case in cases:
        if not isinstance(case, dict):
            raise ValueError("invalid rehearsal record")
        install = review_path(root, case.get("installation"))
        slot = install.parent
        if (slot.parent != Path(".work") or not re.fullmatch("ugproof-[a-f0-9]{12}", slot.name)
                or install.name != "i" or slot in slots):
            raise ValueError("reused or unbound installation in rehearsal index")
        slots.add(slot)
        if not setup:
            continue
        refs = case.get("artifacts")
        if (not is_digest(case.get("source_build_id")) or case.get("scenario") not in (
                "fresh", "upgraded", "full_slots", "protected_local_024")
                or not isinstance(refs, dict) or not {"setup_started", "setup_exit", "result", "journal"} <= refs.keys()):
            raise ValueError("incomplete Setup rehearsal reference list")
        paths = set()
        for ref in refs.values():
            if not isinstance(ref, dict) or not is_digest(ref.get("sha256")):
                raise ValueError("invalid rehearsal evidence reference")
            evidence = review_path(root, ref.get("path"))
            if (not evidence.is_relative_to(path.parent) or evidence == path or evidence in paths
                    or not ordinary(root, evidence, directory=False).st_size):
                raise ValueError("rehearsal evidence must be distinct and local to its index")
            paths.add(evidence)
    return record, slots


def draft(root, registration, args):
    """Collect bounded candidates only. The recipe owner must supply the actual closure evidence."""
    ledger = registration_path(registration)
    if not args.owner or not OWNER.fullmatch(args.owner):
        raise ValueError("draft requires an owner alias")
    program, mirror, seal, pin = read_candidate(root, args.draft_from)
    rows, seen = [], set()
    verify, slots = set(), {relative(slot) for slot in args.upgrade_slot}

    def add(kind, path):
        name = relative(path.as_posix()).as_posix()
        if name.casefold() in seen or not scoped(kind, path, program, mirror, ledger.parent):
            raise ValueError("duplicate or out-of-scope draft anchor")
        seen.add(name.casefold())
        rows.append({"kind": kind, "path": name, "state": "open", "reason": "unverified", "evidence": None})

    add("program", program)
    for name, kind in (("delta-evidence.json", "online_evidence"), (BUNDLE_PROOF, "bundle_evidence"),
                       (f"YiChen-{seal['version']}-Notices-and-Sources.zip", "notices")):
        path = ledger.parent / name
        try:
            ordinary(root, path, directory=False)
        except FileNotFoundError:
            continue
        add(kind, path)
    for path in children(root, ledger.parent / "media/bundle"):
        if scoped("bundle_volume", path, program, mirror, ledger.parent):
            add("bundle_volume", path)
    for path in sorted(mirror_paths(root, mirror) | {program.with_name(program.name + ".source-inputs.json")}):
        if path == program:
            continue
        if DS.fullmatch(path.name):
            verify.add(verify_pair(path))
            continue
        kind = next((k for k in (*MIRROR_PATHS, "build_evidence")
                     if scoped(k, path, program, mirror, ledger.parent)), None)
        if kind:
            try:
                ordinary(root, path, directory=kind not in FILES)
            except FileNotFoundError:
                continue
            add(kind, path)
    for base in (mirror / "build", ledger.parent / "media"):
        for path in children(root, base):
            if scoped("notices", path, program, mirror, ledger.parent):
                add("notices", path)
        for directory in ("setup", "delta", "online"):
            for path in children(root, base / directory):
                for kind in ("installer", "package_evidence", "package_control", "notices", "online_delta",
                             "online_control" if directory != "setup" else "full_volume"):
                    if scoped(kind, path, program, mirror, ledger.parent):
                        add(kind, path)
                        break
    for row in list(rows):
        if row["kind"] != "installer":
            continue
        try:
            compiler, _ = metadata(root, Path(row["path"] + ".json"), 1024**2)
            proof = receipt_path(root, compiler.get("packaging_evidence_root"))
        except (FileNotFoundError, ValueError):
            continue  # The formal check reports missing or unsupported proof paths.
        if proof.as_posix().casefold() not in seen and scoped("package_evidence", proof, program, mirror, ledger.parent):
            add("package_evidence", proof)
    for run_id in args.verify_id:
        if not re.fullmatch("[0-9a-f]{12}", run_id):
            raise ValueError("invalid Verify run id")
        verify.add(verify_pair(Path(".validation") / f"ds-{run_id}"))
    for key, kind in (("verify_receipt", "verify_evidence"), ("setup_review", "setup_review"),
                      ("online_review", "online_review"), ("notices", "notices")):
        for anchor in getattr(args, key):
            path = relative(anchor)
            if path.as_posix().casefold() not in seen:
                add(kind, path)
            if kind == "verify_evidence":
                header, _ = metadata(root, path, 1024**2)
                target = receipt_path(root, header.get("target_root"))
                if not scoped("verify_install", target, program, mirror, ledger.parent):
                    raise ValueError("unexpected Verify receipt target")
                verify.add(verify_pair(target))
            elif kind in {"setup_review", "online_review"}:
                _, found = review_slots(root, path, kind, {**pin, "version": seal["version"]})
                slots.update(found)
    for installed, stage in sorted(verify):
        add("verify_install", installed)
        add("verify_stage", stage)
    for fresh in args.fresh_root:
        receipt = relative(fresh) / "receipt.json"
        add("fresh_evidence", receipt)
        try:
            header, _ = metadata(root, receipt, 1024**2)
        except FileNotFoundError:
            continue
        if header.get("temporary_root") is not None:
            continue
        try:
            target = receipt_path(root, header.get("installed_program"))
        except ValueError:
            continue  # Keep the receipt; the report must hold instead of inspecting an external mount.
        add("fresh_install", target)
    for anchor in sorted(slots):
        add("upgrade_slot", anchor)
        add("upgrade_backup", anchor / "i/.yu")
        for kind, path in upgrade_paths(root, anchor):
            add(kind, path)
            if kind == "upgrade_temporary":
                rows[-1]["usage"] = None
    runs = {}
    for binding in args.run:
        phase, _, run_id = binding.partition("=")
        if phase not in PHASE_ORDER[:-1] or not RUN_ID.fullmatch(run_id):
            raise ValueError("expected --run phase=32-lowercase-hex-id")
        # The runner creates the evidence directory, not the logs. Only suggest an actual
        # nonempty file of the requested phase from this exact run. Never read its contents.
        record = Path(wa.RUNS) / run_id / "evidence" / f"{phase.title()}.log"
        try:
            found = record.as_posix() if ordinary(root, record, directory=False).st_size else None
        except FileNotFoundError:
            found = None
        if run_id in runs:
            first = runs[run_id]
            if phase == first["phase"] or phase in first.get("covers", {}):
                raise ValueError("duplicate phase in one managed run")
            first.setdefault("covers", {})[phase] = found
        else:
            runs[run_id] = {"id": run_id, "phase": phase, "evidence": found}
    return {"schema_version": 1, "kind": "windows_test_closeout", "round_id": ledger.parent.name,
            "owner": args.owner, "candidate": pin, "artifacts": rows,
            "managed_runs": list(runs.values()), "not_in_recipe": {}}


def transport_remainders(root, path, kind, seal):
    if kind == "verify_stage":
        names = ["assembled-program.zip"]
    else:
        names = []
        for member in seal["program_files"]:
            name = member.get("path") if isinstance(member, dict) else None
            if not isinstance(name, str):
                raise ValueError("invalid sealed program member")
            if name.startswith("runtime/") and name.lower().endswith(".zip"):
                names.append(relative(name))
        if len(names) > 512 or len(names) != len(set(names)):
            raise ValueError("ambiguous or excessive transport inventory")
    residuals = []
    for name in names:
        try:
            info = ordinary(root, path / name, directory=False)
        except FileNotFoundError:
            continue
        residuals.append({"path": (path / name).as_posix(), "logical_bytes": info.st_size})
    return residuals


def bind_members(directory, members, registered, observed, pattern):
    if not isinstance(members, list) or not members or any(
        not isinstance(part, dict) or not isinstance(part.get("name"), str) or not pattern.fullmatch(part["name"])
        or type(part.get("size_bytes")) is not int or part["size_bytes"] <= 0
        or not is_digest(part.get("sha256")) for part in members
    ):
        raise ValueError("malformed volume listing")
    expected = {directory / part["name"]: part["size_bytes"] for part in members}
    actual = {p for p in registered if p.parent == directory and pattern.fullmatch(p.name)}
    if len(expected) != len(members) or expected.keys() != actual:
        raise ValueError("volume registration does not match the exact descriptor/index set")
    for path, size in expected.items():
        if path in observed and observed[path].st_size != size:
            raise ValueError("a registered volume has the wrong length")


def check_bundle(root, path, candidate, compiled, descriptors, registered, observed):
    # The optional delivery ZIP is a separate copy, not part of the Setup archive.
    proof, _ = metadata(root, path, 1024**2)
    version = candidate["version"]
    if (proof.get("schema_version") != 1 or proof.get("build_id") != candidate["build_id"]
            or proof.get("version") != version or proof.get("status") != "package_integrity_checked_not_installation_accepted"):
        raise ValueError("bundle receipt does not bind this candidate")
    sources = [p for p, meta in compiled.items() if p.name == f"YiChen-{version}-Setup.exe"
               and meta["program_archive"]["descriptor_sha256"] == proof.get("descriptor_sha256")]
    if len(sources) != 1:
        raise ValueError("bundle lacks a distinct registered Setup and descriptor")
    installer = sources[0]
    archive, _ = descriptors[installer.with_name(DESCRIPTOR)]
    packed = archive.get("program")
    parts = packed.get("parts") if isinstance(packed, dict) else None
    if not isinstance(parts, list) or not parts or not all(isinstance(row, dict) for row in parts):
        raise ValueError("bundle source has no valid archive parts")
    members = [installer.name, *(f"payload/{row.get('name')}" for row in parts), "INSTALL.txt", "repair.bat"]
    if proof.get("members") != members:
        raise ValueError("bundle members do not match Setup and the complete volume set")
    volumes = proof.get("volumes")
    bind_members(path.parent / "media/bundle", volumes, registered, observed, BUNDLE_VOLUME)
    name = f"YiChen-{version}-Windows-x64-Setup.zip"
    for index, row in enumerate(volumes, 1):
        if row["name"] != (name if len(volumes) == 1 else f"{name}.{index:03}"):
            raise ValueError("bundle volume sequence or version differs")


class _RoundInventory:
    """A one-shot cross-check of one candidate. Declarations are never facts of observed presence."""

    def __init__(self, root, registration):
        self.root = root.absolute()
        self.ledger = registration_path(registration)
        self.round_root = self.ledger.parent
        self.spec, self.registration_digest = metadata(self.root, self.ledger, 1024**2)
        self._bind_candidate()
        self.omissions = self.spec["not_in_recipe"]
        self.issues, self.rows = [], []
        self.runs, self.named = {}, set()
        self.declared, self.observed = defaultdict(list), {}
        self.descriptors, self.compiled, self.package_proofs = {}, {}, set()
        self.projections, self.installations = set(), set()
        self.expected_stages, self.observed_stages, self.lane_slots = {}, {}, {}

    def _bind_candidate(self):
        if (set(self.spec) != {"schema_version", "kind", "round_id", "owner", "candidate", "artifacts", "managed_runs",
                          "not_in_recipe"}
                or type(self.spec["schema_version"]) is not int or self.spec["schema_version"] != 1
                or not isinstance(self.spec["owner"], str) or not OWNER.fullmatch(self.spec["owner"])
                or self.spec["kind"] != "windows_test_closeout" or self.spec["round_id"] != self.round_root.name
                or not isinstance(self.spec["artifacts"], list) or not isinstance(self.spec["managed_runs"], list)
                or not isinstance(self.spec["not_in_recipe"], dict) or set(self.spec["not_in_recipe"]) - {"upgrade", "online"}):
            raise ValueError("invalid or wrong-round registration")
        pin = self.spec["candidate"]
        if not isinstance(pin, dict) or set(pin) != {"manifest", "build_id", "manifest_sha256"} or any(
            not isinstance(pin[key], str) or not HEX.fullmatch(pin[key]) for key in ("build_id", "manifest_sha256")
        ):
            raise ValueError("invalid candidate binding")
        self.program, self.mirror, self.seal, actual = read_candidate(self.root, pin["manifest"])
        self.digest, self.version = actual["manifest_sha256"], self.seal["version"]
        if actual != pin:
            raise ValueError("wrong sealed candidate")
        self.candidate = {**pin, "version": self.version}

    def evidence(self, value, *, run_id=None, retirement=False):
        path = relative(value)
        owned = path.is_relative_to(self.round_root) and path != self.ledger and path != self.round_root
        if not retirement:
            owned |= any(path.is_relative_to(Path(wa.RUNS) / key / "evidence") for key in (
                [run_id] if run_id is not None else self.runs
            ))
        if not owned or ordinary(self.root, path, directory=False).st_size <= 0:
            raise ValueError("evidence must be a nonempty file in this round's durable evidence or registered job evidence")
        return path.as_posix()

    def register_runs(self):
        covered = set()
        for index, run in enumerate(self.spec["managed_runs"], 1):
            try:
                if (not isinstance(run, dict) or not {"id", "phase", "evidence"} <= set(run)
                        or set(run) - {"id", "phase", "evidence", "retirement_evidence", "covers"}
                        or not isinstance(run["id"], str) or not RUN_ID.fullmatch(run["id"]) or run["id"] in self.runs
                        or run["phase"] not in PHASE_ORDER[:-1]):
                    raise ValueError("missing, duplicate, or invalid managed run binding")
                extra = run.get("covers", {})
                if (not isinstance(extra, dict) or any(phase not in PHASE_ORDER[:-1] for phase in extra)
                        or run["phase"] in extra):
                    raise ValueError("invalid combined job coverage")
                covered.update([run["phase"], *extra])
                self.runs[run["id"]] = run
            except ValueError as error:
                self.issues.append({"managed_run_index": index, "issue": issue_text(error)})
        for phase, document in self.omissions.items():
            try:
                self.evidence(document, retirement=True)
                if phase in covered:
                    raise ValueError("omitted phase has a managed job")
            except (OSError, ValueError) as error:
                self.issues.append({"phase": phase, "issue": issue_text(error)})
        if not self.runs:
            self.issues.append({"kind": "managed_run", "issue": "no managed runs registered"})
        for phase in PHASE_ORDER[:8]:
            if phase not in covered:
                self.issues.append({"phase": phase, "issue": "missing managed phase or combined job coverage"})

    def register_artifacts(self):
        all_phases = PHASE | EXTRA_PHASE
        for index, item in enumerate(self.spec["artifacts"], 1):
            row = None
            try:
                fields = {"kind", "path", "state", "reason", "evidence"}
                if not isinstance(item, dict) or not fields <= set(item) or set(item) - fields - {"consumer", "usage"}:
                    raise ValueError("invalid artifact declaration")
                kind, state, reason = item["kind"], item["state"], item["reason"]
                if (not isinstance(kind, str) or kind not in all_phases or not isinstance(state, str)
                        or state not in REASONS or not isinstance(reason, str) or reason not in REASONS[state]):
                    raise ValueError("unknown artifact, state, or reason code")
                path = relative(item["path"])
                if not scoped(kind, path, self.program, self.mirror, self.round_root) or path.as_posix().casefold() in self.named:
                    raise ValueError("artifact overlaps another declaration or is outside its kind's scope")
                row = {"phase": all_phases[kind], "kind": kind, "path": path.as_posix(),
                       "declared_state": state, "state": "unproved", "reason": reason}
                self.named.add(path.as_posix().casefold())
                self.declared[kind].append(path)
                self.rows.append(row)
                if kind in MIXED_UPGRADE and state in {"closed", "retired"}:
                    raise ValueError("mixed upgrade roots must retain their data and recovery evidence")
                if kind == "upgrade_temporary":
                    if item.get("usage") not in ("this_round", "prior_only"):
                        raise ValueError("temporary work needs explicit this_round or prior_only usage")
                    row["usage"] = item["usage"]
                elif "usage" in item:
                    raise ValueError("only a temporary work directory declares per-round usage")
                elif kind in MIXED_UPGRADE:
                    row["usage"] = "shared_installation"
                if (kind.endswith("_evidence") or kind in {"program", "online_review", "setup_review"}) \
                        and state in {"closed", "retired"}:
                    raise ValueError("retain the source, seal and evidence outside disposable work")
                if self.version == "0.2.6" and kind.startswith("online_"):
                    raise ValueError("0.2.6 is local Setup only; unexpected online artifacts")
                if all_phases[kind] in self.omissions:
                    raise ValueError("declared omission conflicts with a registered artifact")
                report_evidence = self.evidence(item["evidence"], retirement=state == "retired")
                if Path(report_evidence) == path or Path(report_evidence).is_relative_to(path):
                    raise ValueError("evidence is inside the artifact it describes")
                row["evidence"] = report_evidence
                if (state == "referenced") != ("consumer" in item):
                    raise ValueError("referenced state requires an exact consumer file")
                if state == "referenced":
                    consumer = relative(item["consumer"])
                    if (consumer.parts[0] not in {"tools", ".validation"} or consumer.is_relative_to(path)
                            or consumer in {self.ledger, Path(report_evidence)}):
                        raise ValueError("consumer must name a repo tool or recorded recipe")
                    if not ordinary(self.root, consumer, directory=False).st_size:
                        raise ValueError("consumer cannot be empty")
                    row["consumer"] = consumer.as_posix()
                try:
                    info = ordinary(self.root, path, directory=kind not in FILES)
                except FileNotFoundError:
                    if state != "retired":
                        raise
                else:
                    if state == "retired":
                        raise ValueError("declared absent but still present")
                    self.observed[path] = info
                row["state"] = state
                if state == "open":
                    self.issues.append({"path": row["path"], "issue": "artifact is not closed"})
            except (OSError, ValueError) as error:
                self.issues.append({**({"path": row["path"]} if row else {"artifact_index": index}), "issue": issue_text(error)})

        required = PHASE.keys() | {"verify_evidence", "fresh_evidence", "package_evidence"}
        if self.declared["bundle_volume"]:
            required.add("bundle_evidence")
        if self.declared["setup_review"] or self.declared["online_review"]:
            required.add("notices")
        for kind in sorted(required - self.declared.keys()):
            if all_phases[kind] in self.omissions:
                continue
            self.issues.append({"kind": kind, "issue": "required inventory category not registered"})

    def inspect_jobs(self):
        for run_id, run in self.runs.items():
            base = Path(wa.RUNS) / run_id
            scratch, logs = base / "scratch", base / "evidence"
            scratch_row = {"phase": run["phase"], "kind": "managed_scratch", "path": scratch.as_posix(),
                           "covers": sorted(run.get("covers", {})), "state": "unproved"}
            logs_row = {"phase": run["phase"], "kind": "managed_evidence", "path": logs.as_posix(), "state": "unproved"}
            self.rows.extend((scratch_row, logs_row))
            try:
                ordinary(self.root, logs, directory=True)
                result, _ = metadata(self.root, base / "result.json", 4096)
                if not wa.closed_job(result, run_id):
                    raise ValueError("unbound or unclosed managed job")
                result_time = ordinary(self.root, base / "result.json", directory=False).st_mtime_ns
                records = {run["phase"]: run["evidence"], **run.get("covers", {})}
                for phase, value in records.items():
                    source = relative(self.evidence(value, run_id=run_id))
                    if not source.is_relative_to(logs):
                        raise ValueError("phase evidence must belong to this managed run")
                    relative_name = source.relative_to(logs)
                    if (relative_name.parts[0].casefold() != phase
                            and not re.fullmatch(phase + r"[._-].+", relative_name.as_posix().casefold())):
                        raise ValueError("managed phase is not named by its evidence")
                    if ordinary(self.root, source, directory=False).st_mtime_ns > result_time:
                        raise ValueError("phase evidence changed after the managed job closed")
                logs_row.update(state="retained", reason="evidence", phase_records=records)
                scratch_row.update(exit=result["exit"], job_receipt=(base / "result.json").as_posix())
                if result["exit"] != 0:
                    scratch_row.update(state="open", reason="failed")
                    raise ValueError("job closed with a nonzero exit; preserve this attempt")
                if "retirement_evidence" in run:
                    scratch_row["evidence"] = self.evidence(run["retirement_evidence"], retirement=True)
                    try:
                        ordinary(self.root, scratch, directory=True)
                    except FileNotFoundError:
                        scratch_row.update(state="retired", reason="reviewed_retirement")
                    else:
                        raise ValueError("retired scratch is still present")
                else:
                    self.observed[scratch] = ordinary(self.root, scratch, directory=True)
                    scratch_row.update(state="closed", reason="temporary")
            except (OSError, ValueError) as error:
                self.issues.append({"run": run_id, "issue": issue_text(error)})

    def inspect_setup(self):
        # Do not rehash multi-GiB payloads. Cross-bind the small producer records and surface
        # residual transport archives separately even when most of a program was retired.
        for path in self.declared["package_control"]:
            if path.name != DESCRIPTOR or path not in self.observed:
                continue
            try:
                self.descriptors[path] = metadata(self.root, path, 256 * 1024)
            except (OSError, ValueError) as error:
                self.issues.append({"path": path.as_posix(), "issue": issue_text(error)})

        for path in self.declared["installer"]:
            sidecar = path.with_suffix(path.suffix + ".json")
            if sidecar not in self.observed:
                self.issues.append({"path": path.as_posix(), "issue": "Setup compile receipt not registered"})
                continue
            try:
                header, _ = metadata(self.root, sidecar, 1024**2)
                archive = self.descriptors.get(path.with_name(DESCRIPTOR))
                binding = header.get("program_archive")
                if (header.get("schema_version") != 2 or header.get("startup_protocol") != 2
                        or header.get("kind") != "fresh_or_managed_program_update_test_installer"
                        or header.get("build_id") != self.candidate["build_id"] or header.get("version") != self.version
                        or header.get("status") != "compiled_not_runtime_accepted" or not is_digest(header.get("sha256"))
                        or not archive or not isinstance(binding, dict) or binding.get("descriptor_sha256") != archive[1]
                        or not same_candidate(binding, self.candidate) or type(header.get("length")) is not int
                        or (path in self.observed and header["length"] != self.observed[path].st_size)
                        or receipt_path(self.root, header.get("source_root")) != self.program
                        or receipt_path(self.root, header.get("output")) != path
                        or receipt_path(self.root, binding.get("archive_root")) != path.parent):
                    raise ValueError("Setup compile receipt binds a different candidate or output")
                proof = receipt_path(self.root, header.get("packaging_evidence_root"))
                if proof not in self.declared["package_evidence"] or proof not in self.observed or proof in self.package_proofs:
                    raise ValueError("Setup packaging evidence root is missing, unregistered or shared")
                result, _ = metadata(self.root, proof / "packaging-result.json", 1024**2)
                if (result.get("schema_version") != 1 or result.get("status") != header["status"]
                        or result.get("build_id") != self.candidate["build_id"]
                        or receipt_path(self.root, result.get("output")) != path
                        or receipt_path(self.root, result.get("compiled_receipt")) != sidecar
                        or any(p.name == "packaging-failure.json" for p in children(self.root, proof))):
                    raise ValueError("Setup packaging result missing, conflicting or from a different job")
                for name in ("events.jsonl", "packaging-provenance.json", "packaging-provenance.initial.json"):
                    if not ordinary(self.root, proof / name, directory=False).st_size:
                        raise ValueError("missing packaging evidence")
                if metadata(self.root, proof / DESCRIPTOR, 256 * 1024)[1] != archive[1]:
                    raise ValueError("packaging archive snapshot differs from the registered descriptor")
                self.compiled[path] = header
                self.package_proofs.add(proof)
            except (OSError, ValueError) as error:
                self.issues.append({"path": path.as_posix(), "issue": issue_text(error)})

    def _check_fresh(self, path):
        fresh, _ = metadata(self.root, path, 1024**2)
        if fresh.get("temporary_root") is not None:
            raise ValueError("Fresh uses external temporary storage; retain evidence for separate review")
        installer = receipt_path(self.root, fresh.get("installer"))
        target = receipt_path(self.root, fresh.get("installed_program"))
        expected = path.parent / "installed-baseline"
        producer_build = fresh_build(path, self.mirror, self.round_root)
        archive = self.descriptors.get(installer.with_name(DESCRIPTOR))
        if (fresh.get("schema_version") != 1 or fresh.get("kind") != "internal_release_fresh_acceptance"
                or fresh.get("status") != "passed" or fresh.get("startup_protocol") != 2
                or fresh.get("build_id") != self.candidate["build_id"] or fresh.get("manifest_sha256") != self.digest
                or installer not in self.compiled or fresh.get("installer_sha256") != self.compiled[installer]["sha256"]
                or not producer_build or not installer.is_relative_to(producer_build)
                or not self.program.is_relative_to(producer_build)
                or not archive or fresh.get("program_archive_descriptor_sha256") != archive[1]
                or receipt_path(self.root, fresh.get("candidate")) != self.program or target != expected
                or target not in self.declared["fresh_install"] or target in self.installations):
            raise ValueError("Fresh receipt does not prove this installation and candidate")
        self.installations.add(target)

    def _check_verify(self, path):
        smoke, _ = metadata(self.root, path, 1024**2)
        try:
            receipt = json.loads(smoke["install_fresh_stdout"], object_pairs_hook=pairs)
        except (KeyError, TypeError, ValueError, RecursionError):
            raise ValueError("invalid native Verify receipt") from None
        target = receipt_path(self.root, smoke.get("target_root"))
        stage = receipt_path(self.root, smoke.get("archive_staging_root"))
        archive = self.descriptors.get(receipt_path(self.root, smoke.get("archive_root")) / DESCRIPTOR)
        if (smoke.get("schema_version") != 1 or receipt_path(self.root, smoke.get("source_root")) != self.program
                or target not in self.declared["verify_install"] or stage not in self.declared["verify_stage"]
                or path.parent.parent.parent != target.parent.parent or target in self.projections
                or verify_pair(target) != (target, stage) or not archive
                or smoke.get("archive_descriptor_sha256") != archive[1]
                or not same_candidate(receipt, self.candidate) or receipt.get("schema_version") != 1
                or receipt.get("status") != "installed" or receipt_path(self.root, receipt.get("target_root")) != target
                or any(receipt.get(k) is not False for k in ("application_started", "data_created", "overwrote_existing"))):
            raise ValueError("native Verify receipt does not bind the candidate, archive and projection")
        self.projections.add(target)
        self.expected_stages[stage] = archive[1]

    def _check_media(self, path, kind):
        if kind == "bundle_evidence":
            check_bundle(self.root, path, self.candidate, self.compiled, self.descriptors, self.declared["bundle_volume"], self.observed)
        if kind == "notices":
            if path.name != f"YiChen-{self.version}-Notices-and-Sources.zip" or not self.observed[path].st_size:
                raise ValueError("wrong notices archive")
        if (kind == "package_control" and path.name == DESCRIPTOR) or kind == "verify_stage":
            if kind == "verify_stage":
                header, artifact_digest = metadata(self.root, path / DESCRIPTOR, 256 * 1024)
                self.observed_stages[path] = artifact_digest
            elif path in self.descriptors:
                header, _ = self.descriptors[path]
            else:
                raise ValueError("archive descriptor unavailable")
            if (type(header.get("schema_version")) is not int or header["schema_version"] != 1
                    or header.get("kind") != "installer_whole_program_archive" or not same_candidate(header, self.candidate)):
                raise ValueError("archive descriptor binds a different candidate")
            if kind != "verify_stage":
                packed = header.get("program")
                parts = packed.get("parts") if isinstance(packed, dict) else None
                bind_members(path.parent, parts, self.declared["full_volume"], self.observed, VOLUME)
        if kind == "package_control" and path.name == "installer-program-verification.json":
            header, _ = metadata(self.root, path, 256 * 1024)
            archive = self.descriptors.get(path.with_name(DESCRIPTOR))
            if (not archive or header.get("schema_version") != 1 or header.get("kind") != "whole_program_archive_matches_seal"
                    or header.get("descriptor_sha256") != archive[1]):
                raise ValueError("archive verification receipt does not bind the descriptor")
        if kind == "online_control" and path.name == "delta-manifest.json":
            if metadata(self.root, path)[1] != self.digest:
                raise ValueError("online manifest differs from the sealed candidate")
        if kind == "online_control" and path.name in {DELTA_INDEX, "update.json"}:
            header, _ = metadata(self.root, path)
            if header.get("schema_version") != 1:
                raise ValueError("unsupported update control schema")
            if path.name == DELTA_INDEX:
                if (header.get("kind") != "yichen_file_delta_v1" or not isinstance(header.get("target"), dict)
                        or not same_candidate(header["target"], self.candidate)):
                    raise ValueError("delta index binds a different candidate")
                bind_members(path.parent, header.get("assets"), self.declared["online_delta"], self.observed, DELTA_VOLUME)
            elif not same_candidate(header, self.candidate):
                raise ValueError("online note binds a different candidate")
            else:
                packed = header.get("program")
                parts = packed.get("parts") if isinstance(packed, dict) else None
                bind_members(path.parent, parts, self.declared["online_control"], self.observed, VOLUME)

    def check_bindings(self, path, kind):
        if kind in {"setup_review", "online_review"}:
            record, linked = review_slots(self.root, path, kind, self.candidate)
            if kind == "setup_review" and not any(
                record.get("setup_sha256") == meta["sha256"]
                and record.get("setup_descriptor_sha256") == meta["program_archive"]["descriptor_sha256"]
                for meta in self.compiled.values()
            ):
                raise ValueError("Setup review does not bind the registered installer and descriptor")
            if linked & self.lane_slots.keys() or not linked <= set(self.declared["upgrade_slot"]):
                raise ValueError("unregistered or shared rehearsal installation")
            self.lane_slots.update(dict.fromkeys(linked, kind))
        if kind in {"verify_install", "fresh_install"}:
            _, actual = metadata(self.root, path / MANIFEST)
            if actual != self.digest:
                raise ValueError("installed program is not the registered candidate")
        if kind == "fresh_evidence":
            self._check_fresh(path)
        elif kind == "verify_evidence":
            self._check_verify(path)
        elif kind in {"notices", "bundle_evidence", "package_control", "verify_stage", "online_control"}:
            self._check_media(path, kind)

    def inspect_artifacts(self, sizes):
        for row in self.rows:
            path = Path(row["path"])
            if path not in self.observed:
                continue
            try:
                self.check_bindings(path, row["kind"])
                if row["kind"] in {"program", "verify_install", "verify_stage", "fresh_install"}:
                    row["transport_archives_present"] = transport_remainders(self.root, path, row["kind"], self.seal)
                if sizes and row["kind"] in FILES:
                    row["logical_bytes"] = self.observed[path].st_size
                if sizes and row["kind"] in MEASURE_DIRS:
                    row["logical_bytes"], skipped = wa.measure(self.root / path, skip_names=SENSITIVE)
                    if skipped:
                        row["unmeasured_entries"] = skipped
                        raise ValueError("sensitive, linked or unreadable entries prevent a complete size measurement")
            except (OSError, ValueError) as error:
                row["state"] = "unproved"
                self.issues.append({"path": row["path"], "issue": issue_text(error)})

    def reconcile_media(self):
        for kind, records in (("verify_install", self.projections), ("fresh_install", self.installations),
                              ("package_evidence", self.package_proofs)):
            for path in set(self.declared[kind]) - records:
                self.issues.append({"path": path.as_posix(), "issue": "missing or conflicting producer receipt"})
        for descriptor in self.descriptors:
            if descriptor.with_name("installer-program-verification.json") not in self.observed:
                self.issues.append({"path": descriptor.as_posix(), "issue": "archive verification receipt missing"})
        for stage, digest_seen in self.observed_stages.items():
            if self.expected_stages.get(stage) != digest_seen:
                self.issues.append({"path": stage.as_posix(), "issue": "verify copy differs from its bound archive descriptor"})
        if "online" not in self.omissions:
            for names in (NOTE_FILES, DELTA_FILES):
                folders = {p.parent for p in self.declared["online_control"] if p.name in names}
                if not folders or any(not all(
                    directory / name in self.observed and self.observed[directory / name].st_size > 0 for name in names
                ) for directory in folders):
                    self.issues.append({"kind": "online_control", "issue": "incomplete online note, signature or delta controls"})
        for path in self.declared["full_volume"]:
            if path.with_name(DESCRIPTOR) not in self.descriptors:
                self.issues.append({"path": path.as_posix(), "issue": "no original full-volume descriptor in the inventory"})
        for row in self.rows:
            path = Path(row["path"])
            if row["kind"] == "online_delta" and row["state"] != "unproved" \
                    and path.with_name(DELTA_INDEX) not in self.observed:
                self.issues.append({"path": row["path"], "issue": "delta volume lacks its original index"})
            if row["kind"] == "online_control" and VOLUME.fullmatch(path.name) \
                    and path.with_name("update.json") not in self.observed:
                self.issues.append({"path": row["path"], "issue": "online volume lacks its original note"})

    def discover_siblings(self):
        # Shallow lookups only: shared validation and managed directories are not attributed by name or age.
        media_dirs = {path.parent for kind in MEDIA for path in self.declared[kind]}
        media_dirs.update(p.parent for p in self.declared["notices"] if p.parent.parent in {self.mirror / "build", self.round_root / "media"})
        probes = {self.mirror / "build", self.round_root / "media", *media_dirs}
        discovered = set()
        try:
            discovered.update(mirror_paths(self.root, self.mirror))
            discovered.update(self.round_root / name for name in (BUNDLE_PROOF, "review.json", "online-rehearsal.json",
                                                             "delta-evidence.json", f"YiChen-{self.version}-Notices-and-Sources.zip"))
            for folder in probes:
                discovered.update(p for p in children(self.root, folder) if p not in media_dirs)
            for slot in self.declared["upgrade_slot"]:
                discovered.update(p for _, p in upgrade_paths(self.root, slot))
            for run_id in self.runs:
                discovered.update(p for p in children(self.root, Path(wa.RUNS) / run_id)
                                  if p.name not in {"scratch", "evidence", "result.json"})
        except (ValueError, OSError) as error:
            self.issues.append({"issue": issue_text(error)})
        for path in (*self.declared["verify_install"], *self.declared["verify_stage"]):
            for paired in verify_pair(path):
                discovered.add(paired)
                if paired not in self.declared["verify_install"] and paired not in self.declared["verify_stage"]:
                    self.issues.append({"path": paired.as_posix(), "issue": "verify projection/staging pair not registered"})
        return discovered

    def reconcile_upgrades(self, discovered):
        used_this_round = {Path(row["path"]).parent for row in self.rows if row.get("usage") == "this_round"}
        task_slots = {path.parent.parent for path in self.declared["upgrade_tasks"] if path in self.observed}
        for path in self.declared["upgrade_slot"]:
            backup = path / "i" / ".yu"
            discovered.add(backup)
            if backup not in self.declared["upgrade_backup"]:
                self.issues.append({"path": backup.as_posix(), "issue": "upgrade slot lacks a matching backup declaration"})
            if path.name.startswith("ugproof-") and (path not in self.lane_slots or path not in used_this_round):
                self.issues.append({"path": path.as_posix(), "issue": "rehearsal slot lacks its review index or temporary work"})
            if self.lane_slots.get(path) == "online_review" and path not in task_slots:
                self.issues.append({"path": path.as_posix(), "issue": "online rehearsal update control is unaccounted for"})
        for path in self.declared["upgrade_temporary"] + self.declared["upgrade_control"]:
            if path.parent not in self.declared["upgrade_slot"]:
                self.issues.append({"path": path.as_posix(), "issue": "rolling work is not tied to a registered slot"})
        for path in self.declared["upgrade_tasks"]:
            if path.parent not in self.declared["upgrade_control"]:
                self.issues.append({"path": path.as_posix(), "issue": "update tasks lack a registered control root"})
        for path in self.declared["upgrade_backup"]:
            if path.parent.parent not in self.declared["upgrade_slot"]:
                self.issues.append({"path": path.as_posix(), "issue": "backup is not tied to a registered upgrade slot"})

    def reconcile_siblings(self, discovered):
        for path in sorted(discovered, key=lambda p: p.as_posix()):
            if path.as_posix().casefold() in self.named:
                continue
            # Do not open or print opaque names outside the registration's safe path grammar.
            try:
                relative(path.as_posix())
                ordinary(self.root, path.parent, directory=True)
                (self.root / path).lstat()
            except FileNotFoundError:
                continue
            except (OSError, ValueError):
                self.issues.append({"issue": "unregistered entry could not be safely inspected"})
                continue
            self.rows.append({"phase": "unassigned", "path": path.as_posix(), "state": "unassigned"})
            self.issues.append({"path": path.as_posix(), "issue": "path exists but has no declaration for this candidate"})

        for row in self.rows:
            if row.get("evidence") and any(
                row["evidence"] == item["path"] or Path(row["evidence"]).is_relative_to(Path(item["path"]))
                for item in self.rows if item["state"] in {"closed", "retired", "unassigned"}
            ):
                self.issues.append({"path": row["path"], "issue": "retained evidence overlaps a non-retained artifact"})

    def report(self):
        return {"status": "hold" if self.issues else "registration_accounted_for", "candidate": self.candidate,
                "owner": self.spec["owner"], "registration_sha256": self.registration_digest, "not_in_recipe": sorted(self.omissions),
                "round_id": self.spec["round_id"], "cleanup_authorized": False, "live_processes_checked": False,
                "coverage": "registered round and bounded sibling discovery only",
                "release_accepted": False, "rehearsal_acceptance_checked": False,
                "evidence_semantics": "declared states with presence/binding checks, not a new acceptance or retirement receipt",
                "size_semantics": "logical bytes per row, not recoverable space; do not sum overlapping rows",
                "artifacts": sorted(self.rows, key=lambda row: (PHASE_ORDER.index(row["phase"]), row["path"])), "issues": self.issues}


def report_closeout(root, registration, *, sizes=False):
    inventory = _RoundInventory(root, registration)
    inventory.register_runs()
    inventory.register_artifacts()
    inventory.inspect_jobs()
    inventory.inspect_setup()
    inventory.inspect_artifacts(sizes)
    inventory.reconcile_media()
    discovered = inventory.discover_siblings()
    inventory.reconcile_upgrades(discovered)
    inventory.reconcile_siblings(discovered)
    return inventory.report()


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__, allow_abbrev=False)
    parser.add_argument("--registration", required=True, type=Path)
    parser.add_argument("--sizes", action="store_true", help="measure logical bytes of registered program/cache outputs")
    builder = parser.add_argument_group("draft only; stdout, never a closure")
    builder.add_argument("--draft-from", metavar="MANIFEST")
    builder.add_argument("--owner", metavar="ALIAS")
    builder.add_argument("--verify-id", action="append", default=[])
    builder.add_argument("--verify-receipt", action="append", default=[])
    builder.add_argument("--fresh-root", action="append", default=[])
    builder.add_argument("--upgrade-slot", action="append", default=[])
    builder.add_argument("--setup-review", action="append", default=[])
    builder.add_argument("--online-review", action="append", default=[])
    builder.add_argument("--notices", action="append", default=[])
    builder.add_argument("--run", action="append", default=[], metavar="PHASE=ID")
    args = parser.parse_args(argv)
    try:
        if args.registration.is_absolute() and not args.registration.is_relative_to(wa.ROOT):
            raise ValueError("registration is outside the workspace")
        registration = args.registration.relative_to(wa.ROOT) if args.registration.is_absolute() else args.registration
        if args.draft_from:
            if args.sizes:
                raise ValueError("size measurement requires a completed registration")
            print(json.dumps(draft(wa.ROOT, registration.as_posix(), args), indent=2))
            return 0
        if (args.owner or args.verify_id or args.verify_receipt or args.fresh_root or args.upgrade_slot
                or args.run or args.notices or args.setup_review or args.online_review):
            raise ValueError("draft options require --draft-from")
        report = report_closeout(wa.ROOT, registration.as_posix(), sizes=args.sizes)
    except (OSError, ValueError) as error:
        report = {"status": "hold", "cleanup_authorized": False, "issues": [{"issue": issue_text(error)}]}
    print(json.dumps(report, indent=2))
    return 2 if report["status"] == "hold" else 0


if __name__ == "__main__":
    raise SystemExit(main())
