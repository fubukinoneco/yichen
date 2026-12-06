"""Build the three pinned SoVITS source wheels offline on the publisher host."""
from __future__ import annotations

import argparse
import base64
import csv
from email.parser import BytesParser
import hashlib
from io import BytesIO, StringIO
import json
import ntpath
import os
from pathlib import Path, PurePosixPath, PureWindowsPath
import stat
import subprocess
import sys
import tarfile
from zipfile import ZipFile


ROOT = Path(__file__).resolve().parents[2]
PYTHON_VERSION = "3.10.16"
MSVC_VERSION = "14.44.35207"
SDK_VERSION = "10.0.26100.0"
SOURCE_DATE_EPOCH = "1735689600"
SOURCE_HOST = "https://files.pythonhosted.org/packages/"
GITHUB_RAW = "https://raw.githubusercontent.com/"
WINDOWS_RESERVED_NAME = getattr(ntpath, "isreserved", lambda name: PureWindowsPath(name).is_reserved())


def input_pin(name, size, digest, publisher_path, origin=SOURCE_HOST):
    return {"name": name, "size_bytes": size, "sha256": digest, "url": origin + publisher_path}


SOURCES = {
    "jieba-fast": {
        "version": "0.53", "root": "jieba_fast-0.53", "tag": "cp310-cp310-win_amd64",
        "archive": input_pin("jieba_fast-0.53.tar.gz", 7511421,
                             "e92089d52faa91d51b6a7c1e6e4c4c85064a0e36f6a29257af2254b9e558ddd0",
                             "87/6f/9c22f7b0ecc043f8e7d324e30767fdc9ce8d3cf5fd66e60823dd2b84432e/jieba_fast-0.53.tar.gz"),
        "notice": input_pin("LICENSE", 1075, "18ba0984839f85853b29fadaf992f7dba8fd0ca0fbeae34de2b8735222dc7a37",
                            "deepcs233/jieba_fast/f9a33a47aa7ea1f8a4722eda9799cb04c1f7af94/LICENSE", GITHUB_RAW),
    },
    "jieba": {
        "version": "0.42.1", "root": "jieba-0.42.1", "tag": "py3-none-any",
        "archive": input_pin("jieba-0.42.1.tar.gz", 19214172,
                             "055ca12f62674fafed09427f176506079bc135638a14e23e25be909131928db2",
                             "c6/cb/18eeb235f833b726522d7ebed54f2278ce28ba9438e3135ab0278d9792a2/jieba-0.42.1.tar.gz"),
        "notice": input_pin("LICENSE", 1075, "18ba0984839f85853b29fadaf992f7dba8fd0ca0fbeae34de2b8735222dc7a37",
                            "fxsjy/jieba/1e20c89b66f56c9301b0feed211733ffaa1bd72a/LICENSE", GITHUB_RAW),
    },
    "g2p-en": {
        "version": "2.1.0+yichen.1", "root": "g2p_en-2.1.0", "tag": "py3-none-any",
        "archive": input_pin("g2p_en-2.1.0.tar.gz", 3116166,
                             "32ecb119827a3b10ea8c1197276f4ea4f44070ae56cbbd01f0f261875f556a58",
                             "5f/22/2c7acbe6164ed6cfd4301e9ad2dbde69c68d22268a0f9b5b0ee6052ed3ab/g2p_en-2.1.0.tar.gz"),
    },
}

G2P_REFERENCE = input_pin("g2p_en-2.1.0-py3-none-any.whl", 3117464,
                         "2a7aabf1fc7f270fcc3349881407988c9245173c2413debbe5432f4a4f31319f",
                         "d7/d9/b77dc634a7a0c0c97716ba97dd0a28cbfa6267c96f359c4f27ed71cbd284/g2p_en-2.1.0-py3-none-any.whl")
G2P_RUNTIME = frozenset(f"g2p_en/{name}" for name in (
    "__init__.py", "expand.py", "g2p.py", "checkpoint20.npz", "homographs.en"))
G2P_CHANGES = (
    ("  version = '2.1.0',", "  version = '2.1.0+yichen.1',"),
    ("    'distance>=0.1.3',\n", ""),
)
G2P_REQUIREMENTS = ["numpy>=1.13.1", "nltk>=3.2.4", "inflect>=0.3.1"]

