"""Prepare durable, ordered reading material from an owner-staged source."""

from __future__ import annotations

import hashlib
import html
import json
import os
import re
import shutil
import stat
import tempfile
import xml.etree.ElementTree as ET
import zipfile
from collections.abc import Callable, Iterator
from contextlib import contextmanager
from pathlib import Path, PurePosixPath
from typing import BinaryIO

from .db_material_common import Document, MaterialError, Picture, Text, Unit, uses_source_separators
from .db_material_convert import converted_source
from .db_material_pdf import OcrPage, pdf_document
from .db_material_text import TXT_READER_REVISION, epub_document, plain_document, word_document


SUPPORTED_EXTENSIONS = frozenset({".docx", ".pdf", ".txt", ".mobi", ".epub", ".azw3", ".wps", ".doc"})
MATERIAL_SCHEMA = 1
READING_FILENAME = "material.md"
_MANIFEST = "manifest.json"
_CHECKPOINT = "checkpoint.json"
_HEX = re.compile(r"[0-9a-f]{64}\Z")
_ASSET_PATH = re.compile(r"assets/([0-9a-f]{64})\.[a-z0-9]{1,7}\Z")
_IMAGE_SUFFIXES = {".png", ".jpg", ".jpeg", ".jp2", ".gif", ".webp", ".tif", ".tiff", ".bmp", ".svg", ".emf", ".wmf", ".ico", ".avif", ".heic"}


def _json_bytes(data: dict) -> bytes:
    return (json.dumps(data, ensure_ascii=False, separators=(",", ":"), allow_nan=False) + "\n").encode("utf-8")


def _read_json(path: Path) -> dict:
    value = json.loads(path.read_bytes())
    if not isinstance(value, dict):
        raise MaterialError("material_unreadable", f"Not a material record: {path.name}")
    return value


@contextmanager
def _atomic_file(path: Path) -> Iterator[BinaryIO]:
    path.parent.mkdir(parents=True, exist_ok=True)
    with tempfile.NamedTemporaryFile(dir=path.parent, prefix=f".{path.name}-", suffix=".tmp", delete=False) as handle:
        staged = Path(handle.name)
        try:
            yield handle
            handle.flush()
            os.fsync(handle.fileno())
        except BaseException:
            handle.close()
            staged.unlink(missing_ok=True)
            raise
    try:
        os.replace(staged, path)
    finally:
        staged.unlink(missing_ok=True)


def _atomic_bytes(path: Path, data: bytes) -> None:
    with _atomic_file(path) as handle:
        handle.write(data)


def _atomic_copy(source: Path, path: Path) -> None:
    with source.open("rb") as reader, _atomic_file(path) as writer:
        shutil.copyfileobj(reader, writer, length=1024 * 1024)


def _sha256(path: Path) -> str:
    with path.open("rb") as handle:
        return hashlib.file_digest(handle, "sha256").hexdigest()


def _unit_id(index: int) -> str:
    return f"u{index + 1:08d}"


def _unit_path(folder: Path, index: int) -> Path:
    return folder / "units" / f"{_unit_id(index)}.json"


def _progress_path(folder: Path) -> Path:
    return folder / _CHECKPOINT


def _reader_revision(source_format: str) -> int:
    return TXT_READER_REVISION if source_format.lower().lstrip(".") == "txt" else 1


def _checkpoint(folder: Path, digest: str, reader_revision: int) -> int:
    path = _progress_path(folder)
    if not path.is_file():
        return 0
    checkpoint = _read_json(path)
    count = checkpoint.get("completed")
    if (checkpoint.get("schema") != MATERIAL_SCHEMA or checkpoint.get("source_sha256") != digest
            or type(count) is not int or count < 0):
        raise MaterialError("material_checkpoint_mismatch", "The material checkpoint belongs to a different source or schema")
    return count if checkpoint.get("reader_revision", 1) == reader_revision else 0


def _save_checkpoint(folder: Path, digest: str, complete: int, reader_revision: int) -> None:
    state = {"schema": MATERIAL_SCHEMA, "source_sha256": digest, "completed": complete}
    if reader_revision != 1:
        state["reader_revision"] = reader_revision
    _atomic_bytes(_progress_path(folder), _json_bytes(state))


