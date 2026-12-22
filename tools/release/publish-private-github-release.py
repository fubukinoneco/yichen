"""Stage and explicitly publish one reviewed YiChen private GitHub release."""
from __future__ import annotations

import argparse
import base64
import binascii
from contextlib import ExitStack
import hashlib
from http.client import HTTPException
import importlib
import json
import os
from pathlib import Path
import re
import stat
import subprocess
import sys
from urllib.error import HTTPError, URLError
from urllib.parse import quote
from urllib.request import HTTPRedirectHandler, Request, build_opener

from prepare_sovits_source_wheels import ROOT, SOURCES, plain_path, wheel_identity
from formal_upgrade_policy import TARGET_VERSION as FORMAL_TARGET_VERSION, load_policy
from release_archive_io import open_asset


OWNER = "fubukinoneco"
REPOSITORY = f"{OWNER}/yichen"
REPOSITORY_ID = 1446563169
UPLOAD_API = f"https://uploads.github.com/repos/{REPOSITORY}"
GITHUB_API = "https://api.github.com"
REPOSITORY_API = f"{GITHUB_API}/repos/{REPOSITORY}"
MAX_ASSET = 2**31 - 1
REVIEW_ROOT = ROOT / ".validation"
PAGE_SIZE = 30
MACHINE_CONTROLS = {"update.json", "update.json.minisig"}
DELTA_CONTROLS = {"update-delta.json", "update-delta.json.minisig", "delta-manifest.json"}
HISTORY_DRIFT = "the public machine upgrade history is missing or changed"
UPDATE_CONFIG = "runtime/maintenance/update.json"
# The original, unmodified installed release reviewed for the first framework-only hop.
BASE_020_FOR_021 = "eb2d54e38009d4b65cf4c6ec8c4478a6c5b7952eb24e3605967d7eeaabc5ad93"
WIN11_NOTICE_021 = "本版仅支持 Windows 11 x64，不支持 Windows 10。"
APPLICATION_TAG = re.compile(r"v(?:0|[1-9][0-9]*)\.(?:0|[1-9][0-9]*)\.(?:0|[1-9][0-9]*)")
APPLICATION_PRERELEASE = "application_prerelease"
APPLICATION_PRERELEASE_TAG = "v0.1.9"
BROWSER_MODULE_UPGRADE_SOURCES = "architecture/reviewed_browser_module_v2_upgrade_sources.json"
REVIEWED_UPGRADE_SOURCES = "architecture/reviewed_short_slot_upgrade_sources.json"
HISTORICAL_UPGRADE_SOURCES = "architecture/reviewed_short_slot_upgrade_sources_0_1_4.json"
PREDECESSOR_UPGRADE_SOURCES = "architecture/reviewed_short_slot_upgrade_sources_0_1_5.json"
PREVIOUS_DELIVERY_UPGRADE_SOURCES = "architecture/reviewed_short_slot_upgrade_sources_0_1_6.json"
LATEST_ARCHIVE_UPGRADE_SOURCES = "architecture/reviewed_short_slot_upgrade_sources_0_1_7.json"


def require(condition, message):
    if not condition:
        raise ValueError(message)


def integer(value, maximum):
    return type(value) is int and 0 < value <= maximum


def sha(value):
    return isinstance(value, str) and re.fullmatch(r"[a-f0-9]{64}", value) is not None


def parse_json(raw):
    def unique_pairs(pairs):
        value = dict(pairs)
        require(len(value) == len(pairs), "duplicate JSON property")
        return value

    return json.loads(raw, object_pairs_hook=unique_pairs)


def read_metadata_bytes(path, limit):
    with plain_path(path).open("rb") as stream:
        info = os.fstat(stream.fileno())
        require(stat.S_ISREG(info.st_mode) and info.st_nlink == 1 and 0 < info.st_size <= limit,
                "metadata must be one ordinary bounded file")
        raw = stream.read(limit + 1)
    require(len(raw) == info.st_size, "reviewed metadata length differs")
    return raw


def read_file(path, limit, digest):
    raw = read_metadata_bytes(path, limit)
    require(hashlib.sha256(raw).hexdigest() == digest, "reviewed metadata digest differs")
    return parse_json(raw)


def reviewed_source_builds(sources, version_allowed, invalid):
    require(isinstance(sources, list) and 0 < len(sources) <= 100, invalid)
    builds, manifests = [], set()
    for source in sources:
        require(isinstance(source, dict) and set(source) == {"version", "build_id", "manifest_sha256", "catalog_sha256"}
                and APPLICATION_TAG.fullmatch(f"v{source['version']}")
                and version_allowed(source["version"])
                and all(sha(source[key]) for key in ("build_id", "manifest_sha256", "catalog_sha256"))
                and source["build_id"] not in builds and source["manifest_sha256"] not in manifests, invalid)
        builds.append(source["build_id"])
        manifests.add(source["manifest_sha256"])
    return builds


def reviewed_upgrade_sources(path=REVIEWED_UPGRADE_SOURCES):
    catalog = parse_json(read_metadata_bytes(ROOT / path, 64 * 1024))
    invalid = "invalid reviewed short-slot upgrade source catalog"
    require(isinstance(catalog, dict) and set(catalog) == {"schema_version", "target_version", "sources"}
            and type(catalog["schema_version"]) is int and catalog["schema_version"] == 1
            and APPLICATION_TAG.fullmatch(f"v{catalog['target_version']}"), invalid)
    target = tuple(map(int, catalog["target_version"].split(".")))
    builds = reviewed_source_builds(catalog["sources"], lambda version: tuple(map(int, version.split("."))) < target, invalid)
    return f"v{catalog['target_version']}", builds


def reviewed_browser_prerelease_sources():
    catalog = parse_json(read_metadata_bytes(ROOT / BROWSER_MODULE_UPGRADE_SOURCES, 64 * 1024))
    invalid = "invalid reviewed browser module upgrade source catalog"
    require(isinstance(catalog, dict) and set(catalog) == {"schema_version", "source_version", "sources"}
            and type(catalog["schema_version"]) is int and catalog["schema_version"] == 1
            and catalog["source_version"] == "0.1.8" and isinstance(catalog["sources"], list)
            and len(catalog["sources"]) == 2, invalid)
    return reviewed_source_builds(catalog["sources"], lambda version: version == catalog["source_version"], invalid)