BUILD_TOOLS = [
    input_pin("setuptools-84.0.0-py3-none-any.whl", 818216,
              "51a52592b3b99e102b609654876bd65f19f999935166d1352678931132b0c670",
              "95/9c/c510029fc6ef33a6275cd2c5d3cecd6613dfd6aa401d57c54f1c18852ccf/setuptools-84.0.0-py3-none-any.whl"),
    input_pin("wheel-0.45.1-py3-none-any.whl", 72494,
              "708e7481cc80179af0e556bbf0cc00b8444c7321e2700b8d8580231d13017248",
              "0b/2c/87f3254fd8ffd29e4c02732eee68a83a1d3c346ae39bc6822dcbcb697f2b/wheel-0.45.1-py3-none-any.whl"),
    input_pin("packaging-26.3-py3-none-any.whl", 129956,
              "d7193f7c8e4e93f444fde0262bf90af30e16fa0ad0ad44cb553c87339b23cd1c",
              "63/34/ba1c580383c9eada3711951fef0795c80b829a078d72188184bcab9dd527/packaging-26.3-py3-none-any.whl"),
]


def plain_path(path):
    path = Path(os.path.abspath(path))
    for part in (*reversed(path.parents), path):
        try:
            info = part.lstat()
        except FileNotFoundError:
            continue
        if stat.S_ISLNK(info.st_mode) or getattr(info, "st_file_attributes", 0) & 0x400:
            raise ValueError(f"redirected path: {part}")
    return path


def verified_input(path, pin):
    with plain_path(path).open("rb") as stream:
        if not stat.S_ISREG(os.fstat(stream.fileno()).st_mode):
            raise ValueError(f"not an ordinary pinned input: {pin['name']}")
        data = stream.read(pin["size_bytes"] + 1)
    if len(data) != pin["size_bytes"] or hashlib.sha256(data).hexdigest() != pin["sha256"]:
        raise ValueError(f"pinned input mismatch: {pin['name']}")
    return data


def extract_source(data, destination, expected_root):
    names = {}
    members = []
    total = 0
    with tarfile.open(fileobj=BytesIO(data), mode="r:gz") as stream:
        for member in stream:
            parts = member.name.rstrip("/").split("/")
            key = member.name.rstrip("/").casefold()
            if (parts[0] != expected_root or key in names or "\\" in member.name or ":" in member.name
                    or any(not part or part.endswith((".", " ")) or WINDOWS_RESERVED_NAME(part) for part in parts)
                    or not (member.isfile() or member.isdir())):
                raise ValueError("unexpected archive member")
            names[key] = member.isdir()
            total += member.size
            if len(names) > 10000 or total > 200 * 1024 * 1024:
                raise ValueError("source archive exceeds its extraction budget")
            # Never project archive Git metadata into an executable tree.
            if not any(part.casefold() == ".git" for part in parts):
                members.append(member)
        for name in names:
            if any(names.get(parent.as_posix()) is False for parent in PurePosixPath(name).parents):
                raise ValueError("archive file used as a parent directory")
        destination.mkdir()
        stream.extractall(destination, members=members, filter="data")
    return destination / expected_root


def wheel_identity(name):
    source = SOURCES[name]
    stem = f"{name.replace('-', '_')}-{source['version']}"
    return f"{stem}-{source['tag']}.whl", f"{stem}.dist-info"


def g2p_change_notice():
    source = SOURCES["g2p-en"]["archive"]
    return (
        "YiChen downstream modification of g2p_en 2.1.0\n"
        "Original authors: Kyubyong Park and Jongseok Kim. See LICENSE.\n\n"
        "YiChen modified setup.py: changed the version to 2.1.0+yichen.1 and\n"
        "removed the unused distance>=0.1.3 requirement. No runtime code or\n"
        "data files were changed. The original description is preserved.\n\n"
        f"PyPI source: {source['url']}\n"
        f"SHA-256: {source['sha256']}\n"
        f"PyPI reference wheel: {G2P_REFERENCE['url']}\n"
        f"SHA-256: {G2P_REFERENCE['sha256']}\n"
    ).encode("ascii")


