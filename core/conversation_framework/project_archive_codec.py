"""Closed, non-executable project distribution format. The other distribution kinds keep their original owners."""
from __future__ import annotations

from dataclasses import dataclass
from hashlib import sha256
import io
import json
import re
import stat
import struct
from unicodedata import category, normalize
import zipfile
import zlib

from core.shared.project_bound_skill_wire import (
    PROJECT_SKILL_EXPANSION_MAX_BYTES as MAX_EXPANDED_SKILL_BYTES,
    PROJECT_SKILL_LIMIT_MAX as MAX_ARCHIVE_SKILLS,
    PROJECT_SKILL_ZIP_MAX_BYTES as MAX_PACKED_SKILL_BYTES,
)
from .contracts import FrameworkError
from .engineering_files import safe_parts
from .storage import canonical
from .wire import MAX_PROJECT_DIRECTORIES

NAV = "distribution.yichen-nav"
FORMAT = "yichen.project-plugin.distribution.v1"
FORMAT_V2 = "yichen.project-plugin.distribution.v2"
MAX_BYTES = 64 * 1024 * 1024
MAX_MEMBERS = 4096
_MAX_MANIFEST_BYTES = 128 * 1024
_DIGEST = re.compile(r"[a-f0-9]{64}")


@dataclass(frozen=True)
class ArchiveContents:
    nav: dict
    files: dict[str, bytes]
    skills: tuple[dict, ...] = ()


def require(condition):
    if not condition:
        raise FrameworkError("project_plugin_archive_invalid")


def relative(name):
    require(isinstance(name, str) and len(name) <= 1024 and "\\" not in name and "\0" not in name
            and normalize("NFC", name) == name and not any(p in {"", ".", ".."} for p in name.split("/")))
    require(not safe_parts(name).is_absolute())
    return name


def navigation(name, purpose, count, folders):
    require(type(name) is str and 0 < len(name) <= 128 and type(purpose) is str and len(purpose) <= 1024
            and type(count) is int and 1 <= count <= MAX_PROJECT_DIRECTORIES and type(folders) is bool)
    require(not any(ord(c) < 32 and c not in "\n\t" for c in name + purpose) and "\n" not in name)
    return {"format": FORMAT, "name": name, "purpose": purpose, "root_count": count, "folders": folders}


def navigation_v2(name, purpose, count, folders, skills, pages):
    base = navigation(name, purpose, count, folders)
    require(name == name.strip() and all(not category(char).startswith("C") for char in name))
    require(type(skills) is list and len(skills) <= MAX_ARCHIVE_SKILLS and type(pages) is list and (skills or pages))
    for index, skill in enumerate(skills, 1):
        require(type(skill) is dict and skill.keys() == {"slot", "sha256"} and skill["slot"] == f"skill-{index}"
                and type(skill["sha256"]) is str and _DIGEST.fullmatch(skill["sha256"]))
    return dict(base, format=FORMAT_V2, skills=skills, pages=pages)


def _nested_directory(raw):
    # Bound the central directory before zipfile allocates objects for its members.
    # Native Skill ZIPs in this size range do not require a ZIP64 directory.
    marker = raw.rfind(b"PK\x05\x06", max(0, len(raw) - 65557))
    require(0 <= marker <= len(raw) - 22)
    _, disk, directory_disk, local_count, count, size, start, comment = struct.unpack_from("<4s4H2LH", raw, marker)
    require(disk == directory_disk == 0 and local_count == count and 0 < count <= MAX_MEMBERS
            and size <= 2 * 1024 * 1024 and start + size == marker and marker + 22 + comment == len(raw))
    return count, start