def application_sources(plan, formal=None):
    if plan["kind"] == APPLICATION_PRERELEASE:
        expected = reviewed_browser_prerelease_sources()
    elif formal is not None:
        expected = formal.online_sources
    elif requires_delta(plan["tag"]):
        # Future releases declare their own reviewed edges. The signed note
        # and its sealed target are checked against this exact plan below.
        expected = None
    else:
        paths = (REVIEWED_UPGRADE_SOURCES, LATEST_ARCHIVE_UPGRADE_SOURCES, PREVIOUS_DELIVERY_UPGRADE_SOURCES,
                 PREDECESSOR_UPGRADE_SOURCES, HISTORICAL_UPGRADE_SOURCES)
        reviewed = dict(reviewed_upgrade_sources(path) for path in paths)
        require(len(reviewed) == len(paths), "invalid reviewed short-slot upgrade source catalog")
        expected = reviewed.get(plan["tag"])
    if plan["schema_version"] == 1:
        require(expected is None and "source_build_ids" not in plan,
                "the reviewed short-slot target requires a schema-2 plan with explicit source_build_ids")
        sources = [plan.get("source_build_id")]
    else:
        sources = plan.get("source_build_ids")
        require("source_build_id" not in plan and (sources == expected if expected is not None else requires_delta(plan["tag"])),
                "schema-2 plan sources differ from the reviewed short-slot source catalog")
    require(isinstance(sources, list) and len(sources) <= 100
            and all(sha(source) and source != plan["build_id"] for source in sources)
            and len(set(sources)) == len(sources),
            "reviewed plan contains an invalid application source build")
    return sources


def is_prerelease(plan):
    return plan["kind"] in {"dependencies", APPLICATION_PRERELEASE}


def write_new(evidence, name, value):
    text = json.dumps(value, indent=2, ensure_ascii=True) + "\n"
    with (evidence / name).open("x", encoding="utf-8", newline="\n") as stream:
        stream.write(text)
        stream.flush()
        os.fsync(stream.fileno())
    return hashlib.sha256(text.encode("utf-8")).hexdigest()


def requires_delta(tag):
    return tuple(map(int, tag[1:].split("."))) >= (0, 2, 0)


def read_delta_members(assets, note, formal):
    # Share the producer's path and inventory rules; keep old archive plans unchanged.
    delta = importlib.import_module("prepare-file-delta")
    require(DELTA_CONTROLS <= assets.keys(), "signed file-delta controls are missing")
    index, signature, manifest = (assets[name] for name in ("update-delta.json", "update-delta.json.minisig", "delta-manifest.json"))
    require(signature["size_bytes"] <= delta.MAX_SIGNATURE_BYTES and manifest["sha256"] == note["manifest_sha256"],
            "file-delta target manifest or signature differs")
    wire = read_file(index["path"], delta.MAX_INDEX_BYTES, index["sha256"])
    target_manifest = read_file(manifest["path"], delta.MAX_MANIFEST_BYTES, manifest["sha256"])
    target = {"version": note["version"], "build_id": note["build_id"], "manifest_sha256": manifest["sha256"],
              "manifest_size_bytes": manifest["size_bytes"]}
    require(set(wire) == {"schema_version", "kind", "target", "procedure_id", "assets", "files"}
            and type(wire["schema_version"]) is int and wire["schema_version"] == 1 and wire["kind"] == delta.KIND
            and wire["target"] == target and type(wire["target"]["manifest_size_bytes"]) is int
            and wire["procedure_id"] is None and target_manifest.get("version") == note["version"]
            and target_manifest.get("build_id") == note["build_id"], "file-delta metadata differs from signed target")
    if formal is not None:
        formal.require_candidate(target_manifest)
    delta.archive.select_online_sources(target_manifest, note["supported_sources"])
    require(isinstance(wire["assets"], list) and 0 < len(wire["assets"]) <= delta.MAX_ASSETS,
            "invalid file-delta payload set")
    payloads = {}
    for number, part in enumerate(wire["assets"], 1):
        name = f"delta-{number:03}.bin"
        require(set(part) == {"name", "size_bytes", "sha256"} and part["name"] == name
                and integer(part["size_bytes"], MAX_ASSET) and sha(part["sha256"]), "invalid file-delta payload row")
        payloads[name] = part
    sealed = delta._file_rows(target_manifest)
    expanded = manifest["size_bytes"] + sum(row["size_bytes"] for row in sealed)
    require(type(note["program"].get("expanded_size_bytes")) is int and note["program"]["expanded_size_bytes"] == expanded
            and 0 < expanded <= 256 * 1024**3,
            "signed file-delta expanded size differs from the sealed program")
    require(isinstance(wire["files"], list) and len(wire["files"]) == len(sealed), "file-delta inventory differs from seal")
    offsets = {name: 0 for name in payloads}
    rows, last_asset = {}, ""
    for row, expected in zip(wire["files"], sealed):
        member = row["asset"]
        require(set(row) == {*expected, "offset", "asset"} and {key: row[key] for key in expected} == expected
                and type(row["size_bytes"]) is int and member in offsets and member >= last_asset
                and type(row["offset"]) is int and row["offset"] == offsets[member], "file-delta inventory differs from seal")
        offsets[member] += row["size_bytes"]
        last_asset = member
        rows[row["path"]] = row
    require(all(offsets[name] == part["size_bytes"] for name, part in payloads.items())
            and rows[delta.archive.LOCK]["sha256"] == note["dependency_lock_sha256"], "file-delta packing differs from seal")
    return payloads, target_manifest, rows


def release_plan(path, digest):
    return validate_release_plan(read_file(path, 256 * 1024, digest))