def prepare_g2p_source(root, reference):
    runtime = {path.relative_to(root).as_posix(): path.read_bytes()
               for path in (root / "g2p_en").rglob("*") if path.is_file()}
    if runtime != {name: reference.read(name) for name in G2P_RUNTIME}:
        raise ValueError("g2p_en source runtime/data differ from the official wheel")
    setup = root / "setup.py"
    original = setup.read_bytes()
    patched = original
    for old, new in G2P_CHANGES:
        before = old.encode("ascii")
        if patched.count(before) != 1:
            raise ValueError("pinned g2p_en setup.py no longer matches the reviewed patch")
        patched = patched.replace(before, new.encode("ascii"), 1)
    setup.write_bytes(patched)
    license_bytes = reference.read("g2p_en-2.1.0.dist-info/LICENSE.txt")
    # PyPI's sdist omits LICENSE.txt; preserve the exact notice from its companion wheel.
    for name, data in [("LICENSE", license_bytes), ("NOTICE.yichen", g2p_change_notice())]:
        with (root / name).open("xb") as stream:
            stream.write(data)
    return license_bytes


def g2p_wheel_evidence(wheel, dist_info, metadata, reference, records):
    reference_info = "g2p_en-2.1.0.dist-info"
    metadata_members = {"METADATA", "WHEEL", "RECORD", "top_level.txt", "licenses/LICENSE", "licenses/NOTICE.yichen"}
    if set(wheel.namelist()) != G2P_RUNTIME | {f"{dist_info}/{name}" for name in metadata_members}:
        raise ValueError("g2p_en wheel contains unexpected runtime/data or metadata members")
    runtime = {}
    for member in sorted(G2P_RUNTIME):
        original = reference.read(member)
        if wheel.read(member) != original:
            raise ValueError(f"g2p_en runtime/data changed: {member}")
        runtime[member] = hashlib.sha256(original).hexdigest()
    old = BytesParser().parsebytes(reference.read(reference_info + "/METADATA"))
    expected_metadata = {key: old.get_all(key) for key in old.keys()
                         if key not in {"Metadata-Version", "Name", "Platform", "Requires-Dist", "Version"}}
    actual_metadata = {key: metadata.get_all(key) for key in metadata.keys()
                       if key not in {"Metadata-Version", "Name", "Version", "Requires-Dist", "License-File", "Dynamic"}}
    wheel_header = BytesParser().parsebytes(wheel.read(dist_info + "/WHEEL"))
    original_header = BytesParser().parsebytes(reference.read(reference_info + "/WHEEL"))

    def description(message):
        # The Windows builder uses CRLF; the old builder stripped trailing whitespace.
        return "\n".join(line.rstrip(" \t") for line in message.get_payload().splitlines()).rstrip("\n")

    if (actual_metadata != expected_metadata or description(metadata) != description(old)
            or sorted(metadata.get_all("License-File", [])) != ["LICENSE", "NOTICE.yichen"]
            or sorted((k, v) for k, v in wheel_header.items() if k != "Generator")
            != sorted((k, v) for k, v in original_header.items() if k != "Generator")
            or wheel.read(dist_info + "/top_level.txt") != reference.read(reference_info + "/top_level.txt")):
        raise ValueError("g2p_en upstream metadata/attribution changed unexpectedly")
    change_path = dist_info + "/licenses/NOTICE.yichen"
    change_notice = g2p_change_notice()
    if wheel.read(change_path) != change_notice:
        raise ValueError("g2p_en change notice mismatch")
    if sorted(records) != sorted(record_row(wheel, member, dist_info) for member in wheel.namelist()):
        raise ValueError("g2p_en wheel RECORD mismatch")
    return {"upstream_wheel": G2P_REFERENCE, "runtime_members_sha256": runtime, "removed_requirement": "distance>=0.1.3",
            "change_notice": {"member": change_path, "size_bytes": len(change_notice),
                              "sha256": hashlib.sha256(change_notice).hexdigest()}}


def record_row(wheel, member, dist_info):
    if member == dist_info + "/RECORD":
        return [member, "", ""]
    data = wheel.read(member)
    digest = base64.urlsafe_b64encode(hashlib.sha256(data).digest()).decode("ascii").rstrip("=")
    return [member, "sha256=" + digest, str(len(data))]


