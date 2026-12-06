"""Collect byte-bound notice candidates for the pinned App Server; never execute or package it."""
from __future__ import annotations

from concurrent.futures import ThreadPoolExecutor
from functools import lru_cache
import hashlib
import io
import json
import mmap
import os
from pathlib import Path
import re
import sys
import tarfile
import tomllib
from urllib.error import HTTPError, URLError
from urllib.parse import quote, urlsplit
from urllib.request import HTTPRedirectHandler, ProxyHandler, Request, build_opener

ROOT = Path(__file__).resolve().parents[3]
sys.path.insert(0, str(ROOT))
from tools.dev.workspace_artifacts import plain
from tools.release import windows_command_sandbox_assets as sandbox
from tools.release.release_archive_io import open_asset

COMMIT = "4ca5e9756092085ab0e250a8e69598d226446a94"
LOCK_SHA = "56e04c89b25a6efa1fa6f1cf02934e92451933c8ebda57a5153207ba9ea9fb9e"
LOCK_BLOB = "d719a520b78e32c58f4ccc5581a527044a368d6f"
LOCK_URL = f"https://raw.githubusercontent.com/openai/codex/{COMMIT}/codex-rs/Cargo.lock"
CRATE_INDEX = "registry+https://github.com/rust-lang/crates.io-index"
SLUG = re.compile(r"[a-zA-Z0-9_][a-zA-Z0-9_.+-]{0,149}\Z")
REGISTRY_MARKER = re.compile(rb"(?i)registry[/\\]+src[/\\]+[0-9a-z_.-]+[/\\]+([0-9a-z_.+-]+)[/\\]")
GIT_MARKER = re.compile(rb"(?i)git[/\\]+checkouts[/\\]+([0-9a-z_.+-]+)[/\\]+([0-9a-f]{7,40})[/\\]")
NOTICE = re.compile(r"(?:licen[cs]e|licen[cs]ing|notices?|copying|copyright)(?:[_. -][\w.+-]+)*\Z", re.IGNORECASE)
EXTRA = {"libsqlite3-sys-0.39.1": "native_sqlite_candidate",
         "zstd-sys-2.0.16+zstd.1.5.7": "native_zstd_candidate",
         "symphonia-0.6.0": "conservative_mpl_source_coverage"}
MAX_ARCHIVE = 32 * 1024**2
MAX_TEXT = 1024**2
ARCHIVE_PROVENANCE = (".cargo_vcs_info.json", "Cargo.toml", "Cargo.toml.orig", "README.md", "src/lib.rs")
# Canonical names confirmed from the original repositories' GitHub API relocation IDs.
RELOCATED = {"facebook/starlark-rust": "meta/starlark-rust",  # 319383495
             "hyperium/tonic": "grpc/grpc-rust"}  # 201517171


def need(condition, reason):
    if not condition:
        raise ValueError(reason)


def sha(raw):
    return hashlib.sha256(raw).hexdigest()


def git_blob(raw):
    header = f"blob {len(raw)}\0".encode("ascii")
    return hashlib.sha1(header + raw, usedforsecurity=False).hexdigest()


class NoRedirect(HTTPRedirectHandler):
    def redirect_request(self, req, fp, code, msg, headers, newurl):
        return None


def fetch(url, limit):
    address = urlsplit(url)
    need(address.scheme == "https" and address.netloc in {"raw.githubusercontent.com", "api.github.com", "static.crates.io"},
         "unexpected_source_host")
    opener = build_opener(ProxyHandler({}), NoRedirect())
    request = Request(url, headers={"User-Agent": "YiChen-notice-audit", "Accept-Encoding": "identity"})
    with opener.open(request, timeout=12) as response:
        data = response.read(limit + 1)
        need(response.status == 200 and 0 < len(data) <= limit, "source_not_bounded")
    return data


def put(path, data):
    with path.open("xb") as stream:
        stream.write(data)


