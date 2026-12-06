"""Project reviewed SoVITS inputs into a review-only managed dependency lock."""
from __future__ import annotations

import argparse
import hashlib
import json
import os
from pathlib import Path
import re
import stat
from urllib.parse import unquote, urlsplit

from prepare_sovits_dependency_candidate import BASE_SHA256, BLOCKERS, SHA256, WHEEL_NAME, validate_closed_inventory
from prepare_sovits_source_wheels import ROOT, SOURCES, WINDOWS_RESERVED_NAME, plain_path, verified_input, wheel_identity


REVIEW_ROOT = ROOT / ".validation"
SUPPORT = ">=0.1.1, <0.2.0"
BASE_NAME = "cpython-3.10.16+20241219-x86_64-pc-windows-msvc-shared-install_only.tar.gz"
BASE_ARCHIVE = {"filename": BASE_NAME, "size_bytes": 38_932_005, "sha256": BASE_SHA256,
                "url": "https://github.com/astral-sh/python-build-standalone/releases/download/20241219/"
                       + BASE_NAME.replace("+", "%2B")}
BASE_EXPANDED_BYTES = 125_074_130
BASE_EXECUTABLE = "python/python.exe"
BUNDLED_WHEEL_DELIVERY = "sealed_program_wheelhouse"
BUNDLED_WHEEL_PINS = {
    "jieba-fast": (7_631_562, "4611faf746b14bbefc08ccd0af76e7e15d7c8a13b85205e57b1c349a06be805d"),
    "jieba": (19_315_389, "48e62054b5719223cd9dbb432f11b63f2e2bb7040034a43e36ba25317eb2fcb7"),
    "g2p-en": (3_118_402, "777c24dce885d785436cfe316f8d1b58270a882c9374c1216a817dc896107890"),
}


def require(condition, message):
    if not condition:
        raise ValueError(message)


def integer(value, maximum):
    return type(value) is int and 0 < value <= maximum


def sha(value):
    return isinstance(value, str) and SHA256.fullmatch(value) is not None


def read_record(path, limit=2 * 1024 * 1024):
    def unique_pairs(pairs):
        value = dict(pairs)
        require(len(value) == len(pairs), "duplicate JSON property in lock input")
        return value

    with plain_path(path).open("rb") as stream:
        require(stat.S_ISREG(os.fstat(stream.fileno()).st_mode), "lock input is not an ordinary file")
        raw = stream.read(limit + 1)
    require(len(raw) <= limit, "lock input exceeds size bound")
    record = json.loads(raw, object_pairs_hook=unique_pairs)
    require(isinstance(record, dict), "lock input must be a JSON object")
    return record, hashlib.sha256(raw).hexdigest()


def label(value):
    return isinstance(value, str) and 0 < len(value.strip()) <= 256 and value.isprintable()


def wheel_license(row, overrides):
    name = row["distribution"]
    if name in overrides:
        return overrides[name].strip()
    evidence = row["license_evidence"]
    classifiers = "; ".join(value.rsplit(" :: ", 1)[-1] for value in evidence["classifiers"])
    for value in (evidence["expression"], evidence["declaration"], classifiers):
        if label(value):
            return value.strip()
    raise ValueError(f"review must supply a license label for {name}")


