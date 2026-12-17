"""Read the sealed yt-dlp EXE and collect inert 0.2.1 source-review evidence."""
from __future__ import annotations

import argparse
import base64
from collections import Counter
from concurrent.futures import ThreadPoolExecutor
import hashlib
from importlib import import_module
import json
from pathlib import Path, PurePosixPath
import re
import tarfile
from urllib.error import URLError
from urllib.parse import urlsplit
import zipfile

import pefile
from PyInstaller.archive.readers import CArchiveReader

from release_source_inputs import ROOT, plain, write_new_json


media = import_module("collect-windows-media-sources")
COMMIT = "f264a6cbd1f630894da0f368df00f8aae50140e0"
TREE = "a1ef96e2177662e87481dd4f940b5d765ee4d247"
EXE = ROOT / "artifacts/tool-dependencies/media-20261103/yt-dlp.exe"
EXE_SHA = "f5389d3698ecde4ef06f4e6b1ce0294fe9ac1396228c8990b8d3416d6d177a7d"
PYTHON = "https://www.python.org/ftp/python/3.14.10/"
PYTHON_XZ_SHA = "de414a57119abef52784d8993e341d53aed635fc2b05c2607d9f98a2c5b72032"
PYTHON_ZIP_SHA = "90905e64a840557d8c1bc4f5b74db3d7ee85e3ffb217611cac1c7813acea4159"
PYTHON_INSTALL_ZIP_SHA = "cc28026a650970cc1570bb127312f1f9634eb67abfe157ae6ca1acbbc627d091"
LOCKS = ("pip.txt", "win-x64-pyinstaller.txt", "curl-cffi.txt")
MODULES = {
    "brotli": "brotli", "certifi": "certifi", "cffi": "cffi",
    "charset-normalizer": "charset_normalizer", "curl-cffi": "curl_cffi",
    "idna": "idna", "mutagen": "mutagen", "pycparser": "pycparser",
    "pycryptodomex": "Cryptodome", "requests": "requests", "urllib3": "urllib3",
    "websockets": "websockets", "yt-dlp-ejs": "yt_dlp_ejs",
}
GIT_INPUTS = {
    "yt-dlp": ("yt-dlp/yt-dlp", COMMIT, TREE),
    "pyinstaller-source": ("pyinstaller/pyinstaller", "70fc17210920bce17f4ab09bbf8104b0dbd45338", None),
    "pyinstaller-build-recipes": ("yt-dlp/Pyinstaller-Builds", "5eb86b862d61adc3df0f44e6e0b815b7d74fa3f5", None),
}
NATIVE_GIT_INPUTS = {
    "curl-cffi-source": ("lexiforest/curl_cffi", "ae03f3702678b76a2500746e1a5a7ccd1d7f6302", None),
    "curl-impersonate-source": ("lexiforest/curl-impersonate", "98de20ee6b6ca6f755d59bc502f819079a3c94ac", None),
    "curl-upstream-source": ("curl/curl", "3163ec065643ba20709f190111f42c3e1fe95273", None),
}
CURL_GIT_CRLF_EXPORTS = ("projects/Windows/generate.bat", "projects/Windows/tmpl/curl-all.sln",
                         "projects/Windows/tmpl/curl.sln", "projects/Windows/tmpl/libcurl.sln")
ARCHIVE_LIMIT = 64 * 1024**2


def sha(data):
    return hashlib.sha256(data).hexdigest()


def file_sha(path):
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def fetch(root, filename, url, expected=None, limit=ARCHIVE_LIMIT):
    media.require(re.fullmatch(r"[a-zA-Z0-9_.+-]+", filename) is not None, "unsafe evidence filename")
    media.require(urlsplit(url).scheme == "https", "HTTPS source required")
    path = plain(root / filename)
    if path.is_file():
        row = {"url": url, "file": path.name, "size_bytes": path.stat().st_size, "sha256": file_sha(path)}
    else:
        partial = plain(path.with_name(path.name + ".part"))
        media.require(not partial.exists(), f"unfinished source download exists: {filename}")
        try:
            row = media.download(url, partial, limit)
            media.require(expected is None or row["sha256"] == expected, f"upstream digest mismatch: {filename}")
            partial.rename(path)
            row["file"] = path.name
        finally:
            partial.unlink(missing_ok=True)
    media.require(0 < row["size_bytes"] <= limit, f"bad source size: {filename}")
    media.require(expected is None or row["sha256"] == expected, f"stored digest mismatch: {filename}")
    return row


