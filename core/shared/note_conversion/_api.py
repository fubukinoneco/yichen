"""Shared notebook format recognition, page assembly, and publication."""
from __future__ import annotations

import io
import math
import os
import re
import stat
import tempfile
import uuid
import zipfile
from collections.abc import Mapping, Sequence
from contextlib import closing
from pathlib import Path
from typing import Any

from ._docx import AlbumWriter, album_page_parts, is_album_candidate, publish_new_file
from ._svg import render_vector_preview, safe_vector, vector_and_bitmap
from .inkimage.lib.core import (
    MAX_ARCHIVE_BYTES,
    MAX_PAGES,
    ConversionError as NoteConversionError,
    Options,
    page_numbers,
    require,
    samsung_program,
)
from .inkimage.lib.output import convert_pdf, dimensions, fit_preview_size, render_pdf_png
from .inkimage.lib.raster import open_image, raster_frames, validate_dimensions

_MAX_SOURCE_BYTES = 64 * 1024**2
_MAX_ALBUM_BYTES = MAX_ARCHIVE_BYTES + 1024**2
_PAGE_IMAGE_BYTES = 16 * 1024**2
_DEFAULT_PAGE_EDGE = 1800
_MAX_ARCHIVE_ENTRIES = 4096
_ONE = uuid.UUID("7b5c52e4-d88c-4da7-aeb1-5378d02996d3").bytes_le
_ONE_TOC = uuid.UUID("43ff2fa1-efd9-4c76-9ee2-10ea5722765f").bytes_le
_ONE_CLASSIC = uuid.UUID("109add3f-911b-49f5-a5d0-1791edc8aed8").bytes_le
_ONE_CLOUD = uuid.UUID("638de92f-a6d4-4bc1-9a36-b3fc2511a5b7").bytes_le
_OPTIONS = {
    "format", "process_photos", "mode", "quality", "corners", "full_page", "trace", "pages",
    "samsung_order",
}
_IMAGE_SIGNATURES = (b"\x89PNG\r\n\x1a\n", b"\xff\xd8\xff", b"GIF87a", b"GIF89a",
                     b"BM", b"II*\0", b"MM\0*", b"II+\0", b"MM\0+")


def _error(code: str, message: str) -> NoteConversionError:
    return NoteConversionError(message, code=code)


def _paths(values: Sequence[str | Path]) -> list[Path]:
    if isinstance(values, (str, bytes)) or not isinstance(values, Sequence) or not 1 <= len(values) <= MAX_PAGES:
        raise _error("invalid_inputs", "Select between 1 and 64 local input files.")
    try:
        return [Path(value) for value in values]
    except (TypeError, ValueError) as exc:
        raise _error("invalid_inputs", "Invalid local input path.") from exc


def _file_size(path: Path, *, limit: int = _MAX_SOURCE_BYTES) -> int:
    try:
        info = path.stat()
        if not stat.S_ISREG(info.st_mode):
            raise OSError("Not a regular file.")
    except (OSError, ValueError) as exc:
        raise _error("input_unreadable", "The input must be a readable local file.") from exc
    if info.st_size > limit:
        raise _error("limits_exceeded", "A source file exceeds the local input limit.")
    return info.st_size


def _safe_archive(archive: zipfile.ZipFile) -> set[str]:
    names, folded = set(), set()
    total = 0
    if len(archive.infolist()) > _MAX_ARCHIVE_ENTRIES:
        raise _error("limits_exceeded", "The note archive has too many members.")
    for member in archive.infolist():
        name = member.filename
        parts = (name[:-1] if name.endswith("/") else name).split("/")
        file_type = stat.S_IFMT(member.external_attr >> 16)
        if (
            any(not part or part in (".", "..") or ":" in part for part in parts)
            or "\\" in name or "\0" in member.orig_filename or name.casefold() in folded
            or file_type not in (0, stat.S_IFREG, stat.S_IFDIR)
            or member.flag_bits & 1
            or member.compress_type not in (zipfile.ZIP_STORED, zipfile.ZIP_DEFLATED)
        ):
            raise _error("container_invalid", "The note archive contains unsupported entries.")
        total += member.file_size
        if total > MAX_ARCHIVE_BYTES or member.file_size > _MAX_SOURCE_BYTES:
            raise _error("limits_exceeded", "The note archive exceeds its unpacked size limit.")
        folded.add(name.casefold())
        names.add(name)
    return names


