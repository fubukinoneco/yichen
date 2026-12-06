"""Source locks for the offline Windows MXC shell toolchain."""

from __future__ import annotations

from contextlib import nullcontext
from dataclasses import dataclass
import hashlib
import ntpath
from pathlib import Path, PurePosixPath, PureWindowsPath
import re
import stat
import zipfile


@dataclass(frozen=True, slots=True)
class FileLock:
    size: int
    sha256: str


TOOLS_ID = "windows-command-tools"
TOOLS_SLOT = f"runtime/{TOOLS_ID}"
TOOLS_CACHE_DIRECTORY = "YichenCommandTools"
PYTHON_VERSION = "3.13.17"
PYTHON_NAME = f"python-{PYTHON_VERSION}-embed-amd64.zip"
PYTHON_URL = f"https://www.python.org/ftp/python/{PYTHON_VERSION}/{PYTHON_NAME}"
PYTHON_LOCK = FileLock(11_441_267, "9e35319bffedab8b36ad44d8f377cb4f1733bcec257a0b6d04d94f01486ddb38")
JAVA_ID = "windows-command-java"
JAVA_SLOT = f"runtime/{JAVA_ID}"
JAVA_VERSION = "21.0.13.1+2"
_JAVA_TAG = JAVA_VERSION.replace("+", "%2B")
_JAVA_ASSET_VERSION = JAVA_VERSION.replace("+", "_")
JAVA_NAME = f"OpenJDK21U-jdk_x64_windows_hotspot_{_JAVA_ASSET_VERSION}.zip"
_JAVA_RELEASE = f"https://github.com/adoptium/temurin21-binaries/releases/download/jdk-{_JAVA_TAG}"
JAVA_URL = f"{_JAVA_RELEASE}/{JAVA_NAME}"
JAVA_SOURCE_URL = f"{_JAVA_RELEASE}/OpenJDK21U-jdk-sources_{_JAVA_ASSET_VERSION}.tar.gz"
JAVA_LOCK = FileLock(205_447_663, "bbebea1469996b276683c9299c227b294f85c847039c82633218186a4ad4fbf2")

# The shared data-chart release payload is already sealed against this pin.
# The source test checks these locks against third_party/node/windows-x86_64.json.
NODE_VERSION = "24.22.1"
NODE_SLOT = "runtime/data-chart/node"
NODE_LOCKS = {
    "node.exe": FileLock(93_915_464, "d702daa815eabbff763c7d3808e235cf031cf2ca70211b56847bc72f51e240e5"),
    "LICENSE": FileLock(160_555, "ed34dd8e3f0a78dbaf00d0444ce8e285b015b765379c2e17880455f70370f8e9"),
}
LEGACY_TOOLSET_ID = hashlib.sha256(
    ":".join(("v1", PYTHON_LOCK.sha256, *(entry.sha256 for entry in NODE_LOCKS.values()))).encode("ascii")
).hexdigest()[:24]
TOOLSET_ID = hashlib.sha256(f"v2:{LEGACY_TOOLSET_ID}:{JAVA_LOCK.sha256}".encode("ascii")).hexdigest()[:24]

_PYTHON_REQUIRED = frozenset({"python.exe", "python3.dll", "python313.dll", "python313.zip",
                             "python313._pth", "LICENSE.txt"})
_PYTHON_MEMBER = re.compile(r"[a-zA-Z_][a-zA-Z0-9_.-]{0,63}\.(exe|dll|pyd|zip|_pth|txt|cat|json)")
_DEVICES = {"con", "prn", "aux", "nul", *(f"{prefix}{number}" for prefix in ("com", "lpt") for number in range(1, 10))}
_JAVA_REQUIRED = frozenset({"bin/java.exe", "bin/javac.exe", "bin/server/jvm.dll", "lib/modules", "release",
                            "legal/java.base/LICENSE", "legal/java.base/ADDITIONAL_LICENSE_INFO",
                            "legal/java.base/ASSEMBLY_EXCEPTION"})
_JAVA_PART = re.compile(r"[A-Za-z0-9_. +-]{1,96}")
_JAVA_LAYOUT_INVALID = "sandbox_java_archive_layout_invalid"
_reserved = getattr(ntpath, "isreserved", lambda part: PureWindowsPath(part).is_reserved())