def validate_release_plan(plan):
    require(type(plan["schema_version"]) is int and plan["schema_version"] in (1, 2) and plan["repository"] == REPOSITORY
            and type(plan["repository_id"]) is int and plan["repository_id"] == REPOSITORY_ID
            and re.fullmatch(r"[0-9a-f]{40}", plan["source_commit"]) and 0 < len(plan["title"]) <= 120 and plan["title"].isprintable()
            and 0 < len(plan["notes"].encode("utf-8")) <= 32 * 1024 and "\0" not in plan["notes"],
            "reviewed plan must bind the exact repository, source commit and notes")
    kind, tag = plan["kind"], plan["tag"]
    formal = None
    require(kind in {"dependencies", "application", APPLICATION_PRERELEASE}, "unknown release kind")
    if kind == "dependencies":
        require(plan["schema_version"] == 1 and re.fullmatch(r"sovits-deps-[A-Za-z0-9][A-Za-z0-9_.-]{0,80}", tag),
                "invalid dependency prerelease schema or tag")
        roots = [ROOT / "var/build-tools"]
    else:
        require(APPLICATION_TAG.fullmatch(tag) and len(tag) <= 40,
                "application tag must be an exact stable version")
        require(tag != "v0.2.6", "release.026_local_setup_only")
        require((kind == APPLICATION_PRERELEASE) == (tag == APPLICATION_PRERELEASE_TAG),
                "only the exact v0.1.9 application tag uses the internal prerelease kind")
        if kind == APPLICATION_PRERELEASE:
            require(plan["schema_version"] == 2 and plan.get("human_bundle") is not None,
                    "v0.1.9 prerelease requires a schema-2 plan and a reviewed formal installer bundle")
        if tag == f"v{FORMAL_TARGET_VERSION}":
            require(plan["schema_version"] == 2 and plan.get("human_bundle") is not None,
                    "v0.2.0 requires a baseline file-delta plan and a reviewed formal installer bundle")
            formal = load_policy(ROOT)
        elif requires_delta(tag):
            require(plan["schema_version"] == 2, "file-delta releases require a reviewed schema-2 plan with explicit source_build_ids")
            if tag == "v0.2.1":
                require(plan.get("human_bundle") is not None, "v0.2.1 requires its reviewed full offline installer")
                require(WIN11_NOTICE_021 in plan["notes"].splitlines(),
                        "0.2.1 release notes must clearly state Windows 11 x64 only")
        expected_sources = application_sources(plan, formal)
        source_digest = plan.get("source_manifest_sha256")
        if "source_manifest_sha256" in plan:
            require(plan["schema_version"] == 2 and kind == "application" and requires_delta(tag)
                    and len(expected_sources) == 1 and sha(source_digest),
                    "an exact source manifest requires one reviewed file-delta predecessor")
        if tag == "v0.2.1":
            require(expected_sources == [BASE_020_FOR_021],
                    "v0.2.1 must offer an in-app upgrade from the exact released 0.2.0 build")
        roots = [ROOT / name for name in ("build", "dist", ".validation")]
    assets = {}
    for row in plan["assets"]:
        name = row["name"]
        local = plain_path(ROOT / row["path"])
        require(set(row) == {"name", "path", "size_bytes", "sha256"} and local.name == name and name not in assets
                and re.fullmatch(r"[A-Za-z0-9_.+\-]{1,180}", name) and sha(row["sha256"])
                and integer(row["size_bytes"], MAX_ASSET) and any(local.is_relative_to(root) for root in roots),
                "asset is outside the reviewed release allowlist")
        assets[name] = {**row, "path": local}
    require(0 < len(assets) <= 128, "release asset inventory is empty or too large")
    if kind == "dependencies":
        parents = {asset["path"].parent for asset in assets.values()}
        require(assets.keys() == {wheel_identity(name)[0] for name in SOURCES} and len(parents) == 1
                and next(iter(parents)).name == "wheelhouse", "only the exact three publisher wheels may enter the dependency release")
    else:
        require(MACHINE_CONTROLS <= assets.keys(), "signed machine update controls are missing")
        note_asset, signature = assets["update.json"], assets["update.json.minisig"]
        note = read_file(note_asset["path"], 256 * 1024, note_asset["sha256"])
        require(signature["size_bytes"] <= 4096 and note.get("schema_version") == 1 and note.get("platform") == "windows-x86_64"
                and note.get("version") == tag[1:] and sha(plan["build_id"]) and plan["build_id"] == note.get("build_id")
                and note.get("supported_sources") == expected_sources
                and note.get("source_manifest_sha256") == source_digest
                and (not requires_delta(tag) or ("source_manifest_sha256" in note) == (source_digest is not None))
                and sha(plan["manifest_sha256"]) and plan["manifest_sha256"] == note.get("manifest_sha256")
                and sha(plan["dependency_lock_sha256"]) and plan["dependency_lock_sha256"] == note.get("dependency_lock_sha256"),
                "signed update note differs from the reviewed target or supported source")
        program = note["program"]
        parts = program["parts"]
        split = program["format"] == "7zip_split_zip"
        require(1 <= len(parts) <= 100 and program["name"] == "program.zip" and program["format"] in {"zip", "7zip_split_zip"}
                and split == (len(parts) > 1), "invalid signed machine asset set")
        for number, part in enumerate(parts, 1):
            name = f"program.zip.{number:03}" if split else "program.zip"
            require(part["name"] == name, "machine volumes must follow the signed order")
        machine = {part["name"]: part for part in parts}
        human = {}
        if plan.get("human_bundle") is not None:
            binding = plan["human_bundle"]
            receipt = read_file(ROOT / binding["path"], 1024 * 1024, binding["sha256"])
            require(receipt.get("status") == "package_integrity_checked_not_installation_accepted"
                    and receipt.get("version") == tag[1:] and receipt.get("build_id") == plan["build_id"],
                    "human bundle receipt differs from the machine release target")
            if tag == "v0.2.1":
                # The full Setup and the smaller online archive need not have the same volume count.
                items = receipt.get("members")
                require(isinstance(items, list) and 4 <= len(items) <= 103, "invalid full offline installer inventory")
                count = len(items) - 3
                names = ["payload/program.zip"] if count == 1 else [f"payload/program.zip.{i:03}" for i in range(1, count + 1)]
                require(type(receipt.get("schema_version")) is int and receipt["schema_version"] == 1
                        and sha(receipt.get("descriptor_sha256")) and items == [
                            f"YiChen-{tag[1:]}-Setup.exe", *names, "INSTALL.txt", "repair.bat"],
                        "human bundle receipt does not describe the full offline installer")
            elif kind == APPLICATION_PRERELEASE or formal is not None:
                members = [f"YiChen-{tag[1:]}-Setup.exe", *(f"payload/{name}" for name in machine), "INSTALL.txt", "repair.bat"]
                require(type(receipt.get("schema_version")) is int and receipt["schema_version"] == 1
                        and sha(receipt.get("descriptor_sha256")) and receipt.get("members") == members,
                        "human bundle receipt does not describe the formal installer layout")
            volumes = receipt["volumes"]
            base_name = f"YiChen-{tag[1:]}-Windows-x64-Setup.zip"
            require(1 <= len(volumes) <= 100 and [part["name"] for part in volumes] == (
                [base_name] if len(volumes) == 1 else [f"{base_name}.{i:03}" for i in range(1, len(volumes) + 1)]),
                "invalid human attachment volume set")
            human = {part["name"]: part for part in volumes}
        if requires_delta(tag):
            payloads, _, _ = read_delta_members(assets, note, formal)
            controls, packages = MACHINE_CONTROLS | DELTA_CONTROLS, payloads
        else:
            controls, packages = MACHINE_CONTROLS, machine
        require(assets.keys() == controls | packages.keys() | human.keys(), "unexpected or missing release attachment")
        for name, part in {**packages, **human}.items():
            require((assets[name]["size_bytes"], assets[name]["sha256"]) == (part["size_bytes"], part["sha256"]),
                    "release asset differs from its signed note or human bundle receipt")
    return plan, assets