def _route(head: bytes, path: Path, *, allow_album: bool = False) -> tuple[str, str | None]:
    if head.startswith(_ONE):
        if head[48:64] == _ONE_CLASSIC:
            return "onenote", None
        return "onenote", (
            "onenote_cloud_unsupported" if head[48:64] == _ONE_CLOUD else "onenote_container_unsupported"
        )
    if head.startswith(_ONE_TOC):
        return "onenote", "onenote_container_unsupported"
    if head.startswith(b"%PDF-"):
        return "pdf", None
    if head.startswith((b"PK\x03\x04", b"PK\x05\x06", b"PK\x07\x08")):
        try:
            with zipfile.ZipFile(path) as archive:
                names = _safe_archive(archive)
        except zipfile.BadZipFile:
            return "unsupported", "container_invalid"
        samsung = any(n.endswith(".page") for n in names) and bool({"pageIdInfo.dat", "note.note"} & names)
        huawei = any(n.startswith("pages/") and n.endswith(".jhinote") for n in names) and any(
            "/" not in n and n.endswith(".jhinote") for n in names
        )
        if samsung != huawei:
            return ("samsung" if samsung else "huawei"), None
        if not samsung and allow_album and is_album_candidate(names):
            return "album", None
    iso_image = head[4:8] == b"ftyp" and any(
        k in head[8:64] for k in (b"heic", b"heix", b"mif1", b"hevc", b"avif", b"avis")
    )
    if head.startswith(_IMAGE_SIGNATURES) or (head[:4] == b"RIFF" and head[8:12] == b"WEBP") or iso_image:
        return "image", None
    return "unsupported", "unsupported_format"


def _probe_path(path: Path, *, allow_album: bool) -> dict[str, Any]:
    value: dict[str, Any] = {"name": path.name, "kind": "unsupported", "supported": False}
    try:
        value["size_bytes"] = _file_size(path, limit=_MAX_ALBUM_BYTES if allow_album else _MAX_SOURCE_BYTES)
        with path.open("rb") as source:
            head = source.read(1024)
        kind, blocked = _route(head, path, allow_album=allow_album)
        value["kind"] = kind
        if blocked:
            value["reason"] = blocked
            return value
        if kind == "album":
            with zipfile.ZipFile(path) as archive:
                _safe_archive(archive)
                value["page_count"] = len(album_page_parts(archive))
            value["already_converted"] = True
        elif value["size_bytes"] > _MAX_SOURCE_BYTES:
            raise _error("limits_exceeded", "A source file exceeds the local input limit.")
        if kind == "image":
            with open_image(path) as source:
                validate_dimensions(*source.size)
                count = int(getattr(source, "n_frames", 1))
                page_numbers("all", count)
                turned = source.getexif().get(274) in (5, 6, 7, 8)
                value["width"], value["height"] = source.size[::-1] if turned else source.size
                value["page_count"] = count
        elif kind == "pdf":
            with require("pymupdf").open(path, filetype="pdf") as document:
                if document.needs_pass:
                    value["reason"] = "encrypted_input"
                    return value
                page_numbers("all", len(document))
                value["page_count"] = len(document)
        value["supported"] = True
    except NoteConversionError as exc:
        value["reason"] = exc.code
    except (OSError, ValueError, EOFError, SyntaxError, RuntimeError, zipfile.BadZipFile):
        value["reason"] = {
            "image": "image_decode_failed",
            "pdf": "container_invalid",
        }.get(value["kind"], "input_unreadable")
    return value


def _inspect(paths: list[Path], *, allow_album: bool = False) -> dict[str, Any]:
    items = [_probe_path(path, allow_album=allow_album) for path in paths]
    kinds = {item["kind"] for item in items}
    kind = items[0]["kind"] if len(kinds) == 1 else "mixed"
    reason = None
    if kind == "mixed" or (len(items) > 1 and kind != "image"):
        reason = "only_photos_can_be_combined"
    elif kind != "album" and sum(item.get("size_bytes", 0) for item in items) > MAX_ARCHIVE_BYTES:
        reason = "limits_exceeded"
    elif kind == "image" and sum(item.get("page_count", 0) for item in items) > MAX_PAGES:
        reason = "limits_exceeded"
    else:
        reason = next((item["reason"] for item in items if not item["supported"]), None)
    supported = reason is None
    photos = kind == "image" and supported
    return {
        "kind": kind, "supported": supported, "inputs": items,
        "output_formats": ["docx"] if supported and kind != "album" else [],
        **({"already_converted": True} if supported and kind == "album" else {}),
        "photo_modes": ["auto", "image", "photo"] if photos else [],
        "trace_modes": ["off", "color", "pixel"] if photos else [],
        **({"reason": reason} if reason else {}),
    }


