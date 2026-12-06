"""Closed, non-executable project distribution format. The other distribution kinds keep their original owners."""
from __future__ import annotations

import io
import json
import re
import struct
from unicodedata import normalize
import zipfile
import zlib

from .contracts import FrameworkError
from .engineering_files import safe_parts
from .storage import canonical
from .wire import MAX_PROJECT_DIRECTORIES

NAV = "distribution.yichen-nav"
FORMAT = "yichen.project-plugin.distribution.v1"
MAX_BYTES = 64 * 1024 * 1024
MAX_MEMBERS = 4096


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
        require(NAV in files and len(files[NAV]) < 8192)
        encoded = files.pop(NAV)
        nav = json.loads(encoded)
        require(isinstance(nav, dict) and nav == navigation(nav["name"], nav["purpose"], nav["root_count"], nav["folders"]))
        require(encoded == canonical(nav))
        seen, required = {}, set()
        for name, data in files.items():
            if name in {"skill.json", "chats.json"}:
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
        return nav, files
    except (ValueError, RuntimeError, OSError, KeyError, TypeError, struct.error, zlib.error, RecursionError, zipfile.BadZipFile) as err:
        raise FrameworkError("project_plugin_archive_invalid") from err