def _picture_suffix(picture: Picture, content: bytes) -> str:
    suffix = picture.suffix.lower()
    if suffix in _IMAGE_SUFFIXES:
        return suffix
    if content.startswith(b"\x89PNG\r\n\x1a\n"):
        return ".png"
    if content.startswith(b"\xff\xd8\xff"):
        return ".jpg"
    if content.startswith((b"GIF87a", b"GIF89a")):
        return ".gif"
    return ".bin"


def _pdf_asset_matches(folder: Path, name: str, size: int, checked: set[tuple[str, int]]) -> bool:
    key = (name, size)
    if key not in checked:
        path = folder / name
        try:
            if (not path.is_file() or path.stat().st_size != size
                    or _sha256(path) != _ASSET_PATH.fullmatch(name)[1]):
                return False
        except FileNotFoundError:
            return False
        checked.add(key)
    return True


def _commit_unit(folder: Path, index: int, unit: Unit, *, pdf_assets: set[tuple[str, int]] | None = None) -> None:
    material: list[dict] = []
    for block in unit.blocks:
        if isinstance(block, Text):
            text = {"type": "text", "role": block.role, "text": block.text}
            if block.level is not None:
                text["level"] = block.level
            material.append(text)
            continue
        content = block.data() if callable(block.data) else block.data
        if not content:
            raise MaterialError("material_image_missing", f"A figure in {unit.source_label} has no image data")
        digest = hashlib.sha256(content).hexdigest()
        relative = f"assets/{digest}{_picture_suffix(block, content)}"
        path = folder / relative
        size = len(content)
        present = (path.is_file() and path.stat().st_size == size if pdf_assets is None
                   else _pdf_asset_matches(folder, relative, size, pdf_assets))
        if not present:
            _atomic_bytes(path, content)
            if pdf_assets is not None:
                pdf_assets.add((relative, size))
        picture = {"type": "image", "role": block.role, "path": relative, "alt": block.alt, "size": size}
        if block.region is not None:
            picture["region"] = block.region
        if block.source_ref:
            picture["source_part"] = block.source_ref
        material.append(picture)
    if not material:
        raise MaterialError("material_empty_unit", f"No readable text or image for {unit.source_label}")
    row = {"id": _unit_id(index), "order": index, "source_label": unit.source_label, "heading": unit.heading,
           "kind": unit.kind, "blocks": material, "warnings": list(unit.warnings), **unit.details}
    if pdf_assets is not None:
        _check_pdf_unit(row, index)
    _atomic_bytes(_unit_path(folder, index), _json_bytes(row))


def _check_unit(unit: dict, index: int) -> dict[str, int]:
    if unit.get("id") != _unit_id(index) or unit.get("order") != index or not unit.get("blocks"):
        raise MaterialError("material_unit_unreadable", f"Missing or invalid material unit {index + 1}")
    assets = {}
    for block in unit["blocks"]:
        if isinstance(block, dict) and block.get("type") == "image":
            path, size = block.get("path"), block.get("size")
            if isinstance(path, str) and _ASSET_PATH.fullmatch(path) and type(size) is int and size > 0:
                assets[path] = size
                continue
        if isinstance(block, dict) and block.get("type") == "text" and isinstance(block.get("text"), str):
            continue
        raise MaterialError("material_unit_unreadable", f"Invalid block in material unit {index + 1}")
    return assets


def _resume_count(folder: Path, complete: int) -> int:
    checked: set[str] = set()
    for index in range(complete):
        try:
            images = _check_unit(_read_json(_unit_path(folder, index)), index)
            for path, size in images.items():
                if path not in checked and (folder / path).stat().st_size != size:
                    return index
            checked.update(images)
        except (FileNotFoundError, ValueError, MaterialError):
            return index
    return complete


def _check_pdf_unit(row: dict, index: int) -> dict[str, int]:
    def invalid():
        return MaterialError("material_unit_unreadable", f"Invalid PDF page {index + 1}")

    if (not isinstance(row, dict) or type(row.get("page")) is not int or row["page"] != index + 1
            or type(row.get("order")) is not int or row.get("source_label") != f"Page {index + 1}"
            or row.get("kind") not in ("pdf_text", "pdf_ocr") or not isinstance(row.get("heading"), str)
            or not isinstance(row.get("blocks"), list) or not isinstance(row.get("warnings"), list)
            or any(not isinstance(warning, str) for warning in row["warnings"])):
        raise invalid()
    images = _check_unit(row, index)
    if row["kind"] == "pdf_ocr":
        ocr = row.get("ocr")
        scans = [block["path"] for block in row["blocks"]
                 if block["type"] == "image" and block.get("role") == "page_facsimile"]
        if (not isinstance(ocr, dict) or len(scans) != 1
                or ("source_sha256" in ocr and ocr["source_sha256"] != _ASSET_PATH.fullmatch(scans[0])[1])):
            raise invalid()
    return images


