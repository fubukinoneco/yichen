"""Materialize and optionally install the reviewed SoVITS candidate, never a release lock."""
from __future__ import annotations

import argparse
from email.parser import BytesParser
import hashlib
from io import BytesIO
import json
import os
from pathlib import Path, PurePosixPath
import re
from subprocess import DEVNULL, STDOUT, run
import sys
from urllib.parse import unquote, urlsplit
from zipfile import ZipFile

from prepare_sovits_source_wheels import G2P_REFERENCE, ROOT, SOURCES, plain_path, verified_input, wheel_identity, wheel_receipt


BASE_SHA256 = "10f7221c5eaa1bb78c24aeff00a4a34234ca8ec8ae038c4052acfdd65ab71966"
BASE_VENV_BOOTSTRAP = {"pip": "23.0.1", "setuptools": "65.5.0"}
NOTICE_NAME = re.compile(r"(?i)^(?:licen[cs]e|copying|notice|copyright|third[-_ ]?party[-_ ]?(?:notices?|licen[cs]es?))(?:[-_.].*)?$")
WHEEL_NAME = re.compile(r"[A-Za-z0-9_.+\-]+\.whl")
SHA256 = re.compile(r"[a-f0-9]{64}")
BLOCKERS = ["publisher_wheel_asset_binding_required", "third_party_notice_and_license_review_required",
            "cuda_vendor_runtime_terms_review_required", "managed_bat_install_and_activation_acceptance_required"]
OMITTED = {"wordsegment", "distance"}
WHEEL_COUNT = 91


def read_json(path, limit=8 * 1024 * 1024):
    with plain_path(path).open("rb") as stream:
        data = stream.read(limit + 1)
    if len(data) > limit:
        raise ValueError("receipt exceeds its finite bound")
    return json.loads(data)


def write_json(path, value):
    with path.open("x", encoding="utf-8", newline="\n") as stream:
        stream.write(json.dumps(value, ensure_ascii=True, indent=2) + "\n")


def cache_asset(identity, cache, evidence, *, verified_mirror=False):
    name = identity["filename"]
    if re.fullmatch(r"[A-Za-z0-9_.+\-]+", name) is None or Path(name).name != name:
        raise ValueError("invalid cached artifact filename")
    path = plain_path(cache / name)
    key = "actual_" if verified_mirror else ""
    size_key = "actual_size" if verified_mirror else "size_bytes"
    if (SHA256.fullmatch(identity["sha256"]) is None
            or evidence["status"] != "downloaded_verified"
            or evidence[key + "sha256"] != identity["sha256"] or evidence[size_key] != identity["size_bytes"]
            or (not verified_mirror and plain_path(evidence["path"]) != path)
            or path.stat().st_size != identity["size_bytes"]):
        raise ValueError(f"cached artifact no longer matches acquisition evidence: {name}")
    return path


def vendor_url(item):
    # The acquisition used the official download alias for the same PyTorch artifact.
    return item["url"].replace("https://download-r2.pytorch.org/whl/", "https://download.pytorch.org/whl/", 1)