def _nested_skill(raw, *, budget):
    from core.shared.agent_skill_material import MAX_ANCHOR_BYTES, read_skill_text, reject_secret_material

    count, directory_start = _nested_directory(raw)
    with zipfile.ZipFile(io.BytesIO(raw)) as archive:
        members = archive.infolist()
        expanded = sum(item.file_size for item in members)
        require(len(members) == count and expanded <= budget)
        tree, directories, offsets, roots = {}, {}, set(), set()
        for item in members:
            is_dir = item.is_dir()
            kind = stat.S_IFMT(item.external_attr >> 16)
            require(item.filename == item.orig_filename and len(item.filename) <= 512
                    and kind in {0, stat.S_IFDIR if is_dir else stat.S_IFREG} and not item.external_attr & 0x400
                    and item.compress_type in {zipfile.ZIP_STORED, zipfile.ZIP_DEFLATED} and not item.flag_bits & 0x41
                    and item.file_size <= max(1, item.compress_size) * 1000 and (not is_dir or item.file_size == item.CRC == 0)
                    and 0 <= item.header_offset < directory_start and item.header_offset not in offsets)
            offsets.add(item.header_offset)
            path = relative(item.filename.removesuffix("/") if is_dir else item.filename)
            reject_secret_material(path)
            folded = path.casefold()
            require(folded not in tree)
            tree[folded] = path, item
            pieces = path.split("/")
            roots.add(pieces[0])
            require(is_dir or len(pieces) >= 2)
            for end in range(1, len(pieces) + int(is_dir)):
                parent = "/".join(pieces[:end])
                require(directories.setdefault(parent.casefold(), parent) == parent)
        require(len(roots) == 1 and all(key not in tree or tree[key][1].is_dir() for key in directories))
        root = roots.pop()
        anchor_path = root + "/SKILL.md"
        anchor = None
        for path, item in tree.values():
            is_anchor = path == anchor_path and not item.is_dir()
            require(not is_anchor or item.file_size <= MAX_ANCHOR_BYTES)
            with archive.open(item) as source:
                data = source.read(item.file_size + 1)
            require(len(data) == item.file_size)
            if is_anchor:
                anchor = data
        metadata, _ = read_skill_text(anchor, directory_name=root)
        return metadata["name"], expanded


def inspect_packed_skills(skills, members):
    """Verify complete nested material; only the native Sequence owner can register it."""
    if not skills:
        require(not members)
        return ()
    require(members.keys() == {f"skills/{item['slot']}.zip" for item in skills}
            and sum(map(len, members.values())) <= MAX_PACKED_SKILL_BYTES)
    names, expanded, summaries = set(), 0, []
    for skill in skills:
        material = members[f"skills/{skill['slot']}.zip"]
        require(type(material) is bytes and sha256(material).hexdigest() == skill["sha256"])
        name, bytes_expanded = _nested_skill(material, budget=MAX_EXPANDED_SKILL_BYTES - expanded)
        expanded += bytes_expanded
        require(name not in names)
        names.add(name)
        summaries.append({**skill, "name": name, "size_bytes": len(material)})
    return tuple(summaries)


def encode(nav, files):
    entries = {NAV: canonical(nav), **files}
    require(NAV not in files and len(entries) <= MAX_MEMBERS and sum(map(len, entries.values())) <= MAX_BYTES)
    buffer = io.BytesIO()
    with zipfile.ZipFile(buffer, "w", allowZip64=False) as archive:
        for name in sorted(entries):
            info = zipfile.ZipInfo(name)
            info.create_system = 3
            # Compression is transport only. Directory markers have no native mode.
            info.external_attr = 0o100600 << 16
            info.compress_type = zipfile.ZIP_DEFLATED
            archive.writestr(info, entries[name])
    require(buffer.tell() <= MAX_BYTES)
    return buffer.getvalue()


def decode(raw, validate_material):
    archive = decode_contents(raw, validate_material)
    return archive.nav, archive.files