def verified_assets(assets, stack):
    files = {}
    for name, row in assets.items():
        stream = stack.enter_context(open_asset(plain_path(row["path"])))
        before = os.fstat(stream.fileno())
        require(stat.S_ISREG(before.st_mode) and before.st_nlink == 1
                and not getattr(before, "st_file_attributes", 0) & 0x400 and before.st_size == row["size_bytes"],
                "release asset must be the exact ordinary allowlisted file")
        digest = hashlib.file_digest(stream, "sha256").hexdigest()
        after = os.fstat(stream.fileno())
        require((after.st_size, after.st_mtime_ns) == (before.st_size, before.st_mtime_ns) and digest == row["sha256"],
                "release asset digest differs; no draft created")
        stream.seek(0)
        files[name] = stream
    return files


def read_delta_extent(files, entry, limit):
    require(isinstance(entry, dict) and 0 < entry["size_bytes"] <= limit, "file-delta control extent is not bounded")
    stream = files[entry["asset"]]
    stream.seek(entry["offset"])
    raw = stream.read(entry["size_bytes"])
    stream.seek(0)
    require(len(raw) == entry["size_bytes"] and hashlib.sha256(raw).hexdigest() == entry["sha256"],
            "file-delta control extent differs from the seal")
    return raw


def published_model_rows(tag, manifest, extent):
    from tools.release import builtin_model_assets as models

    def checked_extent(name, limit):
        raw = extent(name, limit)
        if name == models.SOURCE_CATALOG:
            require(raw == models.read_bounded(ROOT / models.SOURCE_LOCK, limit),
                    "online model repair sources differ from the reviewed file list")
        return raw

    model_rows = models.sealed_model_rows(manifest, checked_extent)
    if tag == "v0.2.1" or (models.split_version(manifest.get("version")) and manifest.get("model_assets") == "embedded"):
        require(model_rows, "online release missing its built-in model ownership catalog")
    return model_rows


def machine_assets_021(plan, assets):
    """Derive the old client's exact payload from a locally verified complete delivery."""
    require(plan["kind"] == "application" and plan["tag"] == "v0.2.1" and plan.get("human_bundle")
            and plan.get("source_build_ids") == [BASE_020_FOR_021], "not the reviewed 0.2.1 update-channel release")
    controls = MACHINE_CONTROLS | DELTA_CONTROLS
    parts = sorted(name for name in assets if re.fullmatch(r"delta-[0-9]{3}\.bin", name))
    require(parts and parts == [f"delta-{i:03}.bin" for i in range(1, len(parts) + 1)]
            and controls <= assets.keys(), "incomplete 0.2.1 machine controls or payloads")
    keep = controls | set(parts)
    human = assets.keys() - keep
    require(human and all(re.fullmatch(r"YiChen-0\.2\.1-Windows-x64-Setup\.zip(?:\.[0-9]{3})?", name)
                          for name in human), "unexpected non-machine asset in 0.2.1 delivery")
    return {name: row for name, row in assets.items() if name in keep}


def require_machine_upload(assets, smoke):
    names = set(assets)
    controls = MACHINE_CONTROLS | DELTA_CONTROLS
    count = len(names - controls)
    require(sha(smoke) and 1 <= count <= 100 and names == controls | {
        f"delta-{i:03}.bin" for i in range(1, count + 1)}, "0.2.1 update channel only accepts smoke-bound machine files")


def verify_delta_for_stage(plan, assets, files, minisign, minisign_sha256, *, notices_and_sources=None):
    """Validate the exact held file-delta bytes against the production trust root."""
    require(minisign is not None and sha(minisign_sha256), "a reviewed Minisign executable digest is required for file-delta")
    tool = plain_path(minisign)
    require(tool.is_file() and tool.name.casefold() == "minisign.exe" and tool.is_relative_to(ROOT / "var/build-tools"),
            "reviewed Minisign executable is unavailable")
    with open_asset(tool) as binary:
        require(hashlib.file_digest(binary, "sha256").hexdigest() == minisign_sha256, "reviewed Minisign executable digest differs")
        update_raw = read_metadata_bytes(ROOT / "assets/maintenance/update.json", 16 * 1024)
        update = parse_json(update_raw)
        key = update.get("minisign_public_key")
        try:
            public = base64.b64decode(key, validate=True)
        except (TypeError, ValueError, binascii.Error):
            public = b""
        require(update.get("repository") == REPOSITORY and update.get("repository_id") == REPOSITORY_ID
                and public[:2] == b"Ed" and len(public) == 42, "production update trust root is unavailable")
        for name in ("update.json", "update-delta.json"):
            try:
                result = subprocess.run([str(tool), "-V", "-P", key, "-m", str(assets[name]["path"]),
                                         "-x", str(assets[name + ".minisig"]["path"])], cwd=tool.parent,
                                        stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, timeout=30, check=False)
            except subprocess.SubprocessError:
                raise ValueError("production file-delta signature verification failed") from None
            require(result.returncode == 0, "production file-delta signature verification failed")
    note = parse_json(files["update.json"].read())
    files["update.json"].seek(0)
    formal = load_policy(ROOT) if plan["tag"] == f"v{FORMAL_TARGET_VERSION}" else None
    _, manifest, rows = read_delta_members(assets, note, formal)
    delta = importlib.import_module("prepare-file-delta")
    raw = read_delta_extent(files, rows.get(delta.archive.CATALOG), delta.archive.MAX_CATALOG_BYTES)
    model_rows = published_model_rows(plan["tag"], manifest,
                                     lambda name, limit: read_delta_extent(files, rows.get(name), limit))
    supplement = {} if notices_and_sources is None else {"notices_and_sources": notices_and_sources}
    delta.archive.admit_layout(manifest, parse_json(raw), signing=True, model_rows=model_rows, **supplement)
    require(read_delta_extent(files, rows.get(UPDATE_CONFIG), 16 * 1024) == update_raw,
            "the released updater does not carry the reviewed GitHub trust configuration")
    return note, manifest, rows, model_rows