def wheel_row(name, version, item, path, *, publisher=False):
    if (re.fullmatch(r"[a-z0-9]+(?:-[a-z0-9]+)*", name) is None
            or re.fullmatch(r"[0-9][A-Za-z0-9_.+\-]*", version) is None
            or WHEEL_NAME.fullmatch(path.name) is None or SHA256.fullmatch(item["sha256"]) is None
            or type(item["size_bytes"]) is not int or item["size_bytes"] <= 0):
        raise ValueError("invalid wheel identity")
    if publisher and (name not in SOURCES or version != SOURCES[name]["version"] or path.name != wheel_identity(name)[0]):
        raise ValueError(f"unreviewed publisher wheel identity: {name}")
    origin = None if publisher else vendor_url(item)
    if origin:
        url = urlsplit(origin)
        if (url.scheme != "https" or url.netloc not in {"files.pythonhosted.org", "download.pytorch.org"}
                or url.query or url.fragment or unquote(url.path.rsplit("/", 1)[-1]) != path.name):
            raise ValueError(f"unreviewed vendor wheel URL: {name}")
    with ZipFile(path) as wheel:
        matches = [info for info in wheel.infolist() if info.filename.endswith(".dist-info/METADATA")]
        if len(matches) != 1 or matches[0].file_size > 1024 * 1024:
            raise ValueError(f"unexpected wheel metadata layout: {name}")
        metadata = BytesParser().parsebytes(wheel.read(matches[0]))
        if (re.sub(r"[-_.]+", "-", metadata["Name"]).lower(), metadata["Version"]) != (name, version):
            raise ValueError(f"wheel metadata mismatch: {name}")
        members = wheel.infolist()
        license_info = {"expression": metadata.get("License-Expression"), "declaration": metadata.get("License"),
                        "classifiers": [x for x in metadata.get_all("Classifier", []) if x.startswith("License ::")]}
        notices = [entry.filename for entry in members if not entry.is_dir() and NOTICE_NAME.fullmatch(PurePosixPath(entry.filename).name)
                   and 0 < entry.file_size <= 2 * 1024 * 1024]
        native_dlls = [entry.filename for entry in members if entry.filename.lower().endswith(".dll")]
        expanded_bytes = sum(info.file_size for info in members)
    return {"distribution": name, "version": version, "artifact": {"name": path.name, "size_bytes": item["size_bytes"],
            "sha256": item["sha256"], **({"url": origin} if origin else {})}, "source_kind": "publisher" if publisher else "official",
            "local_path": str(path), "license_evidence": license_info, "wheel_notice_members": notices,
            "native_dll_members": native_dlls, "expanded_wheel_bytes": expanded_bytes}


def publisher_wheel_row(name, item, wheelhouse, reference):
    expected = SOURCES[name]
    filename, dist_info = wheel_identity(name)
    if item["source"] != expected["archive"] or item["version"] != expected["version"] or item["name"] != filename:
        raise ValueError(f"publisher wheel provenance changed: {name}")
    path = plain_path(wheelhouse / filename)
    if path.stat().st_size != item["size_bytes"] or not 0 < item["size_bytes"] <= 32 * 1024 * 1024:
        raise ValueError(f"publisher wheel length changed: {name}")
    if name == "g2p-en":
        license_bytes = reference.read("g2p_en-2.1.0.dist-info/LICENSE.txt")
    else:
        with ZipFile(path) as wheel:
            license_bytes = wheel.read(dist_info + "/licenses/LICENSE")
        pin = expected["notice"]
        if len(license_bytes) != pin["size_bytes"] or hashlib.sha256(license_bytes).hexdigest() != pin["sha256"]:
            raise ValueError(f"publisher wheel notice differs from its pin: {name}")
    actual = wheel_receipt(path, name, license_bytes, reference=reference)
    if actual != item:
        raise ValueError(f"publisher wheel receipt differs from validated bytes: {name}")
    return {**wheel_row(name, item["version"], item, path, publisher=True), "publisher_build": actual}


def validate_closed_inventory(rows, expected):
    names = {row["distribution"] for row in rows}
    filenames = {row["artifact"]["name"].casefold() for row in rows}
    publishers = {row["distribution"] for row in rows if row["source_kind"] == "publisher"}
    if (len(rows) != WHEEL_COUNT or len(filenames) != WHEEL_COUNT or len(names) != WHEEL_COUNT
            or names != expected or names & OMITTED or publishers != set(SOURCES)):
        raise ValueError("expected exactly 91 distinct reviewed wheels without Distance or wordsegment")