def git_source(root, label, repo, commit, tree):
    api = f"https://api.github.com/repos/{repo}/git"
    meta = {}
    if tree is None:
        meta["commit_record"] = fetch(root, f"{label}-commit.json", f"{api}/commits/{commit}", limit=1024**2)
        record = json.loads((root / meta["commit_record"]["file"]).read_bytes())
        media.require(record["sha"] == commit, f"wrong source commit: {repo}")
        tree = record["tree"]["sha"]
    idx = fetch(root, f"{label}-git-tree.json", f"{api}/trees/{tree}?recursive=1", limit=16 * 1024**2)
    index = json.loads((root / idx["file"]).read_bytes())
    blobs = media.tree_blobs(index, tree)
    archive = fetch(root, f"{label}-{commit}.tar.gz", f"https://codeload.github.com/{repo}/tar.gz/{commit}")
    path, prefix = root / archive["file"], f"{repo.split('/')[-1]}-{commit}"
    if label == "curl-upstream-source":
        meta["git_declared_crlf_exports"] = []
        # Git export eol=crlf is non-identical to the LF blobs for these four paths.
        for name in CURL_GIT_CRLF_EXPORTS:
            raw = tar_member(path, f"{prefix}/{name}")
            lf = raw.replace(b"\r\n", b"\n")
            node = blobs[name]
            media.require(len(lf) == node["size"] and git_blob_sha(lf) == node["sha"]
                          and raw == lf.replace(b"\n", b"\r\n"), f"unexpected curl Git export: {name}")
            if raw != lf:
                meta["git_declared_crlf_exports"].append({"path": name, "git_blob": node["sha"], "export_sha256": sha(raw)})
                blobs[name] = {**node, "sha": git_blob_sha(raw), "size": len(raw)}
    coverage = media.verify_git_tar(path, blobs, prefix)
    return {"commit": commit, "tree": tree, "archive": archive, "git_index": idx, **coverage, **meta}


def git_blob_sha(raw):
    return hashlib.sha1(f"blob {len(raw)}\0".encode() + raw, usedforsecurity=False).hexdigest()


def tar_member(archive, name):
    with tarfile.open(archive) as bundle:
        entry = bundle.getmember(name)
        media.require(entry.isfile() and entry.size <= 2 * 1024**2, f"invalid review member: {name}")
        return bundle.extractfile(entry).read()


def parse_locks(root, ytdlp):
    pins, files = {}, {}
    archive = root / ytdlp["archive"]["file"]
    for lock in LOCKS:
        raw = tar_member(archive, f"yt-dlp-{COMMIT}/bundle/requirements/{lock}")
        files[lock] = sha(raw)
        for line in re.sub(r"\\\r?\n", " ", raw.decode("utf-8")).splitlines():
            if not line.strip() or line.lstrip().startswith("#"):
                continue
            match = re.match(r"^([a-zA-Z0-9_.-]+)(?:==([^\s;]+)|\s+@\s+(https://[^\s;]+))", line)
            media.require(match is not None, f"unexpected lock syntax: {line[:100]}")
            name, version, url = match.groups()
            hashes = sorted(set(re.findall(r"--hash=sha256:([0-9a-f]{64})(?![0-9a-f])", line)))
            key = re.sub(r"[-_.]+", "-", name.lower())
            media.require(hashes and key not in pins, f"incomplete or duplicate lock: {key}")
            marker = line.split("--hash=", 1)[0].partition(";")[2].strip()
            pins[key] = {"lock": lock, "version": version, "url": url, "markers": marker, "hashes": hashes}
    return pins, files