def wheel_artifact(row):
    name, version, artifact = row["distribution"], row["version"], row["artifact"]
    filename = artifact.get("name")
    publisher = name in SOURCES
    require(re.fullmatch(r"[a-z0-9][a-z0-9-]{0,127}", name)
            and re.fullmatch(r"[0-9][A-Za-z0-9_.+\-]{0,127}", version) and isinstance(filename, str)
            and len(filename) <= 180 and WHEEL_NAME.fullmatch(filename) and not WINDOWS_RESERVED_NAME(filename)
            and sha(artifact.get("sha256")) and integer(artifact.get("size_bytes"), 32 * 2**20 if publisher else 32 * 2**30),
            "invalid wheel identity for managed dependencies")
    if publisher:
        require(row["source_kind"] == "publisher" and set(artifact) == {"name", "size_bytes", "sha256"}
                and version == SOURCES[name]["version"] and filename == wheel_identity(name)[0]
                and (artifact["size_bytes"], artifact["sha256"]) == BUNDLED_WHEEL_PINS[name],
                "publisher wheel identity differs from the reviewed source variant")
    else:
        require(row["source_kind"] == "official" and set(artifact) == {"name", "size_bytes", "sha256", "url"},
                "vendor artifacts must remain public downloads")
        url = urlsplit(artifact["url"])
        torch = name in {"torch", "torchaudio"}
        host, prefix = ("download.pytorch.org", "/whl/cu128/") if torch else ("files.pythonhosted.org", "/packages/")
        require(url.scheme == "https" and url.netloc == host and url.path.startswith(prefix)
                and unquote(url.path.rsplit("/", 1)[-1]) == filename and not url.query and not url.fragment
                and (not torch or version == "2.10.0+cu128"), "vendor wheel must keep the exact official download descriptor")
    return artifact


def verify_notices(index, directory, wheels):
    require(index.get("scope") == "original_notice_evidence_not_redistribution_clearance", "notice evidence kind is invalid")
    rows = {wheel["distribution"]: wheel for wheel in wheels}
    paths, members = set(), set()
    for entry in index["files"]:
        group, original = entry["distribution"], entry["original"]
        relative = entry["path"]
        require(re.fullmatch(re.escape(group) + r"/[A-Za-z0-9_.\-]+", relative)
                and relative.casefold() not in paths and (group, original) not in members
                and sha(entry["sha256"]) and integer(entry["size_bytes"], 2 * 1024 * 1024), "invalid notice index member")
        if group == "python-base":
            require(entry.get("base_archive_sha256") == BASE_SHA256, "notice is bound to a different Python base")
        else:
            wheel = rows.get(group)
            require(wheel is not None and (
                entry.get("wheel_sha256") == wheel["artifact"]["sha256"] and original in wheel["wheel_notice_members"]
                or group in {"flatbuffers", "loguru", "tokenizers"} and not wheel["wheel_notice_members"]
                and entry.get("url", "").startswith("https://raw.githubusercontent.com/")
            ), "notice is not bound to a reviewed wheel or its upstream follow-up")
        verified_input(directory / relative, {**entry, "name": relative})
        paths.add(relative.casefold())
        members.add((group, original))
    required = {(row["distribution"], name) for row in wheels for name in row["wheel_notice_members"]}
    require(required <= members and {group for group, _ in members} == {*rows, "python-base"}, "notice coverage is incomplete")