def stage_notices(output, rows, research, base, base_exe):
    notices = output / "notices"
    notices.mkdir()
    index = []

    def emit(group, original, data, provenance):
        directory = notices / group
        directory.mkdir(exist_ok=True)
        basename = re.sub(r"[^A-Za-z0-9_.-]", "_", PurePosixPath(original).name)
        target = directory / f"{len(index):04d}-{basename}"
        with target.open("xb") as stream:
            stream.write(data)
        index.append({"distribution": group, "original": original, "path": target.relative_to(notices).as_posix(),
                      "size_bytes": len(data), "sha256": hashlib.sha256(data).hexdigest(), **provenance})

    for row in rows:
        name = row["distribution"]
        with ZipFile(row["local_path"]) as wheel:
            for member in row["wheel_notice_members"]:
                emit(name, member, wheel.read(member), {"wheel_sha256": row["artifact"]["sha256"]})
        if name in {"flatbuffers", "loguru", "tokenizers"}:
            for item in research[name]["upstream_notice_followup"]["files"]:
                path = ROOT / item["cache_path"]
                data = verified_input(path, {**item, "name": path.name})
                emit(name, path.name, data, {"url": item["download_url"]})
    for member in base["notice_paths"]:
        if (not member.startswith("python/") or "\\" in member or ":" in member
                or any(part in {"", "..", "."} for part in member.split("/"))):
            raise ValueError("invalid base notice member")
        with plain_path(base_exe.parent / member.removeprefix("python/")).open("rb") as stream:
            data = stream.read(2 * 1024 * 1024 + 1)
        if not data or len(data) > 2 * 1024 * 1024:
            raise ValueError("invalid base notice length")
        emit("python-base", member, data, {"base_archive_sha256": base["archive"]["sha256"]})
    write_json(notices / "INDEX.json", {"scope": "original_notice_evidence_not_redistribution_clearance", "files": index})


def install(output, base, rows):
    temp = output / "tmp"
    temp.mkdir()
    env = {k.upper(): v for k, v in os.environ.items()
           if k.upper() in {"PATH", "SYSTEMROOT", "WINDIR", "SYSTEMDRIVE", "COMSPEC", "PATHEXT"}}
    env.update({name: str(temp) for name in ("TEMP", "TMP", "HOME", "USERPROFILE", "APPDATA", "LOCALAPPDATA")})
    env.update(PIP_CONFIG_FILE=os.devnull, PIP_NO_INDEX="1")
    flags = ["-I", "-B", "-X", "utf8=1"]
    venv = output / "env"
    python = venv / "Scripts/python.exe"
    pip = [str(python), *flags, "-m", "pip", "--isolated", "--disable-pip-version-check"]
    steps = [
        ("create-venv", [str(base), *flags, "-m", "venv", "--copies", str(venv)], 180),
        ("pip-install", [*pip, "install", "--no-index", "--no-cache-dir", "--require-hashes", "--only-binary=:all:",
                         "-r", str(output / "requirements.txt")], 1200),
        ("pip-check", [*pip, "check"], 60),
        ("versions", [*pip, "list", "--format=json"], 60),
    ]
    for label, command, timeout in steps:
        print(label, flush=True)
        with (output / (label + ".log")).open("xb") as log:
            run(command, env=env, cwd=output, stdin=DEVNULL, stdout=log, stderr=STDOUT, check=True, timeout=timeout)
    record_install_receipt(output, base, rows)