def existing_publisher_token(credential_manager):
    executable = plain_path(credential_manager)
    require(executable.name.casefold() == "git-credential-manager.exe" and executable.is_file(), "approved Git Credential Manager is unavailable")
    env = {key: value for key, value in os.environ.items() if not key.upper().startswith(("GIT_TRACE", "GCM_TRACE"))}
    env.update(GIT_TRACE="0", GCM_TRACE="0", GCM_TRACE_SECRETS="0", GCM_INTERACTIVE="0", GCM_DEBUG="0",
               GCM_GUI_PROMPT="0", GIT_TERMINAL_PROMPT="0", GIT_CURL_VERBOSE="0")
    try:
        result = subprocess.run([str(executable), "get"], input=f"protocol=https\nhost=github.com\nusername={OWNER}\n\n".encode(),
                                capture_output=True, env=env, timeout=30)
    except (OSError, subprocess.TimeoutExpired):
        raise ValueError("publisher credential lookup failed; authorize separately in Git Credential Manager") from None
    matches = re.findall(rb"^password=([A-Za-z0-9_]{20,512})\r?$", result.stdout, flags=re.MULTILINE)
    require(result.returncode == 0 and len(matches) == 1, "existing publisher credential unavailable; no automatic login was attempted")
    return matches[0].decode("ascii")


class NoRedirect(HTTPRedirectHandler):
    def redirect_request(self, req, fp, code, msg, headers, newurl):
        return None


class GitHub:
    def __init__(self, token):
        self._token = token
        self._opener = build_opener(NoRedirect())

    def read_range(self, asset_id, count, span):
        from tools.verify.github_asset_bytes import read_asset

        def get(url, headers):
            try:
                return self._opener.open(Request(url, headers=headers, method="GET"), timeout=20)
            except HTTPError as error:
                if error.code == 302:
                    return error
                error.close()
                raise ValueError(f"GitHub range HTTP {error.code}") from None
            except (OSError, URLError, HTTPException):
                raise ValueError("GitHub range read unavailable") from None

        return read_asset(get, {"Authorization": "Bearer " + self._token,
                          "X-GitHub-Api-Version": "2026-03-10"}, REPOSITORY_API, asset_id, count, span=span)

    def request(self, method, suffix, *, body=None, upload=None, missing_ok=False):
        require(method in {"GET", "POST", "PATCH"} and suffix.startswith("/") and not suffix.startswith("//"),
                "invalid GitHub API operation")
        headers = {"Authorization": "Bearer " + self._token, "Accept": "application/vnd.github+json",
                   "User-Agent": "YiChen-Private-Publisher/1", "X-GitHub-Api-Version": "2026-03-10"}
        data = None
        if upload is not None:
            row, stream = upload
            require(method == "POST" and re.fullmatch(r"/releases/[1-9][0-9]*/assets", suffix), "invalid GitHub upload target")
            url = UPLOAD_API + suffix + "?name=" + quote(row["name"], safe="")
            data = stream
            headers.update({"Content-Type": "application/octet-stream", "Content-Length": str(row["size_bytes"])})
        else:
            require(re.fullmatch(r"/[A-Za-z0-9._/?=&-]*", suffix) and "/../" not in suffix, "invalid GitHub metadata target")
            require(method == "GET" or method == "POST" and suffix == "/releases"
                    or method == "PATCH" and re.fullmatch(r"/releases/[1-9][0-9]*", suffix), "invalid GitHub release write target")
            url = GITHUB_API + suffix if suffix == "/user" else REPOSITORY_API + ("" if suffix == "/" else suffix)
            if body is not None:
                data = json.dumps(body).encode("utf-8")
                headers["Content-Type"] = "application/json"
        try:
            with self._opener.open(Request(url, data=data, headers=headers, method=method), timeout=120) as response:
                raw = response.read(8 * 1024 * 1024 + 1)
        except HTTPError as error:
            error.close()
            if method == "GET" and missing_ok and error.code == 404:
                return None
            raise ValueError(f"GitHub HTTP {error.code}; reconcile remote state before any retry") from None
        except (OSError, URLError, HTTPException):
            raise ValueError("GitHub response unknown; reconcile remote state before any retry") from None
        require(len(raw) <= 8 * 1024 * 1024, "GitHub metadata response exceeds its bound")
        try:
            return parse_json(raw)
        except ValueError:
            raise ValueError("GitHub metadata response is invalid; reconcile remote state") from None


def verify_repository(api, plan, *, private=True):
    user = api.request("GET", "/user")
    repo = api.request("GET", "/")
    require(user.get("login", "").casefold() == OWNER and repo.get("id") == REPOSITORY_ID
            and repo.get("full_name") == REPOSITORY and repo.get("url") == REPOSITORY_API and repo.get("private") is private
            and repo.get("permissions", {}).get("push") is True and repo.get("default_branch") == "main",
            "publisher account, repository privacy or write authority mismatch")
    require(api.request("GET", "/commits/main").get("sha") == plan["source_commit"], "published main differs from the reviewed source commit")
    if plan["tag"] == "v0.2.1":
        # GitHub also hides private resources with 404. Establish admin-read on
        # this repo before interpreting the documented "immutability disabled" 404.
        access = api.request("GET", "/actions/permissions")
        require(isinstance(access, dict) and type(access.get("enabled")) is bool,
                "cannot establish read access to repository release settings")
        require(api.request("GET", "/immutable-releases", missing_ok=True) is None,
                "immutable releases do not permit adding Setup after the installed upgrade")
    return repo


def machine_fingerprint(rows):
    """Match what a deployed reader uses. Retiring a separate human Setup is not a missing hop."""
    require(isinstance(rows, list) and 1 <= len(rows) <= 128, HISTORY_DRIFT)
    ids, names, selected = set(), set(), {}
    for row in rows:
        name, asset_id = row["name"], row["id"]
        require(isinstance(name, str) and name not in names and integer(asset_id, 2**53 - 1)
                and asset_id not in ids and row["state"] == "uploaded", HISTORY_DRIFT)
        ids.add(asset_id)
        names.add(name)
        if name in MACHINE_CONTROLS | DELTA_CONTROLS or re.fullmatch(r"delta-[0-9]{3}\.bin", name):
            require(integer(row["size"], MAX_ASSET) and isinstance(row["digest"], str)
                    and re.fullmatch("sha256:[a-f0-9]{64}", row["digest"]), HISTORY_DRIFT)
            selected[name] = [asset_id, row["size"], row["digest"]]
    require((MACHINE_CONTROLS | DELTA_CONTROLS | {"delta-001.bin"}) <= selected.keys(), HISTORY_DRIFT)
    return hashlib.sha256(json.dumps(selected, sort_keys=True, separators=(",", ":")).encode("ascii")).hexdigest()