def registry_rows(packages, markers, extra):
    locked = {}
    for package in packages:
        if package.get("source") != CRATE_INDEX:
            continue
        name, version, digest = (package[key] for key in ("name", "version", "checksum"))
        slug = f"{name}-{version}"
        need(SLUG.fullmatch(name) and SLUG.fullmatch(version) and SLUG.fullmatch(slug)
             and sandbox.HEX.fullmatch(digest) and slug not in locked, "invalid_registry_lock_identity")
        locked[slug] = {"name": name, "version": version, "archive_sha256": digest, "archive": f"{slug}.crate",
                        "url": f"https://static.crates.io/crates/{name}/{slug}.crate"}
    wanted = set(markers) | set(extra)
    need(wanted <= locked.keys(), "registry_marker_missing_from_exact_lock")
    return [{**locked[slug], "selection": "exe_registry_marker" if slug in markers else extra[slug]} for slug in sorted(wanted)]


def crate_notices(raw, record, *, provenance=None):
    need(0 < len(raw) <= MAX_ARCHIVE and sha(raw) == record["archive_sha256"], "crate_digest_mismatch")
    prefix = record["archive"].removesuffix(".crate") + "/"
    with tarfile.open(fileobj=io.BytesIO(raw), mode="r:gz") as archive:
        members, expanded = {}, 0
        for member in archive:
            if member.isdir() and member.name == prefix.rstrip("/"):
                continue
            parts = member.name.split("/")
            need(member.name.startswith(prefix) and all(p not in {"", ".", ".."} for p in parts)
                 and not any(c in member.name for c in "\\:\x00\n\r\t") and len(member.name) <= 1024,
                 "unsafe_crate_member_name")
            if member.isdir():
                continue
            expanded += member.size
            need(member.isfile() and member.name not in members and not member.issparse()
                 and len(members) < 30000 and expanded <= 256 * 1024**2, "unsafe_crate_inventory")
            members[member.name] = member

        def read(name):
            file = members.get(name)
            need(file is not None and 0 < file.size <= MAX_TEXT, "missing_or_oversize_crate_text")
            stream = archive.extractfile(file)
            with stream:
                raw_text = stream.read(file.size + 1)
            need(len(raw_text) == file.size and b"\x00" not in raw_text, "invalid_crate_text")
            return raw_text

        package = tomllib.loads(read(prefix + "Cargo.toml").decode("utf-8"))["package"]
        need((package["name"], package["version"]) == (record["name"], record["version"]), "crate_identity_mismatch")
        terms = {member for member in members if NOTICE.fullmatch(member.rsplit("/", 1)[-1])
                 or "licenses" in (part.casefold() for part in member.split("/")[1:-1])}
        if declared := package.get("license-file"):
            need(isinstance(declared, str), "invalid_declared_license_file")
            terms.add(prefix + declared.removeprefix("./"))
        need(terms <= members.keys(), "missing_declared_license_file")
        texts = {path.removeprefix(prefix): read(path) for path in sorted(terms, key=lambda name: members[name].offset_data)}
        if provenance is not None:
            for name in ARCHIVE_PROVENANCE:
                if prefix + name in members:
                    provenance[name] = read(prefix + name)
    return {"declared_license": package.get("license"), "declared_license_file": package.get("license-file"),
            "repository": package.get("repository"), "archive_size_bytes": len(raw)}, texts


def git_rows(packages, markers):
    pinned = {}
    for package in packages:
        source = package.get("source", "")
        if not source.startswith("git+https://github.com/"):
            continue
        address = urlsplit(source.removeprefix("git+"))
        repository = address.path.removesuffix(".git").lstrip("/")
        need(re.fullmatch(r"[A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+", repository) and sandbox.COMMIT.fullmatch(address.fragment),
             "invalid_git_lock_identity")
        pinned.setdefault((repository, address.fragment), []).append(f"{package['name']} {package['version']}")
    rows = []
    for checkout, prefix in sorted(markers):
        basename = re.sub(r"-[a-f0-9]{16}$", "", checkout)
        matches = [pair for pair in pinned if pair[1].startswith(prefix) and pair[0].rsplit("/", 1)[-1].casefold() == basename.casefold()]
        need(len(matches) == 1, "git_marker_not_uniquely_bound")
        repo, commit = matches[0]
        rows.append({"repository": repo, "commit": commit, "checkout": checkout,
                     "lock_packages": sorted(pinned[(repo, commit)]), "selection": "exe_git_checkout_marker",
                     "url": f"https://github.com/{repo}/tree/{commit}"})
    return rows


