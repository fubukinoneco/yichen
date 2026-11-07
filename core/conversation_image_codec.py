"""Bounded import-time image preparation for independent conversation libraries."""
from __future__ import annotations

from dataclasses import dataclass
from io import BytesIO
import math

from PIL import Image, ImageOps, UnidentifiedImageError


MAX_ORIGINAL_BYTES = 10 * 1024 * 1024
MAX_EDGE = 4096
MAX_STATIC_PIXELS = 16 * 1024 * 1024
MAX_ANIMATION_PIXELS = 64 * 1024 * 1024
MAX_FRAMES = 200
STATIC_EDGE, STATIC_BYTES = 512, 512 * 1024
ANIMATION_EDGE, ANIMATION_BYTES = 320, 1024 * 1024
_MIME = {"PNG": "image/png", "JPEG": "image/jpeg", "WEBP": "image/webp", "GIF": "image/gif", "BMP": "image/bmp"}


@dataclass(frozen=True)
class PreparedImage:
    original: bytes
    original_metadata: dict
    small: bytes | None
    small_metadata: dict | None
    small_error: str | None


def _dimensions(size):
    width, height = size
    if min(size) < 1 or max(size) > MAX_EDGE or width * height > MAX_STATIC_PIXELS:
        raise ValueError("image_dimensions_exceeded")


def _resize(image, edge):
    value = image.copy()
    value.thumbnail((edge, edge), Image.Resampling.LANCZOS)
    return value


def _metadata(data, kind, size, frames):
    return {"mime_type": _MIME[kind], "size_bytes": len(data), "width": size[0], "height": size[1], "frames": frames}


def _duration(value):
    if not isinstance(value, (int, float)) or not math.isfinite(value) or value < 0:
        raise ValueError("animation_duration_invalid")
    return value


def _decoded(data):
    try:
        with Image.open(BytesIO(data)) as source:
            kind = source.format
            if kind not in _MIME:
                raise ValueError("image_format_unsupported")
            _dimensions(source.size)
            count = int(getattr(source, "n_frames", 1))
            skip = 1 if kind == "PNG" and source.info.get("default_image") else 0
            count -= skip
            if count < 1 or count > MAX_FRAMES:
                raise ValueError("image_frame_limit_exceeded")
            if source.width * source.height * count > (MAX_ANIMATION_PIXELS if count > 1 else MAX_STATIC_PIXELS):
                raise ValueError("image_pixel_budget_exceeded")
            loop = source.info.get("loop")
            if loop is not None and (type(loop) is not int or not 0 <= loop <= 65535):
                raise ValueError("animation_loop_invalid")
            frames, durations, total = [], [], 0
            for index in range(skip, skip + count):
                source.seek(index)
                _dimensions(source.size)
                total += source.width * source.height
                if total > (MAX_ANIMATION_PIXELS if count > 1 else MAX_STATIC_PIXELS):
                    raise ValueError("image_pixel_budget_exceeded")
                source.load()
                oriented = ImageOps.exif_transpose(source) if count == 1 else source
                frames.append(_resize(oriented.convert("RGBA"), ANIMATION_EDGE if count > 1 else STATIC_EDGE))
                durations.append(_duration(source.info.get("duration", 0)))
            return kind, source.size, frames, durations, loop
    except (UnidentifiedImageError, OSError, EOFError, SyntaxError, Image.DecompressionBombError) as error:
        raise ValueError("image_decode_failed") from error


def _save_static(frame, byte_budget=STATIC_BYTES):
    transparent = frame.getchannel("A").getextrema()[0] < 255
    kind = "PNG" if transparent else "JPEG"
    for edge in (STATIC_EDGE, 384, 256, 128):
        sized = _resize(frame, edge)
        for quality in ((80, 65, 50) if kind == "JPEG" else (None,)):
            output = BytesIO()
            if kind == "PNG":
                sized.save(output, format=kind, optimize=True)
            else:
                sized.convert("RGB").save(output, format=kind, quality=quality, optimize=True)
            value = output.getvalue()
            if len(value) <= byte_budget:
                return value, _metadata(value, kind, sized.size, 1)
    raise ValueError("small_size_limit_exceeded")


def _gif_frame(frame, colors):
    # Reserve an explicit transparent palette entry; every frame is a fully
    # composited canvas, so disposal=2 preserves transparent moving regions.
    palette = frame.convert("RGB").quantize(colors=colors - 1, method=Image.Quantize.MEDIANCUT)
    entries = (palette.getpalette() or [])[:765]
    palette.putpalette(entries + [0] * (768 - len(entries)))
    palette.paste(255, mask=frame.getchannel("A").point(lambda alpha: 255 if alpha < 128 else 0))
    palette.info["transparency"] = 255
    return palette


def _save_animation(frames, durations, loop, original_kind, byte_budget=ANIMATION_BYTES):
    # GIF keeps GIF's centisecond timing and repeat semantics. WebP preserves
    # full alpha and millisecond timing for WebP/APNG sources.
    kind = "GIF" if original_kind == "GIF" else "WEBP"
    durations = [round(value) for value in durations]
    for edge in (ANIMATION_EDGE, 256, 192, 128, 96):
        sized = [_resize(frame, edge) for frame in frames]
        for quality in ((128, 64) if kind == "GIF" else (80, 60)):
            encoded = [_gif_frame(frame, quality) for frame in sized] if kind == "GIF" else sized
            options = {"save_all": True, "append_images": encoded[1:], "duration": durations}
            if loop is not None:
                options["loop"] = loop
            if kind == "GIF":
                options.update(disposal=2, transparency=255, optimize=False)
            else:
                options.update(quality=quality, method=4, exact=True)
            output = BytesIO()
            encoded[0].save(output, format=kind, **options)
            value = output.getvalue()
            if len(value) > byte_budget:
                continue
            with Image.open(BytesIO(value)) as check:
                count = getattr(check, "n_frames", 1)
                if count < 2 or check.info.get("loop") != loop:
                    raise ValueError("animation_metadata_not_preserved")
            return value, _metadata(value, kind, sized[0].size, count)
    raise ValueError("small_size_limit_exceeded")


def prepare_image(data: bytes) -> PreparedImage:
    """Validate once, retain exact original bytes, and prepare a reusable send copy.

    Invalid originals raise. A valid original whose small variant cannot be
    encoded remains importable with an explicit error, never a first-frame or
    silent original fallback.
    """
    if not isinstance(data, bytes) or not data or len(data) > MAX_ORIGINAL_BYTES:
        raise ValueError("image_size_invalid")
    kind, size, frames, durations, loop = _decoded(data)
    original = _metadata(data, kind, size, len(frames))
    edge, limit = (ANIMATION_EDGE, ANIMATION_BYTES) if len(frames) > 1 else (STATIC_EDGE, STATIC_BYTES)
    if kind != "BMP" and max(size) <= edge and len(data) <= limit:
        return PreparedImage(data, original, data, dict(original), None)
    try:
        budget = min(limit, len(data) - 1)
        small, metadata = (_save_animation(frames, durations, loop, kind, budget) if len(frames) > 1 else _save_static(frames[0], budget))
        return PreparedImage(data, original, small, metadata, None)
    except Exception as error:
        code = str(error) if isinstance(error, ValueError) and str(error).startswith(("small_", "animation_")) else "small_encode_failed"
        return PreparedImage(data, original, None, None, code)
