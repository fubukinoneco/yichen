"""Make bounded, uncropped model renditions without altering published image assets."""

import hashlib
import io

from . import db_materials
from .db_images import (MAX_IMAGE_BYTES, MAX_VISION_BYTES, checked_image_file, image_metadata, prepared_rendition,
                        rendition_receipt_path)
from .storage import atomic_bytes, atomic_json


_MAX_ORIGINAL_PIXELS = 40_000_000
_MAX_MODEL_EDGE = 4096


class _EncodingTooLarge(ValueError):
    pass


class _BoundedImage(io.BytesIO):
    def write(self, payload):
        if self.tell() + len(payload) > MAX_VISION_BYTES:
            raise _EncodingTooLarge()
        return super().write(payload)


def _variants(image, jpeg):
    from PIL import Image

    long_edge = max(image.size)
    short_edge = min(image.size)
    minimum = .55 if jpeg else .75
    for fraction in sorted({min(f, _MAX_MODEL_EDGE / long_edge) for f in (1.0, .87, .75, .65, .55)}, reverse=True):
        if fraction < minimum:
            break
        size = tuple(max(1, round(axis * fraction)) for axis in image.size)
        if min(size) < min(512, short_edge):
            continue
        yield image if size == image.size else image.resize(size, Image.Resampling.LANCZOS)


def _encode(candidate, jpeg):
    with _BoundedImage() as out:
        if jpeg:
            # Full chroma sampling preserves small, high-contrast features better.
            candidate.save(out, format="JPEG", quality=92, subsampling=0)
        else:
            candidate.save(out, format="PNG", compress_level=6)
        return out.getvalue()


def _render(source, mime):
    from PIL import Image, ImageOps

    jpeg = mime == "image/jpeg"
    expected = {"image/jpeg": "JPEG", "image/png": "PNG", "image/webp": "WEBP", "image/gif": "GIF"}[mime]
    try:
        opened = Image.open(source)
    except Image.DecompressionBombError as error:
        raise ValueError("source exceeds the source pixel budget") from error
    with opened as original:
        width, height = original.size
        if (original.format != expected or not 0 < width * height <= _MAX_ORIGINAL_PIXELS
                or getattr(original, "is_animated", False)):
            raise ValueError("unsupported image geometry or animation")
        orientation = original.getexif().get(274, 1)
        if type(orientation) is not int or not 1 <= orientation <= 8:
            raise ValueError("invalid image orientation")
        mode = "RGBA" if not jpeg and ("A" in original.getbands() or "transparency" in original.info) else "RGB"
        with ImageOps.exif_transpose(original) as upright, upright.convert(mode) as raster:
            # The actual pixels are canonical; do not carry original private EXIF or other metadata.
            raster.info.clear()
            for candidate in _variants(raster, jpeg):
                try:
                    data = _encode(candidate, jpeg)
                    return data, {
                        "source_width": width, "source_height": height, "orientation": orientation,
                        "width": candidate.width, "height": candidate.height,
                        "method": "scale_jpeg" if jpeg else "scale_png",
                    }
                except (_EncodingTooLarge, OSError):
                    continue
                finally:
                    if candidate is not raster:
                        candidate.close()
    raise ValueError("no legible full-frame rendition fits the visual budget")


def prepare_visual_renditions(material, require_running):
    manifest = db_materials.read_manifest(material)
    if manifest["source_format"] == ".txt":
        return
    seen = set()
    for index, unit in enumerate(manifest["units"]):
        require_running()
        if unit.get("image_count") == 0:
            continue
        row, = db_materials.read_units(material, start=index, limit=1, manifest=manifest)
        for block in row["blocks"]:
            if block["type"] != "image":
                continue
            ensure_visual_rendition(material, block, require_running, seen)


def ensure_visual_rendition(material, block, require_running, seen=None):
    size, path = block["size"], block["path"]
    digest, mime = image_metadata(path)
    if (not MAX_VISION_BYTES < size <= MAX_IMAGE_BYTES or mime is None
            or seen is not None and digest in seen):
        return
    if seen is not None:
        seen.add(digest)
    require_running()
    try:
        prepared_rendition(material, path, size)
    except (AttributeError, OSError, ValueError, KeyError, TypeError):
        try:
            checked_image_file(material, path, size, MAX_IMAGE_BYTES)
            data, details = _render(material / path, mime)
        except (ImportError, OSError, ValueError, KeyError):
            # Material is still complete. The model gate reports the exact
            # unsupported source when it asks to see the picture.
            return
        require_running()
        visual_sha = hashlib.sha256(data).hexdigest()
        ext = "jpg" if details["method"] == "scale_jpeg" else "png"
        relative = f"assets/{visual_sha}.{ext}"
        atomic_bytes(material / relative, data)
        atomic_json(rendition_receipt_path(material, digest), {
            "relative_path": relative, "size_bytes": len(data),
            "visual_rendition": details | {"source_sha256": digest, "source_size_bytes": size},
        })