def validate_machine_history(history, prior):
    require(isinstance(history, list) and len(history) <= 512, HISTORY_DRIFT)
    last, seen = (0, 2, 6), set()
    for row in history:
        require(isinstance(row, dict) and set(row) == {"tag", "release_id", "assets_sha256"}
                and isinstance(row["tag"], str) and APPLICATION_TAG.fullmatch(row["tag"])
                and integer(row["release_id"], 2**53 - 1) and row["release_id"] not in seen
                and sha(row["assets_sha256"]), HISTORY_DRIFT)
        version = tuple(map(int, row["tag"][1:].split(".")))
        require(version > last, HISTORY_DRIFT)
        last = version
        seen.add(row["release_id"])
    if history:
        require(all(history[-1][key] == prior[key] for key in ("tag", "release_id")), HISTORY_DRIFT)
    else:
        require(prior["tag"] == "v0.2.4", HISTORY_DRIFT)


def verify_successor_version(api, plan, *, expected_prior=None, machine_history=None):
    if plan["kind"] != "dependencies":
        latest = api.request("GET", "/releases/latest")
        prior = latest.get("tag_name", "")
        if expected_prior is not None:
            error = "latest public release differs from the reviewed remote binding"
            require(isinstance(expected_prior, dict) and set(expected_prior) == {"tag", "release_id", "source_commit"}
                    and prior == expected_prior["tag"] and isinstance(prior, str) and APPLICATION_TAG.fullmatch(prior)
                    and integer(latest.get("id"), 2**53 - 1) and latest["id"] == expected_prior["release_id"], error)
            ref = api.request("GET", f"/git/ref/tags/{prior}")
            require(ref.get("ref") == f"refs/tags/{prior}" and
                    api.request("GET", f"/commits/refs/tags/{prior}").get("sha") == expected_prior["source_commit"], error)
            validate_machine_history(machine_history, expected_prior)
            if machine_history:
                require(machine_fingerprint(latest.get("assets")) == machine_history[-1]["assets_sha256"], HISTORY_DRIFT)
        require(isinstance(prior, str) and re.fullmatch(r"v[0-9]+\.[0-9]+\.[0-9]+", prior)
                and latest.get("draft") is False and latest.get("prerelease") is False
                and tuple(map(int, prior[1:].split("."))) < tuple(map(int, plan["tag"][1:].split("."))),
                "application tag is not newer than the current stable release")


def matching_releases(api, tag, *, machine_history=None):
    matches = []
    pending = {entry["tag"]: entry for entry in machine_history or ()}
    for page in range(1, 21):
        rows = api.request("GET", f"/releases?per_page={PAGE_SIZE}&page={page}")
        require(isinstance(rows, list) and len(rows) <= PAGE_SIZE, "GitHub release listing is invalid")
        matches.extend(row["id"] for row in rows if row.get("tag_name") == tag)
        if machine_history is not None:
            # A user still on the local delivery needs every intervening
            # signed Release, not merely the one returned by /latest.
            for row in rows:
                name = row.get("tag_name")
                if (name == tag or row.get("draft") is True or row.get("prerelease") is True
                        or not isinstance(name, str) or not APPLICATION_TAG.fullmatch(name)
                        or tuple(map(int, name[1:].split("."))) <= (0, 2, 6)):
                    continue
                pinned = pending.pop(name, None)
                require(pinned is not None and row.get("draft") is False and row.get("prerelease") is False
                        and integer(row.get("id"), 2**53 - 1) and row["id"] == pinned["release_id"]
                        and machine_fingerprint(row.get("assets")) == pinned["assets_sha256"], HISTORY_DRIFT)
        if len(rows) < PAGE_SIZE:
            require(not pending, HISTORY_DRIFT)
            return matches
    raise ValueError("GitHub release listing exceeds review scope")


def tag_absent(api, tag):
    require(api.request("GET", f"/git/ref/tags/{tag}", missing_ok=True) is None,
            "the reviewed tag already exists; this tool will not overwrite it")


def draft_tag_commit(api, plan):
    tag = plan["tag"]
    ref = api.request("GET", f"/git/ref/tags/{tag}", missing_ok=True)
    if ref is None:
        return None
    commit = api.request("GET", f"/commits/{tag}").get("sha")
    require(ref.get("ref") == f"refs/tags/{tag}" and commit == plan["source_commit"], "draft tag points to a different source commit")
    return commit


def asset_binding(row, expected):
    asset_id = row.get("id")
    require(integer(asset_id, 2**53 - 1) and row.get("name") == expected["name"] and row.get("state") == "uploaded"
            and row.get("url") == f"{REPOSITORY_API}/releases/assets/{asset_id}"
            and type(row.get("size")) is int and row["size"] == expected["size_bytes"]
            and row.get("digest") == "sha256:" + expected["sha256"], "uploaded asset differs from the reviewed name, size or digest")
    return {key: row[key] for key in ("id", "name", "size", "state", "digest", "url")}


def verify_release(row, plan, assets, *, draft):
    release_id = row.get("id")
    require(integer(release_id, 2**53 - 1) and row.get("tag_name") == plan["tag"] and row.get("draft") is draft
            and row.get("prerelease") is is_prerelease(plan) and row.get("name") == plan["title"]
            and row.get("body") == plan["notes"] and row.get("url") == f"{REPOSITORY_API}/releases/{release_id}"
            and (row.get("target_commitish") == plan["source_commit"] if draft else bool(row.get("published_at"))),
            "release identity, visibility, target or notes changed")
    rows = row["assets"]
    require(isinstance(rows, list) and len(rows) == len(assets) and {item["name"] for item in rows} == assets.keys(),
            "release asset inventory differs from the allowlist")
    bindings = {item["name"]: asset_binding(item, assets[item["name"]]) for item in rows}
    require(len({item["id"] for item in bindings.values()}) == len(bindings), "release asset IDs are not unique")
    return release_id, bindings