def inspect_notes(paths: Sequence[str | Path], *, allow_album: bool = False) -> dict[str, Any]:
    """Recognize local formats and their conversion profile without writing."""
    return _inspect(_paths(paths), allow_album=allow_album)


def _options(values: Mapping[str, Any] | None) -> tuple[Options, bool]:
    if values is None:
        values = {}
    if not isinstance(values, Mapping) or any(key not in _OPTIONS for key in values):
        raise _error("invalid_option", "Unknown note conversion option.")

    def enum(key, default, available):
        value = values.get(key, default)
        if not isinstance(value, str) or value not in available:
            raise _error("invalid_option", f"Invalid {key} option.")
        return value

    enum("format", "docx", ("docx",))
    process = values.get("process_photos", False)
    full_page = values.get("full_page", False)
    if type(process) is not bool or type(full_page) is not bool:
        raise _error("invalid_option", "Image processing switches must be booleans.")
    quality = enum("quality", "original", ("original", "high", "balanced", "preview"))
    mode = enum("mode", "auto", ("auto", "image", "photo"))
    trace = enum("trace", "off", ("off", "color", "pixel"))
    order = enum("samsung_order", "ink-top", ("ink-top", "source"))
    pages = values.get("pages", "all")
    if not isinstance(pages, str) or not 1 <= len(pages) <= 256:
        raise _error("invalid_option", "Use bounded page numbers such as 1,3-5.")
    pages = pages.strip().lower()
    if not pages:
        raise _error("invalid_option", "Use bounded page numbers such as 1,3-5.")
    raw_corners = values.get("corners")
    corners = None
    if raw_corners is not None:
        if not isinstance(raw_corners, (list, tuple)) or len(raw_corners) != 4 or any(
            not isinstance(point, (list, tuple)) or len(point) != 2
            or any(type(c) not in (int, float) or not 0 <= c <= 16_384 for c in point)
            for point in raw_corners
        ):
            raise _error("invalid_option", "Specify four oriented source-pixel coordinates.")
        corners = [tuple(map(float, point)) for point in raw_corners]
    if process and ((corners and full_page) or ((corners or full_page) and mode == "image")):
        raise _error("invalid_option", "Manual corners and whole-page lighting apply only to paper photos.")
    return Options(pages=pages, mode=mode, quality=quality, corners=corners,
                   full_page=full_page, trace=trace, samsung_order=order), process


def _target_path(output_path: str | Path, *, suffix: str = ".docx") -> Path:
    try:
        selected = Path(output_path)
        if selected.suffix.lower() != suffix or re.search(r'[<>:"|?*\x00-\x1f]', selected.name):
            raise ValueError
        parent = selected.parent.resolve(strict=True)
        if not parent.is_dir():
            raise ValueError
        path = parent / selected.name
    except (TypeError, OSError, ValueError) as exc:
        raise _error("invalid_output", f"Choose a {suffix[1:].upper()} filename in an existing folder.") from exc
    if os.path.lexists(path):
        raise _error("output_exists", "A file already exists at the chosen destination.")
    return path


def _snapshot(source: Path, local: Path, remaining: int) -> int:
    _file_size(source)
    try:
        with source.open("rb") as raw, local.open("xb") as out:
            before = os.fstat(raw.fileno())
            if not stat.S_ISREG(before.st_mode):
                raise _error("input_unreadable", "The input is not a regular local file.")
            size = 0
            while chunk := raw.read(1024 * 1024):
                size += len(chunk)
                if size > min(_MAX_SOURCE_BYTES, remaining):
                    raise _error("limits_exceeded", "Source data exceeds the conversion budget.")
                out.write(chunk)
            after = os.fstat(raw.fileno())
            if size != before.st_size or (before.st_size, before.st_mtime_ns) != (after.st_size, after.st_mtime_ns):
                raise _error("input_changed", "An input changed while it was being read.")
    except (OSError, ValueError) as exc:
        if isinstance(exc, NoteConversionError):
            raise
        raise _error("input_unreadable", "Could not stage a selected note file.") from exc
    return size