def pe_details(data):
    pe = pefile.PE(data=data, fast_load=True)
    dirs = ("IMPORT", "DELAY_IMPORT", "RESOURCE")
    pe.parse_data_directories(directories=[pefile.DIRECTORY_ENTRY[f"IMAGE_DIRECTORY_ENTRY_{d}"] for d in dirs])
    strings = {}
    fields = {"ProductName", "ProductVersion", "FileVersion", "OriginalFilename", "FileDescription", "CompanyName"}
    for entries in getattr(pe, "FileInfo", ()):
        for entry in entries:
            for table in getattr(entry, "StringTable", ()):
                strings.update({key.decode(): val.decode(errors="replace") for key, val in table.entries.items()
                                if key.decode(errors="replace") in fields})
    imports = sorted({entry.dll.decode(errors="replace").lower() for directory in dirs[:2]
                      for entry in getattr(pe, f"DIRECTORY_ENTRY_{directory}", ())})
    code = {sec.Name.rstrip(b"\0").decode(errors="replace"): sha(sec.get_data())
            for sec in pe.sections if sec.Characteristics & 0x20}
    return {"machine": f"0x{pe.FILE_HEADER.Machine:04x}", "imports": imports,
            "resources": strings, "code_section_sha256": code}


def inventory():
    exe = plain(EXE)
    data = exe.read_bytes()
    media.require(len(data) == 23575744 and sha(data) == EXE_SHA, "wrong sealed yt-dlp EXE")
    archive = CArchiveReader(str(exe))
    pyz = archive.open_embedded_archive("PYZ.pyz")
    files, raw_notices = {}, {}
    for member in archive.toc:
        name = member.replace("\\", "/")
        raw = archive.extract(member)
        row = {"size_bytes": len(raw), "sha256": sha(raw), "carchive_type": archive.toc[member][-1]}
        if name.lower().endswith((".dll", ".pyd")):
            row["pe"] = pe_details(raw)
            if name.startswith("curl_cffi.libs/"):
                row["ascii_version_markers"] = sorted({value.decode() for value in re.findall(
                    rb"(?i)(?:curl(?:-impersonate)?|BoringSSL|OpenSSL|nghttp2|nghttp3|ngtcp2|zlib|brotli|zstd|libssh2)[ /-][0-9][0-9.a-z_-]{1,36}", raw)})
        if name == "THIRD_PARTY_LICENSES.txt" or ".dist-info/licenses/" in name:
            raw_notices[name] = raw
        media.require(name not in files, f"duplicate CArchive member: {name}")
        files[name] = row
    media.require(len(files) == 153 and "THIRD_PARTY_LICENSES.txt" in raw_notices, "unexpected archive shape")
    roots = dict(sorted(Counter(name.partition(".")[0] for name in pyz.toc).items()))
    return {"file": str(EXE.relative_to(ROOT)).replace("\\", "/"), "sha256": EXE_SHA, "size_bytes": len(data),
            "outer_pe": pe_details(data), "carchive": files, "pyz_modules": sorted(pyz.toc), "pyz_roots": roots}, raw_notices


def source_notices(archive, known=()):
    result = {}
    for entry in archive:
        path = PurePosixPath(entry.name)
        if (entry.isfile() and 0 < entry.size <= 1024**2
                and (entry.name in known or (len(path.parts) == 2 and re.match(
                    r"(?i)(?:license|licence|copying|copyright|notice|unlicense)(?:[._-].*)?$", path.name)))):
            result[entry.name] = archive.extractfile(entry).read()
    return result