def stage_draft(api, plan, assets, files, plan_digest, evidence, *, package_smoke_sha256=None,
                public_predecessor=None, machine_history=None):
    if plan["tag"] == "v0.2.1":
        require_machine_upload(assets, package_smoke_sha256)
    verify_repository(api, plan, private=public_predecessor is None)
    verify_successor_version(api, plan, expected_prior=public_predecessor, machine_history=machine_history)
    tag_absent(api, plan["tag"])
    require(not matching_releases(api, plan["tag"], machine_history=machine_history),
            "a release already uses the reviewed tag; inspect it without overwriting")
    context = {"schema_version": 1, "repository_id": REPOSITORY_ID, "source_commit": plan["source_commit"],
               "plan_sha256": plan_digest, "kind": plan["kind"], "tag": plan["tag"]}
    if public_predecessor is not None:
        context["public_predecessor"] = public_predecessor
        context["machine_history"] = machine_history
    if package_smoke_sha256 is not None:
        context.update(delivery_stage="machine_only_before_original_020_upgrade",
                       package_smoke_sha256=package_smoke_sha256)
    write_new(evidence, "draft-intent.json", context)
    draft = api.request("POST", "/releases", body={"tag_name": plan["tag"], "target_commitish": plan["source_commit"],
                        "name": plan["title"], "body": plan["notes"], "draft": True,
                        "prerelease": is_prerelease(plan), "make_latest": "false"})
    release_id, _ = verify_release(draft, plan, {}, draft=True)
    upload = f"/releases/{release_id}/assets"
    require(draft.get("upload_url") == UPLOAD_API + upload + "{?name,label}", "GitHub upload target differs from the draft identity")
    write_new(evidence, "draft-created.json", {**context, "release_id": release_id})
    uploaded = {}
    for number, (name, row) in enumerate(assets.items(), 1):
        write_new(evidence, f"upload-intent-{number:03}.json", {"release_id": release_id, "name": name, "sha256": row["sha256"]})
        uploaded[name] = asset_binding(api.request("POST", upload, upload=(row, files[name])), row)
        write_new(evidence, f"uploaded-{number:03}.json", uploaded[name])
    found_id, found = verify_release(api.request("GET", f"/releases/{release_id}"), plan, assets, draft=True)
    require(found_id == release_id and found == uploaded, "uploaded draft bindings changed")
    write_new(evidence, "draft-receipt.json", {**context, "status": "verified_draft_not_published", "release_id": release_id,
              "draft_tag_commit": draft_tag_commit(api, plan), "assets": found})
    return release_id