def wheel_receipt(path, name, license_bytes, *, reference=None):
    source = SOURCES[name]
    expected_filename, dist_info = wheel_identity(name)
    license_path = dist_info + "/licenses/LICENSE"
    g2p = name == "g2p-en"
    evidence = {}
    with ZipFile(path) as wheel:
        members = wheel.namelist()
        if g2p and not {license_path, dist_info + "/licenses/NOTICE.yichen"}.issubset(members):
            raise ValueError("missing g2p_en Apache or change notice")
        metadata = BytesParser().parsebytes(wheel.read(dist_info + "/METADATA"))
        wheel_metadata = BytesParser().parsebytes(wheel.read(dist_info + "/WHEEL"))
        native = [item for item in members if item.endswith(".pyd")]
        digest = base64.urlsafe_b64encode(hashlib.sha256(license_bytes).digest()).decode("ascii").rstrip("=")
        records = list(csv.reader(StringIO(wheel.read(dist_info + "/RECORD").decode("utf-8"))))
        if (path.name != expected_filename or len(members) != len(set(members))
                or metadata["Name"].lower().replace("_", "-") != name
                or metadata["Version"] != source["version"] or wheel_metadata.get_all("Tag") != [source["tag"]]
                or metadata.get_all("Requires-Dist", []) != (G2P_REQUIREMENTS if g2p else [])
                or native != (["_jieba_fast_functions_py3.cp310-win_amd64.pyd"] if name == "jieba-fast" else [])
                or wheel.read(license_path) != license_bytes
                or [r for r in records if r and r[0] == license_path] != [[license_path, "sha256=" + digest, str(len(license_bytes))]]):
            raise ValueError(f"built wheel identity or packaged notice mismatch: {name}")
        if g2p:
            if reference is None or license_bytes != reference.read("g2p_en-2.1.0.dist-info/LICENSE.txt"):
                raise ValueError("missing pinned g2p_en upstream license/reference")
            evidence = g2p_wheel_evidence(wheel, dist_info, metadata, reference, records)
    with path.open("rb") as stream:
        wheel_sha256 = hashlib.file_digest(stream, "sha256").hexdigest()
    return {"distribution": name, "version": source["version"], "name": path.name,
            "size_bytes": path.stat().st_size, "sha256": wheel_sha256, "tag": source["tag"],
            "source": source["archive"], "notice": {"member": license_path, "size_bytes": len(license_bytes),
                "sha256": hashlib.sha256(license_bytes).hexdigest(), "upstream": source.get("notice")},
            "notice_status": "original_apache_and_change_notice_packaged" if g2p else "original_mit_notice_packaged",
            **evidence}


def run_step(output, label, command, env, cwd, *, timeout=180):
    print(label, flush=True)
    with (output / (label + ".log")).open("xb") as log:
        subprocess.run(command, env=env, cwd=cwd, stdin=subprocess.DEVNULL, stdout=log,
                       stderr=subprocess.STDOUT, check=True, timeout=timeout,
                       creationflags=getattr(subprocess, "CREATE_NO_WINDOW", 0))
    return (output / (label + ".log")).read_text(encoding="utf-8", errors="replace")