def git_notices(record):
    repo, commit = (record[key] for key in ("repository", "commit"))
    value = json.loads(fetch(f"https://api.github.com/repos/{repo}/git/trees/{commit}", 2 * 1024**2))
    need(value.get("truncated") is False, "git_root_tree_not_complete")
    selected = [row for row in value["tree"] if row["type"] == "blob" and NOTICE.fullmatch(row["path"])]
    blobs, texts = git_texts(repo, commit, selected)
    return {"git_blobs": blobs, "notice_scope": "root_text_candidates_only"}, texts


@lru_cache(maxsize=128)
def git_text(repo, commit, path, digest, size):
    need(sandbox.COMMIT.fullmatch(digest) and 0 < size <= MAX_TEXT, "git_blob_not_bounded")
    text = fetch(f"https://raw.githubusercontent.com/{repo}/{commit}/{quote(path)}", MAX_TEXT)
    need(len(text) == size and git_blob(text) == digest, "git_notice_blob_mismatch")
    return text


def git_texts(repo, commit, selected):
    texts, blobs = {}, {}
    for row in selected:
        path = row["path"]
        need(row["type"] == "blob" and row["mode"] in {"100644", "100755"} and path not in texts
             and all(SLUG.fullmatch(part) for part in path.split("/")), "git_notice_not_ordinary")
        texts[path] = git_text(repo, commit, path, row["sha"], row["size"])
        blobs[path] = row["sha"]
    return blobs, texts


@lru_cache(maxsize=16)
def git_tree(repo, commit):
    url = f"https://api.github.com/repos/{repo}/git/trees/{commit}?recursive=1"
    value = json.loads(fetch(url, 8 * 1024**2))
    need(value.get("truncated") is False and sandbox.COMMIT.fullmatch(value["sha"]), "git_tree_not_complete")
    return value["sha"], value["tree"]


def crate_tree_notices(record, provenance):
    address = urlsplit(record["repository"] or "")
    parts = address.path.strip("/").split("/")
    need(address.scheme == "https" and address.netloc == "github.com" and not (address.fragment or address.query)
         and len(parts) >= 2 and all(SLUG.fullmatch(part) for part in parts[:2]), "crate_source_repo_not_bound")
    declared_repo = f"{parts[0]}/{parts[1].removesuffix('.git')}"
    repo = RELOCATED.get(declared_repo, declared_repo)
    need(".cargo_vcs_info.json" in provenance, "crate_release_commit_not_recorded")
    vcs = json.loads(provenance[".cargo_vcs_info.json"])
    commit, path = vcs["git"]["sha1"], vcs["path_in_vcs"]
    need(sandbox.COMMIT.fullmatch(commit) and not vcs["git"].get("dirty", False)
         and (not path or all(SLUG.fullmatch(part) for part in path.split("/"))), "crate_source_revision_not_bound")
    prefix = path + "/" if path else ""
    tree_id, tree = git_tree(repo, commit)
    manifest = [row for row in tree if row["path"] == prefix + "Cargo.toml"]
    identity = provenance["Cargo.toml.orig"]
    need(len(manifest) == 1 and manifest[0]["type"] == "blob" and manifest[0]["mode"] in {"100644", "100755"}
         and manifest[0]["size"] == len(identity) and manifest[0]["sha"] == git_blob(identity),
         "crate_original_manifest_not_at_claimed_revision")
    ancestors = {"", path}
    if path:
        parts = path.split("/")
        ancestors.update("/".join(parts[:i]) for i in range(1, len(parts)))
    selected = []
    for row in tree:
        directory, _, name = row["path"].rpartition("/")
        if row["type"] == "blob" and directory in ancestors and NOTICE.fullmatch(name):
            selected.append(row)
    blobs, texts = git_texts(repo, commit, selected)
    return {"upstream_repository": repo, "source_commit": commit, "package_path": path,
            "git_tree": tree_id, "original_manifest_git_blob": manifest[0]["sha"], "git_blobs": blobs,
            "notice_scope": "root_and_package_ancestor_candidates_only"}, texts


def identify_exe(pin):
    path = ROOT / "var" / "build-tools" / sandbox.RUNTIME_ID / sandbox.UPSTREAM_EXE
    row = pin["program_files"][0]
    need(sandbox.ordinary(path).st_size == row["size_bytes"], "wrong_pinned_exe_size")
    with open_asset(path) as handle, mmap.mmap(handle.fileno(), 0, access=mmap.ACCESS_READ) as image:
        need(len(image) == row["size_bytes"] and sha(image) == row["sha256"], "wrong_pinned_exe_digest")
        crates = {match.decode("ascii") for match in REGISTRY_MARKER.findall(image)}
        git = {(checkout.decode("ascii"), commit.decode("ascii")) for checkout, commit in GIT_MARKER.findall(image)}
    need(len(crates) == 348 and len(git) == 6, "unexpected_marker_inventory_for_pin")
    return crates, git