def _pdf_manifest_hashes(folder: Path, digest: str) -> list[str] | None:
    try:
        manifest = _read_json(folder / _MANIFEST)
    except (FileNotFoundError, ValueError, MaterialError):
        return None
    if manifest.get("source_sha256") not in (None, digest):
        raise MaterialError("material_source_changed", "The published material belongs to a different source")
    units = manifest.get("units")
    checksum = manifest.pop("material_sha256", None)
    if (manifest.get("schema") != MATERIAL_SCHEMA or manifest.get("source_sha256") != digest
            or manifest.get("source_format") != ".pdf" or not isinstance(units, list)
            or not all(isinstance(unit, dict) and isinstance(unit.get("sha256"), str)
                       and _HEX.fullmatch(unit["sha256"]) for unit in units)):
        return None
    try:
        return [unit["sha256"] for unit in units] if hashlib.sha256(_json_bytes(manifest)).hexdigest() == checksum else None
    except ValueError:
        return None


def _pdf_repairs(folder: Path, count: int, total: int, hashes: list[str] | None,
                 assets: set[tuple[str, int]], check_running: Callable[[], None] | None) -> set[int] | None:
    for name in ("units", "assets"):
        directory = folder / name
        try:
            if not _plain_local(directory) or not directory.is_dir():
                raise MaterialError("material_unreadable", f"Invalid material directory: {name}")
        except FileNotFoundError:
            pass
    if hashes is not None and len(hashes) != total:
        hashes = None
    repairs: set[int] = set()
    for index in range(count):
        if check_running is not None:
            check_running()
        try:
            payload = _unit_path(folder, index).read_bytes()
            if hashes is not None and hashlib.sha256(payload).hexdigest() != hashes[index]:
                repairs.add(index)
                continue
            images = _check_pdf_unit(json.loads(payload), index)
            if all(_pdf_asset_matches(folder, name, size, assets) for name, size in images.items()):
                continue
        except (FileNotFoundError, ValueError, MaterialError):
            pass
        repairs.add(index)
    reading = folder / READING_FILENAME
    if hashes is not None and count == total and not repairs and reading.is_file() and reading.stat().st_size:
        return None
    # Persist known holes before dropping their old manifest hashes. The checkpoint
    # remains the upper bound on reusable pages, even if this repair is interrupted.
    for index in repairs:
        _unit_path(folder, index).unlink(missing_ok=True)
    (folder / _MANIFEST).unlink(missing_ok=True)
    return repairs


def _source_label(value: str) -> str:
    return html.escape(" ".join(value.split()), quote=False)


def _write_reading_unit(writer: BinaryIO, row: dict, *, source_separators: bool = False) -> None:
    if source_separators:
        for block in row["blocks"]:
            writer.write(block["text"].encode("utf-8"))
        return
    writer.write(f"\n## {_source_label(row['source_label'])}\n\n".encode("utf-8"))
    for block in row["blocks"]:
        if block["type"] == "image":
            alt = _source_label(block.get("alt") or "Figure").replace("[", "\\[").replace("]", "\\]")
            text = f"![{alt}]({block['path']})"
        else:
            value = html.escape(block["text"], quote=False)
            text = f"### {value.strip()}" if block.get("level") else value
        writer.write((text + "\n\n").encode("utf-8"))