def package(root, name, pin, carchive):
    version = pin["version"]
    base = f"https://pypi.org/pypi/{name}/{version}/json"
    meta = fetch(root, f"{name}-{version}.pypi.json", base, limit=4 * 1024**2)
    release = json.loads((root / meta["file"]).read_bytes())
    media.require(release["info"]["version"] == version, f"PyPI version differs: {name}")
    row = {"version": version, "registry_metadata": meta, "project_urls": release["info"].get("project_urls"),
           "license_expression": release["info"].get("license_expression"), "artifacts": []}
    notices = {}
    sdists = [item for item in release["urls"] if item["packagetype"] == "sdist"]
    wheels = [item for item in release["urls"] if item["packagetype"] == "bdist_wheel"
              and item["digests"]["sha256"] in pin["hashes"] and (item["filename"].endswith("-none-any.whl")
              or re.search(r"-(?:cp314-[^-]+|cp3(?:\d{1,2})-abi3)-win_amd64\.whl$", item["filename"]))]
    media.require(len(sdists) <= 1 and len(wheels) <= 4, f"ambiguous published artifact: {name}")
    if not sdists:
        row["sdist_gap"] = "The selected PyPI release has no sdist."
    if not wheels:
        row["wheel_gap"] = "No Windows CPython 3.14 x64 or universal wheel matched the lock."
    for item in sdists + wheels:
        digest = item["digests"]["sha256"]
        media.require(urlsplit(item["url"]).hostname == "files.pythonhosted.org", "unexpected PyPI file host")
        artifact = fetch(root, item["filename"], item["url"], digest)
        artifact.update(kind=item["packagetype"], listed_in_lock=digest in pin["hashes"])
        path = root / artifact["file"]
        if item in sdists and tarfile.is_tarfile(path):
            with tarfile.open(path) as bundle:
                for entry, raw in source_notices(bundle).items():
                    notices[(path.name, entry)] = raw
        elif item in wheels:
            with zipfile.ZipFile(path) as wheel:
                artifact["identical_exe_members"] = match_zip(wheel, carchive)
                for entry in wheel.namelist():
                    if ".dist-info/licenses/" in entry and 0 < wheel.getinfo(entry).file_size < 1024**2:
                        notices[(path.name, entry)] = wheel.read(entry)
        row["artifacts"].append(artifact)
    return row, notices


def match_zip(carrier, carchive):
    return sorted(entry.filename for entry in carrier.infolist() if entry.filename in carchive
                  and entry.file_size == carchive[entry.filename]["size_bytes"]
                  and sha(carrier.read(entry)) == carchive[entry.filename]["sha256"])


def python_sources(root, carchive):
    src = fetch(root, "Python-3.14.10.tar.xz", PYTHON + "Python-3.14.10.tar.xz", PYTHON_XZ_SHA)
    zipname = "python-3.14.10-embed-amd64.zip"
    carrier = fetch(root, zipname, PYTHON + zipname, PYTHON_ZIP_SHA)
    sbom = fetch(root, zipname + ".spdx.json", PYTHON + zipname + ".spdx.json", limit=1024**2)
    sbom_data = json.loads((root / sbom["file"]).read_bytes())
    packages = sbom_data["packages"]
    media.require(any(p.get("packageFileName") == zipname and any(
        h["algorithm"] == "SHA256" and h["checksumValue"] == PYTHON_ZIP_SHA for h in p["checksums"]
    ) for p in packages), "CPython SPDX document does not describe the pinned Windows carrier")
    with zipfile.ZipFile(root / zipname) as bundle:
        carrier["identical_exe_members"] = match_zip(bundle, carchive)
        carrier["nonidentical_exe_members"] = sorted((set(bundle.namelist()) & carchive.keys())
                                                     - set(carrier["identical_exe_members"]))
        notices = {(zipname, "LICENSE.txt"): bundle.read("LICENSE.txt")}
    with tarfile.open(root / src["file"]) as bundle:
        for entry, raw in source_notices(bundle).items():
            notices[(src["file"], entry)] = raw
    return {"upstream_release": "https://www.python.org/downloads/release/python-31410/",
            "source": src, "reference_windows_zip": carrier, "upstream_sbom": sbom}, notices