def publish_verified(api, plan, assets, receipt, plan_digest, evidence, *, public_predecessor=None, machine_history=None):
    if plan["tag"] == "v0.2.1":
        require(receipt.get("delivery_stage") == "machine_only_before_original_020_upgrade", "not a machine-only draft")
        require_machine_upload(assets, receipt.get("package_smoke_sha256"))
    require(not (evidence / "publish-intent.json").exists(), "publication already attempted; inspect GitHub without replay")
    require(receipt.get("status") == "verified_draft_not_published" and receipt.get("plan_sha256") == plan_digest
            and receipt.get("public_predecessor") == public_predecessor
            and receipt.get("machine_history") == machine_history
            and receipt.get("repository_id") == REPOSITORY_ID and receipt.get("tag") == plan["tag"]
            and receipt.get("kind") == plan["kind"] and receipt.get("source_commit") == plan["source_commit"],
            "publish requires the matching verified draft receipt")
    release_id = receipt["release_id"]
    require(integer(release_id, 2**53 - 1), "verified draft ID is invalid")
    repo = verify_repository(api, plan, private=public_predecessor is None)
    verify_successor_version(api, plan, expected_prior=public_predecessor, machine_history=machine_history)
    require(draft_tag_commit(api, plan) == receipt["draft_tag_commit"], "tag appeared or changed after the verified draft; no overwrite")
    require(matching_releases(api, plan["tag"], machine_history=machine_history) == [release_id],
            "release tag no longer uniquely identifies this draft")
    found_id, found = verify_release(api.request("GET", f"/releases/{release_id}"), plan, assets, draft=True)
    require(found_id == release_id and found == receipt["assets"], "verified draft changed before publication")
    prerelease = is_prerelease(plan)
    intent = {"release_id": release_id, "plan_sha256": plan_digest, "tag": plan["tag"]}
    if plan["kind"] != "dependencies" and requires_delta(plan["tag"]):
        # Sample a real signed file extent while the release is still a draft.
        # This is publisher transport evidence, not an installed-client rehearsal.
        index = assets["update-delta.json"]
        delta = importlib.import_module("prepare-file-delta")
        rows = read_file(index["path"], delta.MAX_INDEX_BYTES, index["sha256"])["files"]
        candidates = (row for row in rows if 0 < row["size_bytes"] <= 65536
                      and row["size_bytes"] < found[row["asset"]]["size"])
        sample = max(candidates, key=lambda row: (row["offset"] > 0, row["size_bytes"]), default=None)
        require(sample is not None, "no bounded signed extent for GitHub range verification")
        part = found[sample["asset"]]
        start, count = sample["offset"], sample["size_bytes"]
        raw, cdn = api.read_range(part["id"], count, (start, start + count - 1, part["size"]))
        require(hashlib.sha256(raw).hexdigest() == sample["sha256"], "GitHub draft range digest differs")
        intent["verified_draft_range"] = {"asset_id": part["id"], "offset": start, "size_bytes": count,
                                          "sha256": sample["sha256"], "redirected": cdn, "status": 206}
    if public_predecessor is not None:
        verify_successor_version(api, plan, expected_prior=public_predecessor, machine_history=machine_history)
        # Even an empty approved history rules out a newly inserted stable hop.
        require(matching_releases(api, plan["tag"], machine_history=machine_history) == [release_id],
                "release tag no longer uniquely identifies this draft")
        intent["public_predecessor"] = public_predecessor
    write_new(evidence, "publish-intent.json", intent)
    api.request("PATCH", f"/releases/{release_id}", body={"draft": False, "prerelease": prerelease,
                "make_latest": "false" if prerelease else "true"})
    published = api.request("GET", f"/releases/tags/{plan['tag']}")
    actual_id, actual = verify_release(published, plan, assets, draft=False)
    require(actual_id == release_id and actual == found and api.request("GET", f"/commits/{plan['tag']}").get("sha") == plan["source_commit"],
            "published tag, commit or asset binding changed")
    latest = api.request("GET", "/releases/latest", missing_ok=plan["kind"] == "dependencies")
    latest_id = (latest or {}).get("id")
    require(latest_id != release_id if prerelease else latest_id == release_id,
            "published release did not retain the required latest-release classification")
    if plan["kind"] == APPLICATION_PRERELEASE:
        latest_tag = (latest or {}).get("tag_name")
        require(integer(latest_id, 2**53 - 1) and isinstance(latest_tag, str)
                and APPLICATION_TAG.fullmatch(latest_tag) and latest_tag != plan["tag"]
                and latest.get("draft") is False and latest.get("prerelease") is False,
                "private application prerelease did not remain outside the latest stable release")
    if public_predecessor is not None:
        # The new latest is not evidence that all earlier online hops survived.
        require(matching_releases(api, plan["tag"], machine_history=machine_history) == [release_id],
                "release tag no longer uniquely identifies this publication; inspect GitHub without replay")
    write_new(evidence, "repository.json", {key: repo[key] for key in ("id", "full_name", "url", "private")})
    snapshot = {key: published[key] for key in ("id", "url", "tag_name", "draft", "prerelease", "published_at")}
    snapshot_sha = write_new(evidence, "published-release.json", {**snapshot, "assets": list(actual.values())})
    status = "published_private_verified" if public_predecessor is None else "published_public_verified"
    proof = {**receipt, "status": status}
    if public_predecessor is not None and tuple(map(int, plan["tag"][1:].split("."))) > (0, 2, 6):
        proof["published_release_sha256"] = snapshot_sha
    write_new(evidence, "published-receipt.json", proof)
    return release_id


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    mode = parser.add_mutually_exclusive_group(required=True)
    mode.add_argument("--verify-local-plan", action="store_true", help="Check the signed files without credentials or contacting GitHub")
    mode.add_argument("--stage-reviewed-draft", action="store_true")
    mode.add_argument("--publish-verified-draft", action="store_true")
    parser.add_argument("--plan", type=Path, required=True)
    for name in ("evidence", "credential-manager"):
        parser.add_argument("--" + name, type=Path)
    parser.add_argument("--plan-sha256", required=True)
    parser.add_argument("--require-online-from", action="append", metavar="BUILD_ID",
                        help="Require exactly these installed source builds in the reviewed delta plan")
    parser.add_argument("--draft-receipt-sha256")
    parser.add_argument("--minisign", type=Path, help="Reviewed Minisign executable for staging a signed delta plan")
    parser.add_argument("--minisign-sha256", help="Exact SHA-256 of the reviewed Minisign executable")
    parser.add_argument("--update-channel-only", action="store_true",
                        help="0.2.1: send only machine assets to the original client's private update repository")
    parser.add_argument("--package-smoke-receipt", type=Path)
    parser.add_argument("--package-smoke-sha256")
    args = parser.parse_args(argv)
    try:
        require(os.name == "nt", "publisher requires Windows pinned file handles")
        require(sha(args.plan_sha256) and (sha(args.draft_receipt_sha256) if args.publish_verified_draft else args.draft_receipt_sha256 is None),
                "explicit reviewed plan and publication receipt digests are required")
        if args.verify_local_plan:
            require(args.evidence is None and args.credential_manager is None,
                    "local verification does not take publication credentials or an evidence directory")
        else:
            require(args.evidence is not None and args.credential_manager is not None,
                    "publication requires an evidence directory and credential manager")
            evidence = plain_path(args.evidence)
            require(evidence != REVIEW_ROOT and evidence.is_relative_to(REVIEW_ROOT) and evidence.parent.is_dir(),
                    "publication evidence must be under .validation")
        plan, assets = release_plan(args.plan, args.plan_sha256)
        channel = plan["tag"] == "v0.2.1" and not args.verify_local_plan
        if channel:
            require(args.update_channel_only and args.package_smoke_receipt is not None and sha(args.package_smoke_sha256),
                    "0.2.1 requires full-package smoke acceptance and machine-only upload before the original 0.2.0 upgrade")
            smoke_path = plain_path(args.package_smoke_receipt)
            require(smoke_path.is_relative_to(REVIEW_ROOT), "package smoke receipt must be under .validation")
            from tools.verify.windows_021_packaged_smoke import verify_receipt
            verify_receipt(smoke_path, args.package_smoke_sha256, build_id=plan["build_id"],
                           manifest_sha256=plan["manifest_sha256"],
                           installer_bundle_receipt_sha256=plan["human_bundle"]["sha256"])
        else:
            require(not args.update_channel_only and args.package_smoke_receipt is None and args.package_smoke_sha256 is None,
                    "package smoke and channel options are only for the 0.2.1 update-channel upload")
        if args.require_online_from is not None:
            required_sources = args.require_online_from
            require(plan["kind"] == "application" and requires_delta(plan["tag"])
                    and all(sha(value) for value in required_sources)
                    and len(set(required_sources)) == len(required_sources)
                    and set(plan["source_build_ids"]) == set(required_sources),
                    "reviewed update does not support the exact required installed builds")
        verify_delta = not args.publish_verified_draft and plan["kind"] != "dependencies" and requires_delta(plan["tag"])
        require(verify_delta or (args.minisign is None and args.minisign_sha256 is None),
                "Minisign arguments are only used to check or stage file-delta assets")
        require(not verify_delta or (args.minisign is not None and sha(args.minisign_sha256)),
                "a reviewed Minisign executable digest is required for file-delta")
        if not args.publish_verified_draft:
            with ExitStack() as stack:
                if args.stage_reviewed_draft:
                    require(not evidence.exists(), "draft evidence already exists; no replay")
                files = verified_assets(assets, stack)
                if verify_delta:
                    verify_delta_for_stage(plan, assets, files, args.minisign, args.minisign_sha256)
                if args.verify_local_plan:
                    print(f"Verified local plan and {len(files)} assets; no GitHub access or publication.")
                    return
                if channel:
                    assets = machine_assets_021(plan, assets)
                api = GitHub(existing_publisher_token(args.credential_manager))
                evidence.mkdir()
                release_id = stage_draft(api, plan, assets, files, args.plan_sha256, evidence,
                                         package_smoke_sha256=args.package_smoke_sha256)
            print(f"Verified draft {release_id}; not published.")
        else:
            require(not (evidence / "publish-intent.json").exists(), "publication already attempted; inspect GitHub without replay")
            receipt = read_file(evidence / "draft-receipt.json", 256 * 1024, args.draft_receipt_sha256)
            if channel:
                require(receipt.get("delivery_stage") == "machine_only_before_original_020_upgrade"
                        and receipt.get("package_smoke_sha256") == args.package_smoke_sha256,
                        "draft is not the reviewed smoke-bound machine-only upload")
                assets = machine_assets_021(plan, assets)
            api = GitHub(existing_publisher_token(args.credential_manager))
            release_id = publish_verified(api, plan, assets, receipt, args.plan_sha256, evidence)
            print(f"Published private release {release_id}; installed acceptance is separate.")
    except ValueError as error:
        parser.exit(2, f"Private release stopped: {error}\n")
    except (OSError, KeyError, TypeError, AttributeError):
        parser.exit(2, "Private release stopped: invalid local or remote evidence; inspect before any retry.\n")


if __name__ == "__main__":
    sys.path.insert(0, str(ROOT))
    main()