def compiler_env(output, vcvars, env):
    if vcvars.name.lower() != "vcvars64.bat" or any(char in str(vcvars) for char in '&|^<>%!"\r\n'):
        raise ValueError("select the reviewed x64 MSVC environment script")
    lines = run_step(output, "compiler-env", [env["COMSPEC"], "/d", "/c", "call", str(vcvars),
                     "-vcvars_ver=14.44", SDK_VERSION, ">nul", "&&", "set"], env, output, timeout=30)
    for line in lines.splitlines():
        key, sep, value = line.partition("=")
        if sep and key:
            env[key.upper()] = value
    if (env.get("VCTOOLSVERSION", "").rstrip("\\/") != MSVC_VERSION
            or env.get("WINDOWSSDKVERSION", "").rstrip("\\/") != SDK_VERSION):
        raise ValueError("MSVC or Windows SDK version drifted")
    env.update(DISTUTILS_USE_SDK="1", MSSdk="1")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for option in ("python", "vcvars64", "inputs", "jieba-fast-notice", "jieba-notice", "g2p-reference-wheel", "output"):
        parser.add_argument("--" + option, required=True, type=plain_path)
    args = parser.parse_args()
    if os.name != "nt" or sys.version_info < (3, 12):
        parser.error("use a Windows Python 3.12+ host with the pinned x64 build tools")
    if not args.output.is_relative_to(ROOT / "var/build-tools") or not args.output.parent.is_dir():
        parser.error("output must be a new directory under var/build-tools")
    args.output.mkdir()
    home = args.output / "tmp"
    home.mkdir()
    env = {key.upper(): value for key, value in os.environ.items()
           if key.upper() in {"PATH", "SYSTEMROOT", "WINDIR", "SYSTEMDRIVE", "COMSPEC", "PATHEXT"}}
    env.update({name: str(home) for name in ("TEMP", "TMP", "HOME", "USERPROFILE", "APPDATA", "LOCALAPPDATA")})
    env.update(PIP_CONFIG_FILE=os.devnull, PIP_NO_INDEX="1", SOURCE_DATE_EPOCH=SOURCE_DATE_EPOCH)
    reference = ZipFile(BytesIO(verified_input(args.g2p_reference_wheel, G2P_REFERENCE)))
    source_roots, notices = {}, {}
    for name, source in SOURCES.items():
        archive = source["archive"]
        root = extract_source(verified_input(args.inputs / archive["name"], archive), args.output / name, source["root"])
        if name == "g2p-en":
            notices[name] = prepare_g2p_source(root, reference)
        else:
            notice_input = args.jieba_fast_notice if name == "jieba-fast" else args.jieba_notice
            notices[name] = verified_input(notice_input, source["notice"])
            with (root / "LICENSE").open("xb") as notice_file:
                notice_file.write(notices[name])
        source_roots[name] = root
    tools_dir = args.output / "tools"
    tools_dir.mkdir()
    tools_paths = []
    for tool in BUILD_TOOLS:
        path = tools_dir / tool["name"]
        with path.open("xb") as stream:
            stream.write(verified_input(args.inputs / tool["name"], tool))
        tools_paths.append(str(path))
    python_flags = ["-I", "-B", "-X", "utf8=1"]
    base = [str(args.python), *python_flags]
    python_identity = run_step(args.output, "base-identity", [*base, "-c",
        "import platform, sysconfig; print(platform.python_version(), sysconfig.get_platform())"], env, args.output, timeout=15)
    if python_identity.strip() != f"{PYTHON_VERSION} win-amd64":
        raise ValueError("publisher build requires the reviewed CPython version and Windows AMD64 ABI")
    compiler_env(args.output, args.vcvars64, env)
    venv = args.output / "build-venv"
    run_step(args.output, "create-build-venv", [*base, "-m", "venv", "--copies", str(venv)], env, args.output)
    python = [str(venv / "Scripts/python.exe"), *python_flags]
    run_step(args.output, "install-build-tools", [*python, "-m", "pip", "--isolated", "--disable-pip-version-check",
        "install", "--no-index", "--no-cache-dir", "--no-deps", "--only-binary=:all:", *tools_paths], env, args.output)
    wheelhouse = args.output / "wheelhouse"
    wheelhouse.mkdir()
    built = []
    for name, source in SOURCES.items():
        before = set(wheelhouse.iterdir())
        run_step(args.output, "build-" + name, [*python, "-c",
            "from setuptools import build_meta; import sys; print(build_meta.__legacy__.build_wheel(sys.argv[1]))",
            str(wheelhouse)], env, source_roots[name])
        (path,) = set(wheelhouse.iterdir()) - before
        built.append(wheel_receipt(path, name, notices[name], reference=reference))
    receipt = {"schema_version": 2, "scope": "publisher_wheel_build_only", "redistribution_review": "blocked",
               "python": PYTHON_VERSION, "msvc": MSVC_VERSION, "windows_sdk": SDK_VERSION,
               "source_date_epoch": SOURCE_DATE_EPOCH, "build_inputs": BUILD_TOOLS, "wheels": built}
    with (args.output / "wheel-build-receipt.json").open("x", encoding="utf-8", newline="\n") as stream:
        stream.write(json.dumps(receipt, indent=2) + "\n")
    print("Three wheels built; redistribution remains blocked.", flush=True)


if __name__ == "__main__":
    main()