def pyinstaller_wheel(root, pin, exe):
    media.require(len(pin["hashes"]) == 1 and pin["url"], "custom PyInstaller lock is ambiguous")
    path = PurePosixPath(urlsplit(pin["url"]).path).name
    row = fetch(root, path, pin["url"], pin["hashes"][0])
    notices, sections = {}, {}
    with zipfile.ZipFile(root / path) as wheel:
        row["identical_exe_members"] = match_zip(wheel, exe["carchive"])
        for entry in wheel.namelist():
            if re.search(r"/(?:run|runw|run_d|runw_d)\.exe$", entry):
                blob = wheel.read(entry)
                code = pe_details(blob)["code_section_sha256"]
                sections[entry] = {"sha256": sha(blob), "code_section_sha256": code, "same_code_sections_as_exe":
                                   bool(code) and code == exe["outer_pe"]["code_section_sha256"]}
            if ".dist-info/licenses/" in entry or PurePosixPath(entry).name == "COPYING.txt":
                notices[(path, entry)] = wheel.read(entry)
    row["bootloader_comparison"] = sections
    return row, notices


def collect(root):
    exe, embedded = inventory()
    git = {"yt-dlp": git_source(root, "yt-dlp", *GIT_INPUTS["yt-dlp"])}
    pins, locks = parse_locks(root, git["yt-dlp"])
    sources, gaps, raw = {}, {}, {("sealed yt-dlp.exe", name): data for name, data in embedded.items()}
    ytdlp_source = git["yt-dlp"]["archive"]["file"]
    ytdlp_copy = tar_member(root / ytdlp_source, f"yt-dlp-{COMMIT}/LICENSE")
    raw[(ytdlp_source, f"yt-dlp-{COMMIT}/LICENSE")] = ytdlp_copy
    notice_dir = ROOT / "runtime/media/notices"
    notice_comparison = {
        "project_license_equals_fixed_git_source": plain(notice_dir / "yt-dlp-LICENSE").read_bytes() == ytdlp_copy,
        "windows_aggregate_equals_embedded": plain(notice_dir / "yt-dlp-THIRD_PARTY_LICENSES.txt").read_bytes()
        == embedded["THIRD_PARTY_LICENSES.txt"],
    }
    with ThreadPoolExecutor(max_workers=6) as pool:
        jobs = {name: pool.submit(package, root, name, pins[name], exe["carchive"]) for name in MODULES
                if exe["pyz_roots"][MODULES[name]]}
        jobs.update(cpython=pool.submit(python_sources, root, exe["carchive"]),
                    **{"pyinstaller-custom-wheel": pool.submit(pyinstaller_wheel, root, pins["pyinstaller"], exe)})
        git_jobs = {name: pool.submit(git_source, root, name, *GIT_INPUTS[name])
                    for name in ("pyinstaller-source", "pyinstaller-build-recipes")}
        for name, job in jobs.items():
            try:
                sources[name], notices = job.result()
                raw.update(notices)
            except (URLError, TimeoutError) as exc:
                gaps[name] = str(exc)
        for name, job in git_jobs.items():
            try:
                git[name] = job.result()
            except (URLError, TimeoutError) as exc:
                gaps[name] = str(exc)
    if "pyinstaller-source" in git:
        item = git["pyinstaller-source"]
        path, member = item["archive"]["file"], f"pyinstaller-{item['commit']}/COPYING.txt"
        raw[(path, member)] = tar_member(root / path, member)
    notice_root = plain(root / "original-notices")
    notice_root.mkdir()
    notices = []
    for i, ((carrier, member), content) in enumerate(sorted(raw.items()), 1):
        output = f"{i:03d}.txt"
        with (notice_root / output).open("xb") as sink:
            sink.write(content)
        notices.append({"carrier": carrier, "member": member, "file": f"original-notices/{output}",
                        "sha256": sha(content), "size_bytes": len(content)})
    return {"kind": "sealed_ytdlp_source_evidence", "exe": exe, "git_sources": git, "locks_sha256": locks,
            "lock_pins": pins, "sources": sources, "network_gaps": gaps, "original_notices": notices,
            "local_notice_comparison": notice_comparison, "redistribution_authorized": False}