def _publish(folder: Path, source: Path, title: str, digest: str, total: int, layout: str | None,
             reader_revision: int) -> None:
    units: list[dict] = []
    warnings: list[str] = []
    checked: set[str] = set()
    source_separators = uses_source_separators(source.suffix.lower(), reader_revision)
    with _atomic_file(folder / READING_FILENAME) as writer:
        if not source_separators:
            writer.write(f"# {_source_label(title)}\n".encode("utf-8"))
        for index in range(total):
            unit_file = _unit_path(folder, index)
            payload = unit_file.read_bytes()
            row = json.loads(payload)
            images = _check_unit(row, index)
            for path, size in images.items():
                if path not in checked and (folder / path).stat().st_size != size:
                    raise MaterialError("material_image_missing", f"Missing image for {row['source_label']}")
            checked.update(images)
            meta = {key: row[key] for key in ("id", "order", "source_label", "heading", "kind")}
            if "heading_level" in row:
                meta["heading_level"] = row["heading_level"]
            meta.update(block_count=len(row["blocks"]), image_count=len(images), path=unit_file.relative_to(folder).as_posix(),
                        sha256=hashlib.sha256(payload).hexdigest())
            unit_warnings = row.get("warnings", [])
            if any(block.get("role") == "figure_reference" for block in row["blocks"]):
                unit_warnings.append("Some drawings or external images are described in the reading copy rather than rendered.")
            if unit_warnings:
                meta["warnings"] = unit_warnings
                warnings.extend(unit_warnings)
            units.append(meta)
            _write_reading_unit(writer, row, source_separators=source_separators)
    manifest = {"schema": MATERIAL_SCHEMA, "title": title, "source_name": source.name,
                "source_format": source.suffix.lower(), "source_sha256": digest,
                "reading_path": READING_FILENAME, "layout_path": layout, "units": units,
                "warnings": list(dict.fromkeys(warnings))}
    if reader_revision != 1:
        manifest["reader_revision"] = reader_revision
    manifest["material_sha256"] = hashlib.sha256(_json_bytes(manifest)).hexdigest()
    _atomic_bytes(folder / _MANIFEST, _json_bytes(manifest))


@contextmanager
def _document(source: Path, folder: Path, ocr_page: OcrPage | None, check_running=None) -> Iterator[tuple[Document, str | None]]:
    ext = source.suffix.lower()
    if ext == ".pdf":
        with pdf_document(source, folder, ocr_page) as document:
            yield document, None
        return
    if ext == ".txt":
        yield plain_document(source), None
        return
    converted = converted_source(source, folder, check_running=check_running)
    is_ebook = ext in {".epub", ".mobi", ".azw3"}
    with zipfile.ZipFile(converted) as archive:
        document = epub_document(archive) if is_ebook else word_document(archive)
        layout = "layout.epub" if is_ebook else "layout.docx"
        if not (folder / layout).is_file():
            _atomic_copy(converted, folder / layout)
        yield document, layout


def prepare(source: Path, material_dir: Path, *, ocr_page: OcrPage | None = None, bind_pdf_ocr=None,
            on_progress: Callable[[int, int], None] | None = None, source_title: str | None = None,
            source_sha256: str | None = None, check_running: Callable[[], None] | None = None) -> Path:
    """Publish complete material, reusing verified PDF pages or a non-PDF prefix."""
    source = Path(source).resolve(strict=True)
    folder = Path(material_dir).resolve()
    ext = source.suffix.lower()
    if ext not in SUPPORTED_EXTENSIONS:
        raise MaterialError("material_format_unsupported", f"Unsupported database format: {source.suffix or '(no extension)'}")
    source_sha = source_sha256 if source_sha256 is not None else _sha256(source)
    if not _HEX.fullmatch(source_sha):
        raise MaterialError("material_source_invalid", "The staged source digest is invalid")
    folder.mkdir(parents=True, exist_ok=True)
    is_pdf = ext == ".pdf"
    if not is_pdf and (folder / _MANIFEST).is_file():
        existing = read_manifest(folder)
        if existing["source_sha256"] != source_sha:
            raise MaterialError("material_source_changed", "The published material belongs to a different source")
        if on_progress is not None:
            on_progress(len(existing["units"]), len(existing["units"]))
        return folder
    hashes = _pdf_manifest_hashes(folder, source_sha) if is_pdf else None
    revision = _reader_revision(source.suffix)
    count = _checkpoint(folder, source_sha, revision)
    _save_checkpoint(folder, source_sha, count, revision)
    try:
        with _document(source, folder, ocr_page, check_running) as (document, layout):
            total = document.total
            if total < 1:
                raise MaterialError("material_empty", "The source contains no readable text or figures")
            if count > total:
                raise MaterialError("material_checkpoint_mismatch", "The checkpoint exceeds the document's reading units")
            pdf_assets = None
            if is_pdf:
                pdf_assets = set()
                repairs = _pdf_repairs(folder, count, total, hashes, pdf_assets, check_running)
                if repairs is None:
                    if on_progress is not None:
                        on_progress(total, total)
                    return folder
                complete = min(repairs, default=count)
                if bind_pdf_ocr is not None:
                    bind_pdf_ocr(document.scan_image, (i + 1 for i in range(complete, total)
                                                       if i >= count or i in repairs))
            else:
                repairs = set()
                complete = _resume_count(folder, count)
                if complete != count:
                    _save_checkpoint(folder, source_sha, complete, revision)
            if on_progress is not None:
                on_progress(complete, total)
            for index in range(complete, total):
                if check_running is not None:
                    check_running()
                if not is_pdf or index >= count or index in repairs:
                    unit = document.read(index)
                    if check_running is not None:
                        check_running()
                    _commit_unit(folder, index, unit, pdf_assets=pdf_assets)
                    if check_running is not None:
                        check_running()
                    if not is_pdf or index >= count:
                        _save_checkpoint(folder, source_sha, index + 1, revision)
                if on_progress is not None:
                    # The caller releases OCR by physical page number, not by the repair count.
                    on_progress(index + 1, total)
            title = (source_title or "").strip() or document.title.strip() or source.stem
            if check_running is not None:
                check_running()
            _publish(folder, source, title, source_sha, total, layout, revision)
    except (ET.ParseError, zipfile.BadZipFile, UnicodeDecodeError) as exc:
        raise MaterialError("material_document_unreadable", f"Could not read the staged {source.suffix} source: {exc}") from exc
    return folder