class _BoundedPng(io.BytesIO):
    def write(self, data):
        if self.tell() + len(data) > MAX_ARCHIVE_BYTES:
            raise _error("limits_exceeded", "Encoded image exceeds the conversion budget.")
        return super().write(data)


def _encode_png(image, info, *, size=None) -> bytes:
    from PIL import Image

    metadata = {key: info[key] for key in ("icc_profile", "dpi") if info.get(key)}
    transparency = info.get("transparency")
    if image.mode in ("I;16B", "I;16L", "I"):
        image = image.convert("I;16")
    if image.mode not in ("1", "L", "LA", "P", "RGB", "RGBA", "I;16"):
        image = image.convert("RGBA" if "A" in image.getbands() else "RGB")
    if size is not None and image.size != size:
        if transparency is not None or image.mode == "P":
            image = image.convert("RGBA")
            transparency = None
        elif image.mode == "1":
            image = image.convert("L")
        image = image.resize(size, Image.Resampling.LANCZOS)
    if transparency is not None and image.mode not in ("RGBA", "LA"):
        metadata["transparency"] = transparency
    with _BoundedPng() as out:
        image.save(out, format="PNG", **metadata)
        return out.getvalue()


def _write_photos(
    writer: AlbumWriter, paths: list[Path], options: Options, process: bool, work: Path, warn,
) -> list[int]:
    if process and options.corners and len(paths) > 1:
        raise _error("invalid_option", "Manual corners require a single photo.")
    source_pages = []
    for source in paths:
        frames = raster_frames(source, options, lambda _message: None, process=process)
        with closing(frames):
            for n, frame, info, keep_extension in frames:
                vector = None
                if keep_extension:
                    pixels, extension, size = source.read_bytes(), keep_extension, frame.size
                else:
                    size = dimensions(*frame.size, options) if process else frame.size
                    pixels, extension = _encode_png(frame, info, size=size), "png"
                    if not process:
                        warn("image_reencoded_for_docx")
                if process and options.trace != "off":
                    from .inkimage.lib.trace import trace_bitmap

                    vector_path = work / "traced.svg"
                    trace_bitmap(frame, vector_path, options, options.trace, lambda _message: None)
                    vector = safe_vector(vector_path.read_bytes())
                    vector_path.unlink()
                writer.add_page(pixels, extension, *size, vector=vector)
                source_pages.append(n)
    return source_pages


def _native_log(warn):
    def log(message: str) -> None:
        if any(marker in message for marker in ("提示", "兼容性", "未经验证", "未找到")):
            warn("native_approximation")

    return log


def _write_native(writer: AlbumWriter, kind, path, options, work, warn):
    from PIL import Image

    log = _native_log(warn)
    if kind == "pdf":
        pages = convert_pdf(path, work, options)
    elif kind == "huawei":
        from .inkimage.lib.huawei import convert_huawei

        pages = convert_huawei(path, work, options, log)
    elif kind == "onenote":
        from .inkimage.lib.onenote import convert_one

        warn("onenote_layout_approximate")
        pages = convert_one(path, work, options, log)
    else:
        from .inkimage.lib.samsung import convert_samsung

        pages = convert_samsung(path, work, options, log, program=samsung_program())
    source_pages = []
    with closing(pages):
        for rendered in pages:
            if kind == "samsung":
                n, _, svg = rendered
                raster = None
            else:
                n, svg, raster = rendered
            if raster is None:
                vector, bitmap = vector_and_bitmap(svg.read_bytes(), options)
            else:
                vector, bitmap = safe_vector(svg.read_bytes()), raster.read_bytes()
            with Image.open(io.BytesIO(bitmap), formats=["PNG"]) as image:
                validate_dimensions(*image.size)
                image.load()
                writer.add_page(bitmap, "png", *image.size, vector=vector)
                source_pages.append(n)
    return source_pages