def decode_contents(raw, validate_material):
    require(22 <= len(raw) <= MAX_BYTES)
    end = struct.unpack_from("<4s4H2LH", raw, len(raw)-22)
    require(end[:3] == (b"PK\x05\x06", 0, 0) and end[3] == end[4] and 0 < end[4] <= MAX_MEMBERS
            and end[-1] == 0 and end[5] + end[6] == len(raw)-22 and end[5] <= MAX_MEMBERS * 1100)
    try:
        with zipfile.ZipFile(io.BytesIO(raw)) as archive:
            members = archive.infolist()
            require(len(members) == end[4] and sum(item.file_size for item in members) <= MAX_BYTES)
            files = {}
            offset = 0
            for item in members:
                require(item.filename == item.orig_filename and item.filename not in files
                        and item.compress_type in {zipfile.ZIP_STORED,zipfile.ZIP_DEFLATED}
                        and not item.extra and not item.comment and item.external_attr == 0o100600 << 16
                        and len(item.filename) <= 1050 and item.flag_bits in (0, 0x800) and item.header_offset == offset)
                header = struct.unpack_from("<4s5H3L2H",raw,offset)
                name = item.filename.encode("utf8" if item.flag_bits else "ascii")
                require(header[0] == b"PK\x03\x04" and header[2:4] == (item.flag_bits,item.compress_type)
                        and header[6:] == (item.CRC,item.compress_size,item.file_size,len(name),0)
                        and raw[offset+30:offset+30+len(name)] == name)
                start = offset+30+len(name)
                offset = start+item.compress_size
                require(offset <= end[6])
                content = memoryview(raw)[start:offset]
                if item.compress_type == zipfile.ZIP_DEFLATED:
                    inflater = zlib.decompressobj(-15)
                    data = inflater.decompress(content,item.file_size+1)
                    require(inflater.eof and not inflater.unused_data and not inflater.unconsumed_tail)
                else:
                    data = bytes(content)
                require(len(data) == item.file_size and zlib.crc32(data) == item.CRC)
                files[item.filename] = data
            require(offset == end[6])
        require(NAV in files and len(files[NAV]) <= _MAX_MANIFEST_BYTES)
        encoded = files.pop(NAV)
        nav = json.loads(encoded)
        require(type(nav) is dict)
        v2 = nav.get("format") == FORMAT_V2
        fields = (nav["name"], nav["purpose"], nav["root_count"], nav["folders"])
        if v2:
            require(nav == navigation_v2(*fields, nav["skills"], nav["pages"]))
        else:
            require(len(encoded) < 8192 and nav == navigation(*fields))
        require(encoded == canonical(nav))
        seen, required = {}, set()
        for name, data in files.items():
            if v2 and name.startswith(("skills/", "pages/")):
                continue
            if name == "chats.json" or name == "skill.json" and not v2:
                validate_material(name[:-5], data)
                continue
            m = re.fullmatch(r"folders/(root-[1-9][0-9]*)/(.+?)(/?)", name)
            require(nav["folders"] and m and int(m[1][5:]) <= nav["root_count"])
            rel = relative(m[2])
            path = m[1] + "/" + rel
            require(path.casefold() not in seen and (not m[3] or not data))
            seen[path.casefold()] = (path, bool(m[3]))
            required.update(path.rsplit("/", k)[0] for k in range(1, rel.count("/")+1))
        require(all(seen.get(p.casefold()) == (p, True) for p in required))
        skills = ()
        if v2:
            from .project_plugin_pages import validate_archive_pages

            validate_archive_pages(nav["pages"], members_under(files, "pages/"))
            skills = inspect_packed_skills(nav["skills"], members_under(files, "skills/"))
        return ArchiveContents(nav, files, skills)
    except (ValueError, RuntimeError, OSError, KeyError, TypeError, struct.error, zlib.error, zipfile.BadZipFile) as err:
        raise FrameworkError("project_plugin_archive_invalid") from err


def members_under(files, prefix):
    return {name: data for name, data in files.items() if name.startswith(prefix)}
