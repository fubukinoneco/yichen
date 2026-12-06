"""Collect inert, exact upstream sources for the Windows media review. Never publish or install."""
from __future__ import annotations

import argparse
from collections import Counter
import hashlib
import json
from pathlib import Path
import re
import tarfile
from urllib.request import Request, urlopen

from release_source_inputs import ROOT, plain, write_new_json

GIT_INPUTS = {
    "ffmpeg": ("FFmpeg/FFmpeg", "f80a436ffd922aebb6d64824b301884da2cc1ee4", "8a8a57a86ccb0fd60602210b0547af2803c696ba"),
    "windows-build-recipes": ("yt-dlp/FFmpeg-Builds", "58084b7cf4984303a34b610ba3ad8f04059d5d89", "5c5ef1aab029cb42727992c9e76cd61227ee4605"),
}
YTDLP = ("https://github.com/yt-dlp/yt-dlp/releases/download/2026.10.26/yt-dlp.tar.gz",
         "21f942d258d25cc4e60b4982a25c423460f0bebb835f38e6dfd1fcb140087f95")


def require(ok, message):
    if not ok:
        raise ValueError(message)


def download(url, output, limit):
    digest = hashlib.sha256()
    count = 0
    with urlopen(Request(url, headers={"User-Agent": "YiChen-source-review"}), timeout=60) as response, output.open("xb") as sink:
        require(response.status == 200, "upstream archive unavailable")
        while chunk := response.read(256 * 1024):
            count += len(chunk)
            require(count <= limit, "archive exceeds review limit")
            sink.write(chunk)
            digest.update(chunk)
    require(count > 0, "empty source archive")
    return {"url": url, "file": output.name, "size_bytes": count, "sha256": digest.hexdigest()}


def verify_git_tar(path, expected, prefix):
    # No external program or archive member is executed or extracted.
    seen, expanded, modes = set(), 0, Counter()
    with tarfile.open(path, "r|gz") as archive:
        for entry in archive:
            if entry.isdir():
                continue
            require(entry.name.startswith(prefix + "/"), "bad archive root")
            name = entry.name[len(prefix) + 1:]
            require(name not in seen and name in expected and (entry.isfile() or entry.issym()), "unexpected member")
            node = expected[name]
            require(node["type"] == "blob" and node["mode"] == (
                "120000" if entry.issym() else "100755" if entry.mode & 0o111 else "100644"), "member type differs")
            size = len(entry.linkname.encode()) if entry.issym() else entry.size
            expanded += size
            require(0 <= size <= 64 * 1024**2 and expanded <= 512 * 1024**2 and size == node["size"], "member size differs")
            checksum = hashlib.sha1(f"blob {size}\0".encode(), usedforsecurity=False)
            if entry.issym():
                checksum.update(entry.linkname.encode())
            else:
                with archive.extractfile(entry) as member:
                    while chunk := member.read(256 * 1024):
                        checksum.update(chunk)
            require(checksum.hexdigest() == node["sha"], f"Git object differs: {name}")
            seen.add(name)
            modes[node["mode"]] += 1
    require(seen == set(expected), "source archive is not the complete pinned Git tree")
    return dict(files=len(seen), expanded_bytes=expanded, modes=dict(modes))


def tree_blobs(index, root_sha):
    require(index["truncated"] is False, "truncated Git tree")
    directories, blobs, entries, seen = {"": root_sha}, {}, {}, set()
    for node in index["tree"]:
        name = node["path"]
        require(name not in seen and all(part not in ("", ".", "..") for part in name.split("/")), "invalid Git path")
        seen.add(name)
        parent, _, leaf = name.rpartition("/")
        tree = node["type"] == "tree"
        require((tree and node["mode"] == "040000") or (node["type"] == "blob"
                and node["mode"] in {"100644", "100755", "120000"}), "unexpected mode or submodule")
        key = leaf.encode() + (b"/" if tree else b"")
        raw = node["mode"].lstrip("0").encode() + b" " + leaf.encode() + b"\x00" + bytes.fromhex(node["sha"])
        entries.setdefault(parent, []).append((key, raw))
        if tree:
            directories[name] = node["sha"]
        else:
            blobs[name] = node
    require(entries.keys() <= directories.keys(), "unbound tree parent")
    for name, sha in directories.items():
        body = b"".join(data for _, data in sorted(entries.get(name, [])))
        actual = hashlib.sha1(f"tree {len(body)}\0".encode() + body, usedforsecurity=False).hexdigest()
        require(actual == sha, "Git directory differs from pinned tree")
    return blobs