def convert_notes(
    paths: Sequence[str | Path], output_path: str | Path, options: Mapping[str, Any] | None = None,
) -> dict[str, Any]:
    """Convert selected inputs into one atomically published, non-overwriting DOCX."""
    sources, (opts, process) = _paths(paths), _options(options)
    target = _target_path(output_path)
    warnings: dict[str, None] = {}

    def warn(code: str) -> None:
        warnings[code] = None

    try:
        with tempfile.TemporaryDirectory(
            prefix=".yichen-note-", dir=target.parent, ignore_cleanup_errors=True,
        ) as scratch:
            work = Path(scratch)
            local = [work / f"input-{n:04d}.bin" for n in range(1, len(sources) + 1)]
            remaining = MAX_ARCHIVE_BYTES
            for source, snapshot in zip(sources, local, strict=True):
                remaining -= _snapshot(source, snapshot, remaining)
            status = _inspect(local)
            if not status["supported"]:
                raise _error(status["reason"], "The selected note input cannot be converted.")
            kind = status["kind"]
            if process and kind != "image":
                raise _error("invalid_option", "Photo processing requires image inputs.")
            written = work / "album.docx"
            with written.open("xb") as stream:
                with zipfile.ZipFile(stream, mode="w", compression=zipfile.ZIP_DEFLATED, compresslevel=3) as archive:
                    writer = AlbumWriter(archive)
                    if kind == "image":
                        source_pages = _write_photos(writer, local, opts, process, work, warn)
                    else:
                        source_pages = _write_native(writer, kind, local[0], opts, work, warn)
                    writer.finish()
                stream.flush()
                os.fsync(stream.fileno())
            publish_new_file(written, target)
            result = {
                "kind": kind, "format": "docx", "output_path": str(target),
                "page_count": writer.count, "processed_photos": process, "warnings": list(warnings),
                **({"source_pages": source_pages} if len(sources) == 1 else {}),
            }
    except FileExistsError as exc:
        raise _error("output_exists", "A file already exists at the chosen destination.") from exc
    except NoteConversionError:
        raise
    except Exception as exc:
        raise _error("render_failed", "Could not render and save the entire note.") from exc
    return result


_FULL_PAGE = (0.0, 0.0, 1.0, 1.0)
_MIN_REGION_PERCENT = 0.01


def _page_region(page, box, max_edge):
    if type(page) is not int or not 1 <= page <= MAX_PAGES or type(max_edge) is not int or not 64 <= max_edge <= 4096:
        raise _error("invalid_option", "Invalid preview page number or size.")
    if box is None:
        return _FULL_PAGE
    if (not isinstance(box, (list, tuple)) or len(box) != 4
            or any(type(v) not in (int, float) or not 0 <= v <= 100 for v in box)):
        raise _error("invalid_option", "Use four page coordinates between 0 and 100 percent.")
    left, top, right, bottom = box
    # Bound page-to-crop magnification before native renderers convert the
    # viewport transform to floating-point device coordinates.
    if left + _MIN_REGION_PERCENT > right or top + _MIN_REGION_PERCENT > bottom:
        raise _error("invalid_option", "Use a page region at least 0.01 percentage points wide and high.")
    return tuple(v / 100 for v in box)


def _pdf_page_bitmap(page, region, max_edge):
    rect = page.rect
    whole = fit_preview_size(rect.width, rect.height, max_edge)
    if region == _FULL_PAGE:
        return render_pdf_png(page, whole)
    left, top, right, bottom = region
    clip = require("pymupdf").Rect(rect.x0 + rect.width * left, rect.y0 + rect.height * top,
                                   rect.x0 + rect.width * right, rect.y0 + rect.height * bottom)
    size = fit_preview_size(clip.width, clip.height, max_edge)
    return render_pdf_png(page, size, clip=clip)