def record_install_receipt(output, base, rows):
    venv = output / "env"
    python = venv / "Scripts/python.exe"
    if not python.is_file() or (output / "pip-check.log").read_text(encoding="utf-8").strip() != "No broken requirements found.":
        raise ValueError("successful isolated pip check evidence is missing")
    versions = {re.sub(r"[-_.]+", "-", item["name"]).lower(): item["version"]
                for item in read_json(output / "versions.log")}
    expected = {row["distribution"]: row["version"] for row in rows}
    if versions != {**BASE_VENV_BOOTSTRAP, **expected}:
        raise ValueError("installed distribution set does not match the candidate lock")
    write_json(output / "install-receipt.json", {"scope": "isolated_technical_candidate_only", "status": "installed",
        "python": str(python), "base_python": str(base), "site_packages": str(venv / "Lib/site-packages"),
        "pip_check": "passed", "pinned_wheels": len(expected), "base_venv_bootstrap": BASE_VENV_BOOTSTRAP,
        "release_admission": "blocked"})


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for option in ("research", "cache", "acquisition", "torch-acquisition", "base-receipt", "build-receipt", "output"):
        parser.add_argument("--" + option, type=plain_path, required=True)
    parser.add_argument("--install", action="store_true", help="install only in a new isolated publisher validation venv")
    args = parser.parse_args()
    if not args.output.is_relative_to(ROOT / "var/build-tools") or not args.output.parent.is_dir():
        parser.error("output must be a new directory under var/build-tools")
    research = read_json(args.research)
    packages = {entry["name"]: entry for entry in research["packages"]}
    if (len(research["packages"]) != 93 or len(packages) != 93
            or not OMITTED.issubset(packages) or packages["g2p-en"]["version"] != "2.1.0"
            or {name for name, entry in packages.items() if entry["source_state"] == "source_build_required"}
            != {"jieba-fast", "jieba", "distance"}):
        raise ValueError("reviewed package inventory changed")
    candidates = {entry["name"]: entry for entry in research["gpu_replacement_candidates"]}
    if set(candidates) != {"torch", "torchaudio"} or {entry["version"] for entry in candidates.values()} != {"2.10.0+cu128"}:
        raise ValueError("reviewed shared CUDA pair changed")
    acquired = {entry["filename"]: entry for entry in read_json(args.acquisition)["results"]}
    build = read_json(args.build_receipt)
    built = {entry["distribution"]: entry for entry in build["wheels"]}
    if (build["schema_version"] != 2 or build["scope"] != "publisher_wheel_build_only"
            or len(build["wheels"]) != len(SOURCES) or set(built) != set(SOURCES)):
        raise ValueError("expected the reviewed publisher-wheel build receipt")
    base = read_json(args.base_receipt)
    base_asset = base["archive"]
    if base_asset["sha256"] != BASE_SHA256 or base["base"]["version"] != "3.10.16":
        raise ValueError("expected the reviewed CPython base receipt")
    base_exe = plain_path(Path(base["base"]["prefix"]) / "python.exe")
    cache_asset(base_asset, args.cache, acquired[base_asset["filename"]])
    rows = []
    with ZipFile(BytesIO(verified_input(args.cache / G2P_REFERENCE["name"], G2P_REFERENCE))) as reference:
        for name, package in sorted(packages.items()):
            if name in OMITTED:
                # The managed worker replaces wordsegment; the downstream g2p metadata drops Distance.
                continue
            if name in built:
                rows.append(publisher_wheel_row(name, built[name], args.build_receipt.parent / "wheelhouse", reference))
            else:
                item = candidates.get(name, package["selected_candidate"])
                mirror = name == "torch"
                evidence = read_json(args.torch_acquisition) if mirror else acquired[item["filename"]]
                path = cache_asset(item, args.cache, evidence, verified_mirror=mirror)
                rows.append(wheel_row(name, item.get("version", package["version"]), item, path))
    validate_closed_inventory(rows, set(packages) - OMITTED)
    args.output.mkdir()
    stage_notices(args.output, rows, packages, base, base_exe)
    write_json(args.output / "dependency-candidate.json", {"schema_version": 1, "scope": "offline_shared_sovits_candidate_not_product_lock",
        "platform": "windows-x86_64", "python_abi": "cp310", "family": "shared-gpu", "admission": "blocked", "blockers": BLOCKERS,
        "python": {"archive": base_asset, "executable": "python/python.exe", "expanded_size_bytes": base["expanded_bytes"]},
        "wheels": rows, "expanded_wheel_bytes": sum(row["expanded_wheel_bytes"] for row in rows)})
    with (args.output / "requirements.txt").open("x", encoding="utf-8", newline="\n") as stream:
        for row in rows:
            stream.write(f"{row['distribution']} @ {Path(row['local_path']).as_uri()} --hash=sha256:{row['artifact']['sha256']}\n")
    if args.install:
        if os.name != "nt":
            parser.error("installation requires a Windows x86-64 publisher validation host")
        install(args.output, base_exe, rows)
    print(f"{len(rows)} locked local wheel inputs; production admission remains blocked", flush=True)


if __name__ == "__main__":
    main()