def failure_code(error):
    return (f"HTTP {error.code}" if isinstance(error, HTTPError) else
            str(error) if type(error) is ValueError else type(error).__name__)


SOURCE_ERRORS = (HTTPError, URLError, OSError, ValueError, KeyError, TypeError, tarfile.TarError, EOFError)


def result(record):
    raw = None
    try:
        if "archive" in record:
            raw = fetch(record["url"], MAX_ARCHIVE)
            details, texts = crate_notices(raw, record)
        else:
            details, texts = git_notices(record)
    except SOURCE_ERRORS as error:
        return {**record, "notice_status": "unresolved", "failure": failure_code(error)}, {}, None
    item = {**record, **details, "notice_status": "candidates_recovered" if texts else "no_candidate_text_in_source"}
    return item, texts, raw if raw is not None and record["name"].startswith("symphonia") else None


def parse_lock(raw_lock):
    need(sha(raw_lock) == LOCK_SHA and git_blob(raw_lock) == LOCK_BLOB, "wrong_exact_cargo_lock")
    return tomllib.loads(raw_lock.decode("utf-8"))["package"]


def store_texts(objects, known, texts):
    rows = []
    for path, data in sorted(texts.items()):
        digest = sha(data)
        name = digest + ".txt"
        if digest not in known:
            put(objects / name, data)
            known.add(digest)
        rows.append({"upstream_member": path, "size_bytes": len(data), "sha256": digest,
                     "review_text": f"{objects.name}/{name}"})
    return rows


def write_index(output, filename, report):
    put(output / filename, (json.dumps(report, ensure_ascii=True, indent=2) + "\n").encode("ascii"))


def collect(output):
    pin, _ = sandbox.load_source()
    need(pin["codex"]["commit"] == COMMIT, "wrong_audit_commit")
    raw_lock = fetch(LOCK_URL, MAX_TEXT)
    packages = parse_lock(raw_lock)
    markers, git = identify_exe(pin)
    sources = [*registry_rows(packages, markers, EXTRA), *git_rows(packages, git)]
    put(output / "Cargo.lock", raw_lock)
    objects = output / "notice-texts"
    archived = output / "symphonia-sources"
    objects.mkdir()
    archived.mkdir()
    known, components = set(), []
    with ThreadPoolExecutor(max_workers=8) as pool:
        for item, texts, raw in pool.map(result, sources):
            item["notice_candidates"] = store_texts(objects, known, texts)
            if raw is not None:
                put(archived / item["archive"], raw)
                item["retained_source"] = f"symphonia-sources/{item['archive']}"
            components.append(item)
    report = {"schema_version": 1, "kind": "exact_app_server_notice_review_inputs", "redistribution_admitted": False,
              "linked_inventory_complete": False, "codex_commit": COMMIT, "executable": pin["program_files"][0],
              "cargo_lock": {"url": LOCK_URL, "sha256": LOCK_SHA, "git_blob": LOCK_BLOB},
              "observed_registry_markers": len(markers), "observed_git_checkouts": len(git),
              "unique_notice_texts": len(known), "components": components}
    write_index(output, "component-notice-review.json", report)
    print(json.dumps({"review": str(output), "components": len(components), "unique_notice_texts": len(known),
                      "without_candidate_text": sum(row["notice_status"] == "no_candidate_text_in_source" for row in components),
                      "unresolved": sum(row["notice_status"] == "unresolved" for row in components),
                      "redistribution_admitted": False}))