def collect(root, verify_existing=False):
    root = plain(root.absolute())
    require(root.parent == ROOT / ".validation", "project evidence directory required")
    if not verify_existing:
        root.mkdir()
    prior = json.loads(plain(root / "sources.json").read_bytes())["sources"] if verify_existing else {}
    report = {"kind": "windows_media_source_evidence", "complete_corresponding_source_proven": False,
              "eligible_for_distribution": False, "sources": {}}
    for name, (repo, commit, tree) in GIT_INPUTS.items():
        api = f"https://api.github.com/repos/{repo}/git/trees/{tree}?recursive=1"
        index_path = plain(root / f"{name}-tree.json")
        if not verify_existing:
            download(api, index_path, 16 * 1024**2)
        index = json.loads(index_path.read_bytes())
        blobs = tree_blobs(index, tree)
        source = plain(root / f"{name}-{commit}.tar.gz")
        url = f"https://codeload.github.com/{repo}/tar.gz/{commit}"
        row = existing(source, url, prior[name]["sha256"]) if verify_existing else download(url, source, 64 * 1024**2)
        row.update(commit=commit, tree=tree, **verify_git_tar(source, blobs, f"{repo.split('/')[-1]}-{commit}"))
        report["sources"][name] = row
    source = plain(root / "yt-dlp-2026.10.26.tar.gz")
    row = existing(source, *YTDLP) if verify_existing else download(YTDLP[0], source, 32 * 1024**2)
    require(row["sha256"] == YTDLP[1], "yt-dlp published source digest differs")
    report["sources"]["yt-dlp"] = row
    write_new_json(root / ("verified-tree.json" if verify_existing else "sources.json"), report)


def existing(path, url, sha):
    with path.open("rb") as stream:
        digest = hashlib.file_digest(stream, "sha256").hexdigest()
    require(digest == sha, "cached archive changed")
    return {"url": url, "file": path.name, "size_bytes": path.stat().st_size, "sha256": digest}


def recipe_map(evidence, runtime):
    evidence = plain(evidence.absolute())
    require(evidence.parent == ROOT / ".validation", "project evidence directory required")
    recipe = GIT_INPUTS["windows-build-recipes"]
    source = plain(evidence / f"windows-build-recipes-{recipe[1]}.tar.gz")
    expected = tree_blobs(json.loads(plain(evidence / "windows-build-recipes-tree.json").read_bytes()), recipe[2])
    pin = json.loads((ROOT / "runtime/media/manifest.json").read_bytes())["files"]["avutil-61.dll"]
    library = plain(runtime.absolute() / "avutil-61.dll")
    require(library.is_file() and library.stat().st_size <= 32 * 1024**2, "not the pinned runtime")
    raw = library.read_bytes()
    require(hashlib.sha256(raw).hexdigest() == pin, "not the pinned runtime")
    config = re.findall(rb"--prefix=/ffbuild/prefix [^\x00]{1,16384}\x00", raw)
    require(len(config) == 1, "expected one compiled configure string")
    text = config[0][:-1].decode("ascii")
    enabled = set(re.findall(r"(?:^| )(--enable-[A-Za-z0-9_-]+)(?= |$)", text))
    require({"--enable-shared", "--enable-libx264", "--enable-gpl"} <= enabled, "not the reviewed build variant")
    rows, mapped = [], set()
    for_name = re.compile(r'^SCRIPT_(REPO|COMMIT)="([^"$\n]+)"\s*$', re.MULTILINE)
    with tarfile.open(source, "r|gz") as archive:
        for member in archive:
            _, _, name = member.name.partition("/")
            if not (member.isfile() and name.startswith("scripts.d/") and name.endswith(".sh")):
                continue
            require(member.size <= 1024**2 and member.size == expected[name]["size"], "recipe size differs")
            with archive.extractfile(member) as entry:
                raw = entry.read(member.size + 1)
            require(hashlib.sha1(f"blob {len(raw)}\0".encode() + raw, usedforsecurity=False).hexdigest()
                    == expected[name]["sha"], "recipe differs from pinned tree")
            code = raw.decode("utf-8")
            flags = sorted(enabled.intersection(re.findall(r"--enable-[a-zA-Z0-9_-]+", code)))
            if flags:
                variables = dict(for_name.findall(code))
                commit = variables.get("COMMIT", "")
                rows.append({"path": name, "git_blob": expected[name]["sha"], "compiled_flags": flags,
                             "literal_repo": variables.get("REPO"), "literal_commit": commit if re.fullmatch("[a-f0-9]{40}", commit) else None})
                mapped.update(flags)
    report = {"kind": "windows_media_recipe_candidates", "runtime_sha256": pin, "configuration": text,
              "static_text_matches_only": True, "corresponding_source_complete": False, "recipes": rows,
              "enabled_flags_without_literal_recipe_match": sorted(enabled - mapped)}
    write_new_json(evidence / "compiled-options-and-recipes.json", report)
    print(f"{len(enabled)} enabled flags, {len(mapped)} with literal recipe matches across {len(rows)} scripts")