def _load_note_page(path, page, region, max_edge, *, work=None, prefer_vector=True):
    warnings = {}
    log = _native_log(lambda code: warnings.setdefault(code, None))
    try:
        local = Path(path).resolve()
        size = _file_size(local, limit=_MAX_ALBUM_BYTES)
        with local.open("rb") as source:
            head = source.read(1024)
        kind, blocked = _route(head, local, allow_album=True)
        if blocked:
            raise _error(blocked, "The selected format does not expose readable note pages.")
        if kind != "album" and size > _MAX_SOURCE_BYTES:
            raise _error("limits_exceeded", "A source file exceeds the local input limit.")
        rendered_from = "vector"
        if kind == "album":
            from PIL import Image

            with zipfile.ZipFile(local) as archive:
                _safe_archive(archive)
                parts = album_page_parts(archive)
                total = len(parts)
                if page > total:
                    raise _error("invalid_option", "Selected page number is outside the album.")
                bitmap, vector = parts[page - 1]
                data = (render_vector_preview(archive.read(vector), region, max_edge, keep_traced_bitmap=True)
                        if prefer_vector and vector else None)
                if data is None:
                    with Image.open(io.BytesIO(archive.read(bitmap)),
                                    formats=["PNG" if bitmap.endswith(".png") else "JPEG"]) as image:
                        data = _preview_bitmap(image, region, max_edge)
                    rendered_from = "bitmap"
        elif kind == "pdf":
            with require("pymupdf").open(local, filetype="pdf") as doc:
                if doc.needs_pass:
                    raise _error("encrypted_input", "PDF requires a password.")
                total = len(doc)
                page_numbers(str(page), total)
                data = _pdf_page_bitmap(doc[page - 1], region, max_edge)
        elif kind == "image":
            with open_image(local) as image:
                total = getattr(image, "n_frames", 1)
                page_numbers(str(page), total)
                image.seek(page - 1)
                data = _preview_bitmap(image, region, max_edge)
            rendered_from = "bitmap"
        elif kind == "huawei":
            from .inkimage.lib.huawei import huawei_pages

            with closing(huawei_pages(local, str(page), log)) as pages:
                _, total, source = next(pages)
                data = _pdf_page_bitmap(source, region, max_edge)
        elif kind == "onenote":
            from .inkimage.lib.onenote import onenote_pages

            warnings["onenote_layout_approximate"] = None
            with closing(onenote_pages(local, str(page), log)) as pages:
                _, total, value = next(pages)
                data = render_vector_preview(value, region, max_edge)
        elif kind == "samsung":
            from .inkimage.lib.samsung import convert_samsung

            with tempfile.TemporaryDirectory(prefix=".yichen-note-page-", dir=work, ignore_cleanup_errors=True) as scratch:
                pages = convert_samsung(local, Path(scratch), Options(pages=str(page)), log, program=samsung_program())
                with closing(pages):
                    _, total, vector = next(pages)
                    data = render_vector_preview(vector.read_bytes(), region, max_edge)
        else:
            raise _error("unsupported_format", "The selected format does not expose readable note pages.")
        return data, {"kind": kind, "page_count": total, "rendered_from": rendered_from, "warnings": list(warnings)}
    except NoteConversionError:
        raise
    except Exception as exc:
        raise _error("render_failed", "The requested note page could not be rendered.") from exc


def load_note_page(path: str | Path, page: int, *, max_edge: int = _DEFAULT_PAGE_EDGE, box=None) -> bytes:
    """Get bounded PNG bytes; an optional box is relative to the full source page."""
    region = _page_region(page, box, max_edge)
    # Preserve the original byte-only helper's full-album fallback behavior.
    return _load_note_page(path, page, region, max_edge, prefer_vector=box is not None)[0]


def write_note_page(path: str | Path, page: int, output_path: str | Path, *, box=None) -> dict[str, Any]:
    """Render one page from a host-staged source into a fresh, private PNG."""
    region = _page_region(page, box, _DEFAULT_PAGE_EDGE)
    target = _target_path(output_path, suffix=".png")
    data, receipt = _load_note_page(path, page, region, _DEFAULT_PAGE_EDGE, work=target.parent)
    if len(data) > _PAGE_IMAGE_BYTES:
        raise _error("limits_exceeded", "The page image exceeds the attachment budget.")
    from PIL import Image

    try:
        with Image.open(io.BytesIO(data), formats=["PNG"]) as image:
            width, height = image.size
            if not 1 <= min(width, height) <= max(width, height) <= _DEFAULT_PAGE_EDGE:
                raise _error("limits_exceeded", "The page image exceeds the preview dimensions.")
        with tempfile.TemporaryDirectory(prefix=".yichen-note-page-", dir=target.parent) as scratch:
            staged = Path(scratch) / "page.png"
            staged.write_bytes(data)
            publish_new_file(staged, target)
    except FileExistsError as exc:
        raise _error("output_exists", "A file already exists at the chosen destination.") from exc
    except OSError as exc:
        raise _error("render_failed", "Could not save the requested note page.") from exc
    return {"status": "page_rendered", "format": "png", **receipt,
            "page": page, "box": list(box) if box is not None else None, "width": width, "height": height}


def _preview_bitmap(image, region, max_edge: int) -> bytes:
    validate_dimensions(*image.size)
    info = image.info
    if region != _FULL_PAGE:
        left, top, right, bottom = region
        image = image.crop((math.floor(left * image.width), math.floor(top * image.height),
                            math.ceil(right * image.width), math.ceil(bottom * image.height)))
    scale = min(1, max_edge / max(image.size))
    size = tuple(max(1, round(side * scale)) for side in image.size)
    return _encode_png(image, info, size=size)