def supplement_rows(index, packages, pin, only=None):
    need(index["kind"] == "exact_app_server_notice_review_inputs" and index["codex_commit"] == COMMIT
         and index["executable"] == pin["program_files"][0] and index["redistribution_admitted"] is False,
         "wrong_base_review")
    selection = {}
    for row in index["components"]:
        if row["notice_status"] == "no_candidate_text_in_source" and row["selection"] == "exe_registry_marker":
            key = f"{row['name']}-{row['version']}"
            need(key not in selection, "duplicate_base_review_component")
            selection[key] = row
    if only is not None:
        need(set(only) <= selection.keys(), "requested_crate_not_missing_from_base_review")
        selection = {key: selection[key] for key in only}
    exact = registry_rows(packages, selection.keys(), {})
    for row in exact:
        key = f"{row['name']}-{row['version']}"
        need(row == {field: selection[key][field] for field in row}, "base_review_archive_disagrees_with_exact_lock")
    return exact


def supplement_crate(record):
    provenance = {}
    try:
        raw = fetch(record["url"], MAX_ARCHIVE)
        details, candidates = crate_notices(raw, record, provenance=provenance)
        need(not candidates, "base_review_archive_now_matches_notice_candidates")
        return {**record, **details}, provenance
    except SOURCE_ERRORS as error:
        return {**record, "notice_status": "unresolved", "failure": failure_code(error)}, {}


def supplement(output, base, only):
    pin, _ = sandbox.load_source()
    plain(ROOT, base, directory=True)
    with open_asset(base / "Cargo.lock") as lock, open_asset(base / "component-notice-review.json") as index:
        packages = parse_lock(lock.read(MAX_TEXT + 1))
        raw_index = index.read(8 * MAX_TEXT + 1)
        need(len(raw_index) <= 8 * MAX_TEXT, "base_review_index_not_bounded")
        sources = supplement_rows(json.loads(raw_index), packages, pin, only)
    objects = output / "source-tree-texts"
    provenance_objects = output / "original-crate-evidence"
    objects.mkdir()
    provenance_objects.mkdir()
    known, known_provenance, reports = set(), set(), []
    with ThreadPoolExecutor(max_workers=6) as pool:
        for item, provenance in pool.map(supplement_crate, sources):
            if item.get("notice_status") != "unresolved":
                item["archive_provenance"] = store_texts(provenance_objects, known_provenance, provenance)
                try:
                    details, texts = crate_tree_notices(item, provenance)
                except SOURCE_ERRORS as error:
                    item.update(notice_status="unresolved", failure=failure_code(error))
                else:
                    item.update(details)
                    item["notice_candidates"] = store_texts(objects, known, texts)
                    item["notice_status"] = "candidates_recovered" if texts else "no_candidate_text_in_source"
            reports.append(item)
    report = {"schema_version": 1, "kind": "exact_app_server_crate_tree_notice_supplement",
              "redistribution_admitted": False, "linked_inventory_complete": False,
              "codex_commit": COMMIT, "executable": pin["program_files"][0], "cargo_lock_sha256": LOCK_SHA,
              "base_run": base.parents[1].name, "base_review_sha256": sha(raw_index),
              "selected_crate_identities": only, "components": reports}
    write_index(output, "source-tree-review.json", report)
    print(json.dumps({"review": str(output), "components": len(reports), "unique_notice_texts": len(known),
                      "without_candidate_text": sum(row["notice_status"] == "no_candidate_text_in_source" for row in reports),
                      "unresolved": sum(row["notice_status"] == "unresolved" for row in reports),
                      "redistribution_admitted": False}))


def main():
    args = sys.argv[1:]
    all_sources = args == ["--fetch-public-sources"]
    follow_up = len(args) >= 2 and args[0] == "--supplement-public-source-trees" and re.fullmatch(r"[0-9a-f]{32}", args[1])
    need(all_sources or follow_up, "explicit_public_read_required")
    only = args[2:] or None
    need(only is None or len(only) == len(set(only)) and all(SLUG.fullmatch(item) for item in only), "invalid_requested_crate_identities")
    evidence = Path(os.environ.get("YICHEN_ARTIFACT_EVIDENCE", ""))
    need(evidence.name == "evidence" and evidence.parent.parent == ROOT / ".tmp" / "managed-runs"
         and re.fullmatch(r"[0-9a-f]{32}", evidence.parent.name), "managed_evidence_directory_required")
    plain(ROOT, evidence, directory=True)
    output = evidence / ("codex-app-server-notice-review" if all_sources else "codex-app-server-source-tree-review")
    output.mkdir()
    if all_sources:
        collect(output)
    else:
        base = evidence.parent.parent / args[1] / "evidence" / "codex-app-server-notice-review"
        supplement(output, base, only)


if __name__ == "__main__":
    main()