def read_manifest(material_dir: Path) -> dict:
    folder = Path(material_dir)
    path = folder / _MANIFEST
    if not path.is_file():
        raise MaterialError("material_not_ready", "No completed standard material is available")
    manifest = _read_json(path)
    if (manifest.get("schema") != MATERIAL_SCHEMA or not manifest.get("units")
            or not (folder / READING_FILENAME).is_file()):
        raise MaterialError("material_unreadable", "The completed material is missing or uses a different schema")
    return manifest


def read_units(material_dir: Path, start: int = 0, limit: int = 20, *, manifest: dict | None = None) -> list[dict]:
    if start < 0 or limit < 0:
        raise ValueError("Material windows are zero-based and non-negative")
    folder = Path(material_dir)
    total = len((manifest if manifest is not None else read_manifest(folder))["units"])
    return [_read_json(_unit_path(folder, index)) for index in range(start, min(start + limit, total))]


def _plain_local(path: Path) -> bool:
    for candidate in (path, *path.parents):
        info = candidate.lstat()
        if stat.S_ISLNK(info.st_mode) or getattr(info, "st_file_attributes", 0) & stat.FILE_ATTRIBUTE_REPARSE_POINT:
            return False
    return True


def restore_committed(source_material_dir: Path, material_dir: Path, *, source_sha256: str, source_format: str = "") -> None:
    """Import only the committed prefix from an explicitly authorized previous slot."""
    previous = Path(source_material_dir).absolute()
    target = Path(material_dir).resolve()
    marker = _progress_path(previous)
    revision = _reader_revision(source_format)
    if previous == target or not _HEX.fullmatch(source_sha256):
        return
    try:
        if not _plain_local(marker):
            return
        total = _checkpoint(previous, source_sha256, revision)
    except (FileNotFoundError, ValueError, MaterialError):
        return
    if not total or (target / _MANIFEST).is_file():
        return
    count = _checkpoint(target, source_sha256, revision)
    if count >= total:
        return
    target.mkdir(parents=True, exist_ok=True)
    verified: set[str] = set()
    for index in range(count, total):
        unit = _unit_path(previous, index)
        try:
            if not _plain_local(unit):
                return
            assets = _check_unit(_read_json(unit), index)
            missing = []
            for path, size in assets.items():
                if path in verified:
                    continue
                old_asset = previous / path
                expected = _ASSET_PATH.fullmatch(path)[1]
                if not _plain_local(old_asset) or old_asset.stat().st_size != size or _sha256(old_asset) != expected:
                    return
                missing.append(path)
        except (FileNotFoundError, ValueError, MaterialError):
            return
        for path in missing:
            _atomic_copy(previous / path, target / path)
        verified.update(missing)
        _atomic_copy(unit, _unit_path(target, index))
        _save_checkpoint(target, source_sha256, index + 1, revision)