def codec_sources(root):
    """Collect source archives from exact commits, including mirrors only at the same object."""
    root = plain(root.absolute())
    require(root.parent == ROOT / ".validation", "project evidence directory required")
    recipes = json.loads(plain(root / "compiled-options-and-recipes.json").read_bytes())["recipes"]
    # Start with explicitly compiled codecs, subtitle rendering and compression.
    selected = {"50-x264.sh": "mirror/x264", "50-x265.sh": "Multicorewareinc/x265",
                "50-libvpx.sh": "webmproject/libvpx", "50-svtav1.sh": "AOMediaCodec/SVT-AV1",
                "50-libass.sh": "libass/libass", "20-zlib.sh": "madler/zlib"}
    rows = [v for v in recipes if v["path"].split("/")[-1] in selected]
    require(len(rows) == len(selected), "missing compiler-to-recipe binding")
    directory = root / "codec-source-archives"
    directory.mkdir()
    results = []
    for row in rows:
        repo, commit = row["literal_repo"], row["literal_commit"]
        require(re.fullmatch(r"https://(?:github\.com|code\.videolan\.org|gitlab\.com|chromium\.googlesource\.com)/[A-Za-z0-9._/-]+", repo)
                and re.fullmatch("[0-9a-f]{40}", commit), "invalid source identity")
        name = Path(row["path"]).stem
        result = {"recipe": row["path"], "git_blob": row["git_blob"], "url": repo, "commit": commit}
        results.append(result)
        mirror = selected[Path(row["path"]).name]
        try:
            api = f"https://api.github.com/repos/{mirror}/git"
            info_path, tree_path = directory / (name + "-commit.json"), directory / (name + "-tree.json")
            download(f"{api}/commits/{commit}", info_path, 1024**2)
            info = json.loads(info_path.read_bytes())
            tree_sha = info["tree"]["sha"]
            require(info["sha"] == commit and re.fullmatch("[0-9a-f]{40}", tree_sha), "unexpected commit metadata")
            download(f"{api}/trees/{tree_sha}?recursive=1", tree_path, 12 * 1024**2)
            blobs = tree_blobs(json.loads(tree_path.read_bytes()), tree_sha)
            archive = directory / (name + ".tar.gz")
            target = download(f"https://codeload.github.com/{mirror}/tar.gz/{commit}", archive, 100 * 1024**2)
            checked = verify_git_tar(archive, blobs, mirror.split("/")[-1] + "-" + commit)
            result.update(status="exact_tree_and_archive_verified", tree=tree_sha, archive=target, verified=checked)
        except (OSError, ValueError, KeyError, tarfile.TarError) as error:
            result.update(status="not_verified", reason=str(error)[:256])
    write_new_json(directory / "collection.json", {"recipes": results, "binaries_executed": False,
                   "transitive_sources_complete": False, "publication_authorized": False})
    print([(row["recipe"], row["status"]) for row in results])


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--evidence", required=True, type=Path)
    mode = parser.add_mutually_exclusive_group()
    mode.add_argument("--verify-existing", action="store_true")
    mode.add_argument("--collect-codec-sources", action="store_true")
    mode.add_argument("--map-installed-recipes", type=Path, metavar="MEDIA_DIRECTORY",
                      help="Read the pinned local DLL and source recipes; do not execute either")
    options = parser.parse_args()
    if options.collect_codec_sources:
        codec_sources(options.evidence)
    elif options.map_installed_recipes:
        recipe_map(options.evidence, options.map_installed_recipes)
    else:
        collect(options.evidence, options.verify_existing)