def selected_externals(root, prior):
    cpython = prior["sources"]["cpython"]
    sbom_file = root / cpython["upstream_sbom"]["file"]
    media.require(file_sha(sbom_file) == cpython["upstream_sbom"]["sha256"], "stored CPython SBOM changed")
    selected = {
        ("bzip2", "1.0.8"), ("expat", "2.9.0"), ("hacl-star", "8ba599b2f6c9701b3dc961db895b0856a2210f76"),
        ("libffi", "3.4.4"), ("mpdecimal", "4.0.0"), ("openssl", "3.5.9"),
        ("sqlite", "3.50.4.0"), ("xz", "5.2.5"), ("zlib-ng", "2.2.4"), ("zstd", "1.5.7"),
    }
    result = {}
    for row in json.loads(sbom_file.read_bytes())["packages"]:
        if (row["name"], row.get("versionInfo")) not in selected:
            continue
        url = row["downloadLocation"]
        media.require(urlsplit(url).hostname == "github.com", "unexpected CPython dependency source")
        digest, = [h["checksumValue"] for h in row["checksums"] if h["algorithm"] == "SHA256"]
        result[row["name"]] = (f"cpython-{row['name']}-{PurePosixPath(urlsplit(url).path).name}", url, digest)
    media.require(len(result) == len(selected), "selected CPython source pins not found")
    return result


def ejs_js_sources(root, out, prior):
    sdist, = [row for row in prior["sources"]["yt-dlp-ejs"]["artifacts"] if row["kind"] == "sdist"]
    source = root / sdist["file"]
    media.require(sdist["listed_in_lock"] and file_sha(source) == sdist["sha256"], "stored EJS source changed")
    lock = json.loads(tar_member(source, "yt_dlp_ejs-0.8.0/package-lock.json"))
    result = {}
    for name in ("astring", "meriyah"):
        pkg = lock["packages"][f"node_modules/{name}"]
        v = pkg["version"]
        filename = f"{name}-{v}.tgz"
        media.require(pkg["resolved"] == f"https://registry.npmjs.org/{name}/-/{filename}",
                      f"unexpected EJS npm source: {name}")
        row = fetch(out, filename, pkg["resolved"], limit=4 * 1024**2)
        raw = (out / filename).read_bytes()
        integrity = "sha512-" + base64.b64encode(hashlib.sha512(raw).digest()).decode("ascii")
        media.require(integrity == pkg["integrity"], f"npm lock integrity mismatch: {name}")
        with tarfile.open(out / filename) as archive:
            row["license_members"] = {member: sha(blob) for member, blob in source_notices(archive).items()}
        row.update(version=v, lock_integrity=integrity)
        result[name] = row
    return result


def compare_sqlite(root, prior, sqlite_source):
    carrier = prior["sources"]["cpython"]["reference_windows_zip"]
    path = root / carrier["file"]
    media.require(file_sha(path) == PYTHON_ZIP_SHA, "stored CPython Windows carrier changed")
    with zipfile.ZipFile(path) as bundle:
        raw = bundle.read("sqlite3.dll")
    sealed = prior["exe"]["carchive"]["sqlite3.dll"]
    reference = pe_details(raw)
    # This constant identifies the upstream SQLite snapshot, not its compile options.
    pattern = rb"20\d\d-\d\d-\d\d \d\d:\d\d:\d\d [0-9a-f]{64}(?![0-9a-f])"
    archive = CArchiveReader(str(plain(EXE)))
    name, = [name for name in archive.toc if name.casefold() == "sqlite3.dll"]
    original = archive.extract(name)
    media.require(sha(original) == sealed["sha256"], "sealed SQLite member changed")
    stamps = {"sealed": sorted({m.decode() for m in re.findall(pattern, original)}),
              "python_org_embed": sorted({m.decode() for m in re.findall(pattern, raw)})}
    if sqlite_source:
        source_path = root / "native-source-objects" / sqlite_source["file"]
        with tarfile.open(source_path) as source:
            header, = [m for m in source if m.isfile() and m.name.endswith("/sqlite3.h")]
            media.require(header.size <= 2 * 1024**2, "unexpected CPython SQLite source header size")
            stamps["cpython_sbom_source"] = sorted({m.decode() for m in re.findall(pattern, source.extractfile(header).read())})
    return {"sealed": sealed["sha256"], "reference": sha(raw), "reference_resources": reference["resources"],
            "same_code_sections": reference["code_section_sha256"] == sealed["pe"]["code_section_sha256"],
            "source_ids_from_bytes": stamps, "one_common_source_id": len(stamps) == 3 and len(stamps["sealed"]) == 1
            and all(ids == stamps["sealed"] for ids in stamps.values())}