def materialize(candidate, review, index, notice_directory):
    require((candidate.get("schema_version"), candidate.get("scope"), candidate.get("platform"),
             candidate.get("python_abi"), candidate.get("family"), candidate.get("admission"), candidate.get("blockers"))
            == (1, "offline_shared_sovits_candidate_not_product_lock", "windows-x86_64", "cp310", "shared-gpu", "blocked", BLOCKERS),
            "expected the original blocked shared SoVITS candidate")
    base = candidate["python"]
    require(base == {"archive": BASE_ARCHIVE, "executable": BASE_EXECUTABLE, "expanded_size_bytes": BASE_EXPANDED_BYTES},
            "Python base identity differs from the native updater pin")
    wheels = candidate["wheels"]
    names = {row["distribution"] for row in wheels}
    validate_closed_inventory(wheels, names)
    require({"torch", "torchaudio", "onnxruntime"} <= names and not names & {"onnxruntime-gpu", "torchvision"},
            "wrong shared SoVITS consumer inventory")
    publisher = {}
    for wheel in wheels:
        artifact = wheel_artifact(wheel)
        if wheel["distribution"] in SOURCES:
            publisher[artifact["name"]] = artifact
    overrides, size = review["license_overrides"], review["installed_size_bytes"]
    require(set(review) == {"schema_version", "candidate_sha256", "notice_index_sha256", "publisher_wheel_delivery",
                            "vendor_runtime_delivery", "approved_publisher_wheel_sha256", "installed_size_bytes",
                            "python_license", "license_overrides"}
            and review["schema_version"] == 1 and review["vendor_runtime_delivery"] == "official_download_not_redistributed"
            and review["publisher_wheel_delivery"] == BUNDLED_WHEEL_DELIVERY
            and review["approved_publisher_wheel_sha256"] == {name: row["sha256"] for name, row in publisher.items()}
            and label(review["python_license"]) and isinstance(overrides, dict)
            and overrides.keys() <= names and all(label(value) for value in overrides.values()),
            "missing exact publisher, vendor delivery or license review")
    expanded = candidate["expanded_wheel_bytes"]
    require(integer(size, 128 * 2**30) and integer(expanded, size)
            and expanded == sum(row["expanded_wheel_bytes"] for row in wheels), "installed size budget is missing or below candidate expansion")
    shared_wheels = []
    for row in wheels:
        artifact = dict(row["artifact"])
        if artifact["name"] in publisher:
            artifact["bundled"] = True
        shared_wheels.append({"distribution": row["distribution"], "version": row["version"], "artifact": artifact,
                              "license": wheel_license(row, overrides)})
    verify_notices(index, notice_directory, wheels)
    archive = {"name": BASE_NAME, **{key: value for key, value in BASE_ARCHIVE.items() if key != "filename"}}
    python = {**base, "archive": archive, "license": review["python_license"].strip()}
    common = {"supported_program": SUPPORT, "python_abi": "cp310", "consumers": ["sovits"]}
    return {"schema_version": 1, "platform": "windows-x86_64", "families": [
        {**common, "family": "cpu", "admission": "blocked", "blockers": ["legacy_cpu_family_not_a_separate_managed_install"],
         "python": None, "wheels": [], "installed_size_bytes": None},
        {**common, "family": "shared-gpu", "admission": "admitted", "blockers": [],
         "python": python, "wheels": shared_wheels, "installed_size_bytes": size},
    ]}


def prepare(candidate_path, notice_path, review_path, output):
    output = plain_path(output)
    require(output != REVIEW_ROOT and output.is_relative_to(REVIEW_ROOT) and output.parent.is_dir() and not output.exists(),
            "output must be a new review directory under .validation")
    review, review_digest = read_record(review_path)
    candidate, candidate_digest = read_record(candidate_path)
    index, index_digest = read_record(notice_path)
    require((review.get("candidate_sha256"), review.get("notice_index_sha256")) == (candidate_digest, index_digest),
            "candidate or notice index differs from the reviewed bytes")
    lock = materialize(candidate, review, index, plain_path(notice_path).parent)
    raw = (json.dumps(lock, indent=2, ensure_ascii=True) + "\n").encode("ascii")
    receipt = {"schema_version": 1, "scope": "review_candidate_only_not_production_admission_or_bat_acceptance",
               "lock_sha256": hashlib.sha256(raw).hexdigest(), "candidate_sha256": candidate_digest,
               "notice_index_sha256": index_digest, "review_sha256": review_digest,
               "publisher_wheel_delivery": BUNDLED_WHEEL_DELIVERY,
               "bundled_wheel_sha256": review["approved_publisher_wheel_sha256"]}
    output.mkdir()
    with (output / "dependencies.json").open("xb") as stream:
        stream.write(raw)
    with (output / "receipt.json").open("x", encoding="utf-8", newline="\n") as stream:
        stream.write(json.dumps(receipt, indent=2, ensure_ascii=True) + "\n")
    return receipt


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for flag in ("candidate", "notice-index", "review", "output"):
        parser.add_argument("--" + flag, type=Path, required=True)
    args = parser.parse_args()
    try:
        prepare(args.candidate, args.notice_index, args.review, args.output)
    except (OSError, ValueError) as error:
        parser.exit(2, f"SoVITS lock review: {error}\n")
    except (KeyError, TypeError, AttributeError):
        parser.exit(2, "SoVITS lock review: malformed metadata shape\n")
    print("Review-only lock created; no release inputs, credentials or installed environments were changed.")


if __name__ == "__main__":
    main()