def python_archive_files(stream, destination: Path | None = None) -> dict[str, FileLock]:
    """Read only the bounded flat layout of the already SHA-verified archive."""
    with zipfile.ZipFile(stream) as archive:
        members = archive.infolist()
        names = {item.filename for item in members}
        if (not _PYTHON_REQUIRED.issubset(names) or len(names) != len(members)
                or len({name.casefold() for name in names}) != len(names)
                or not 0 < len(members) <= 64 or sum(item.file_size for item in members) > 64 * 1024**2
                or any(item.orig_filename != item.filename or not _PYTHON_MEMBER.fullmatch(item.filename)
                       or item.filename.split(".", 1)[0].casefold() in _DEVICES or item.file_size <= 0
                       or stat.S_IFMT(item.external_attr >> 16) not in {0, stat.S_IFREG}
                       or item.external_attr & (0x10 | 0x400) for item in members)):
            raise ValueError("sandbox_python_archive_layout_invalid")
        files = {}
        for item in members:
            with archive.open(item) as source:
                content = source.read(item.file_size + 1)
            if len(content) != item.file_size:
                raise ValueError("sandbox_python_archive_layout_invalid")
            if destination is not None:
                with (destination / item.filename).open("xb") as target:
                    target.write(content)
            files[item.filename] = FileLock(len(content), hashlib.sha256(content).hexdigest())
        return files


def java_archive_members(archive: zipfile.ZipFile) -> tuple[dict[str, zipfile.ZipInfo], frozenset[str]]:
    """Validate the complete Windows layout before extracting the pinned JDK."""
    prefix = f"jdk-{JAVA_VERSION}"
    entries = archive.infolist()
    if not 0 < len(entries) <= 1_500 or sum(item.file_size for item in entries) > 512 * 1024**2:
        raise ValueError(_JAVA_LAYOUT_INVALID)
    files: dict[str, zipfile.ZipInfo] = {}
    directories: set[str] = set()
    paths: dict[str, tuple[str, bool]] = {}
    seen: set[str] = set()
    for item in entries:
        name, directory = item.filename, item.is_dir()
        root, *pieces = name.removesuffix("/").split("/")
        if (item.orig_filename != name or root != prefix or len(pieces) > 12 or name.casefold() in seen
                or item.external_attr & 0x400 or (not directory and item.external_attr & 0x10) or item.flag_bits & 1
                or item.compress_type not in {zipfile.ZIP_STORED, zipfile.ZIP_DEFLATED}
                or stat.S_IFMT(item.external_attr >> 16) not in {0, stat.S_IFDIR if directory else stat.S_IFREG}
                or (directory and item.file_size != 0) or (not directory and not pieces)
                or any(not _JAVA_PART.fullmatch(part) or part in {".", ".."} or part.endswith((" ", "."))
                       or _reserved(part) for part in pieces)):
            raise ValueError(_JAVA_LAYOUT_INVALID)
        seen.add(name.casefold())
        for length in range(1, len(pieces) + 1):
            relative, kind = "/".join(pieces[:length]), directory or length < len(pieces)
            if paths.setdefault(relative.casefold(), (relative, kind)) != (relative, kind):
                raise ValueError(_JAVA_LAYOUT_INVALID)
            if kind:
                directories.add(relative)
        if not directory:
            files["/".join(pieces)] = item
    if not _JAVA_REQUIRED.issubset(files) or any(files[name].file_size == 0 for name in _JAVA_REQUIRED):
        raise ValueError(_JAVA_LAYOUT_INVALID)
    return files, frozenset(directories)


def java_archive_files(stream, destination: Path | None = None) -> tuple[dict[str, FileLock], frozenset[str]]:
    with zipfile.ZipFile(stream) as archive:
        members, directories = java_archive_members(archive)
        if destination is not None:
            for name in sorted(directories):
                (destination / PurePosixPath(name)).mkdir()
        files = {}
        for name, item in members.items():
            digest, size = hashlib.sha256(), 0
            target = (destination / PurePosixPath(name)).open("xb") if destination is not None else nullcontext()
            with target as output, archive.open(item) as source:
                while chunk := source.read(1024 * 1024):
                    size += len(chunk)
                    if size > item.file_size:
                        raise ValueError(_JAVA_LAYOUT_INVALID)
                    digest.update(chunk)
                    if output is not None:
                        output.write(chunk)
            if size != item.file_size:
                raise ValueError(_JAVA_LAYOUT_INVALID)
            files[name] = FileLock(size, digest.hexdigest())
        return files, directories