def python_full_zip(out, prior):
    filename = "python-3.14.10-amd64.zip"
    row = fetch(out, filename, PYTHON + filename, PYTHON_INSTALL_ZIP_SHA)
    files = prior["exe"]["carchive"]
    lookup = {name.casefold(): name for name in files}
    identical, sqlite, crt = {}, {}, {}
    with zipfile.ZipFile(out / filename) as bundle:
        for member in bundle.infolist():
            basename = PurePosixPath(member.filename).name.casefold()
            name = lookup.get(basename)
            if name is None:
                continue
            checksum = None
            if member.file_size == files[name]["size_bytes"] or name == "sqlite3.dll" or basename.startswith("vcruntime"):
                checksum = sha(bundle.read(member))
            if checksum == files[name]["sha256"]:
                identical[name] = member.filename
            if name == "sqlite3.dll":
                sqlite[member.filename] = {"sha256": checksum, "same_code_sections": pe_details(
                    bundle.read(member))["code_section_sha256"] == files[name]["pe"]["code_section_sha256"]}
            if basename.startswith("vcruntime"):
                crt[member.filename] = {"sha256": checksum, "same_as_sealed": checksum == files[name]["sha256"]}
    return {**row, "not_used_as_evidence_of_ci_install": True, "identical_exe_members": identical,
            "sqlite_comparison": sqlite, "vcruntime_comparison": crt}


def curl_recipe_inputs(root, recipe):
    box = root / recipe["archive"]["file"]
    member = f"curl-impersonate-{recipe['commit']}/CMakeLists.txt"
    raw = tar_member(box, member)
    definitions = dict(re.findall(r'^set\(([A-Z0-9_]+) "([^"]+)"\)$', raw.decode("utf-8"), re.M))
    archives, gaps = {}, {}
    for key in ("BORINGSSL", "BROTLI", "CARES", "NGHTTP2", "NGHTTP3", "NGTCP2", "ZLIB", "ZSTD"):
        value = definitions[f"{key}_URL"]
        url = re.sub(r"\$\{([A-Z0-9_]+)\}", lambda m: definitions[m[1]], value)
        digest = definitions[f"{key}_URL_HASH"].removeprefix("SHA256=")
        media.require(re.fullmatch(r"[0-9a-f]{64}", digest) and urlsplit(url).hostname == "github.com",
                      f"unexpected curl CMake source URL or digest for {key}")
        filename = f"curl-{key.lower()}-{PurePosixPath(urlsplit(url).path).name}"
        try:
            cap = 128 * 1024**2 if key == "BORINGSSL" else ARCHIVE_LIMIT
            archives[key.lower()] = fetch(root, filename, url, digest, limit=cap)
        except (URLError, TimeoutError) as exc:
            gaps[key.lower()] = str(exc)
    return {"recipe": member, "recipe_sha256": sha(raw), "locked_archives": archives, "network_gaps": gaps}


def curl_release_carrier(out, prior):
    path = "libcurl-impersonate-v2.3.1.x86_64-win32.tar.gz"
    url = f"https://github.com/lexiforest/curl-impersonate/releases/download/v2.3.1/{path}"
    row = fetch(out, path, url, "22753b8eaeb2d69fa4272e0b8282106e6d411195e6515399a21767c26750a64c")
    sealed, = [m for name, m in prior["exe"]["carchive"].items() if name.startswith("curl_cffi.libs/")]
    with tarfile.open(out / path) as bundle:
        dll, = [m for m in bundle if m.isfile() and PurePosixPath(m.name).name == "libcurl-impersonate.dll"]
        media.require(dll.size <= 16 * 1024**2, "unexpected curl native size")
        raw = bundle.extractfile(dll).read()
        licenses = {m.name: sha(bundle.extractfile(m).read()) for m in bundle.getmembers()
                    if m.isfile() and m.size < 1024**2 and PurePosixPath(m.name).name.startswith("LICENSE")}
    return {**row, "dll": dll.name, "dll_sha256": sha(raw), "same_dll_bytes": sha(raw) == sealed["sha256"],
            "same_code_sections": pe_details(raw)["code_section_sha256"] == sealed["pe"]["code_section_sha256"],
            "native_license_members": licenses}


def collect_native(root):
    src = plain(root / "source-evidence.json")
    prior = json.loads(src.read_bytes())
    media.require(prior["exe"]["sha256"] == EXE_SHA, "follow-up does not describe the sealed EXE")
    out = plain(root / "native-source-objects")
    out.mkdir(exist_ok=True)
    git, externals, more, gaps = {}, {}, {}, {}
    with ThreadPoolExecutor(max_workers=6) as pool:
        git_jobs = {key: pool.submit(git_source, out, key, *pin) for key, pin in NATIVE_GIT_INPUTS.items()}
        jobs = {key: pool.submit(fetch, out, *pin) for key, pin in selected_externals(root, prior).items()}
        js_job = pool.submit(ejs_js_sources, root, out, prior)
        full_job = pool.submit(python_full_zip, out, prior)
        curl_job = pool.submit(curl_release_carrier, out, prior)
        for target, futures in ((externals, jobs), (git, git_jobs), (more, {"npm": js_job, "python-full-zip": full_job,
                                                                        "curl-release": curl_job})):
            for key, future in futures.items():
                try:
                    target[key] = future.result()
                except (URLError, TimeoutError) as exc:
                    gaps[key] = str(exc)
    curl = curl_recipe_inputs(out, git["curl-impersonate-source"]) if "curl-impersonate-source" in git else {}
    return {"exe_sha256": EXE_SHA, "initial_evidence_sha256": file_sha(src), "git_sources": git,
            "cpython_sbom_sources": externals, "cpython_reference_sqlite": compare_sqlite(root, prior, externals.get("sqlite")),
            "cpython_install_manager_zip": more.get("python-full-zip"), "curl_recipe_sources": curl,
            "curl_native_release_carrier": more.get("curl-release"),
            "ejs_runtime_js_sources": more.get("npm", {}), "network_gaps": gaps, "redistribution_authorized": False}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--output", type=Path, required=True, help="Standalone project .validation directory")
    parser.add_argument("--native-followup", action="store_true", help="Bind selected native/source inputs to an existing receipt")
    args = parser.parse_args()
    root = plain(args.output.absolute())
    media.require(root.parent == ROOT / ".validation" and root.name.startswith("rel021-ytdlp-source-"),
                  "a dedicated 0.2.1 yt-dlp evidence directory is required")
    root.mkdir(exist_ok=True)
    if args.native_followup:
        path = plain(root / "native-source-evidence.json")
        media.require(not path.exists(), "completed native evidence already exists")
        native = collect_native(root)
        write_new_json(path, native)
        print(json.dumps({"output": str(path), "git_trees": len(native["git_sources"]),
                          "cpython_sources": len(native["cpython_sbom_sources"]),
                          "ejs_sources": len(native["ejs_runtime_js_sources"]),
                          "curl_recipe_sources": len(native["curl_recipe_sources"].get("locked_archives", {})),
                          "network_gaps": native["network_gaps"] | native["curl_recipe_sources"].get("network_gaps", {})},
                         indent=2))
        return
    media.require(not (root / "source-evidence.json").exists() and not (root / "original-notices").exists(),
                  "completed evidence already exists; use a new directory")
    report = collect(root)
    write_new_json(root / "source-evidence.json", report)
    print(json.dumps({"output": str(root), "git_trees": len(report["git_sources"]), "sources": len(report["sources"]),
                      "notices": len(report["original_notices"]), "network_gaps": report["network_gaps"],
                      "notice_comparison": report["local_notice_comparison"]}, indent=2))


if __name__ == "__main__":
    main()
