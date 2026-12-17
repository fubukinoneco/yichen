"""Stable image identities, independent of captions and rendered view offsets."""

import json
import re
import stat

from .storage import ordinary


IMAGE_PAGE_BYTES = 256 * 1024
MAX_IMAGE_BYTES = 32 * 1024 * 1024
MAX_VISION_BYTES = 1_310_720
IMAGE_MIMES = {"png": "image/png", "jpeg": "image/jpeg", "jpg": "image/jpeg",
               "gif": "image/gif", "webp": "image/webp"}
_ASSET = re.compile(r"assets/([0-9a-f]{64})\.([a-z0-9]{1,7})\Z")
RENDITION_FIELDS = {"source_sha256", "source_size_bytes", "source_width", "source_height",
                    "width", "height", "orientation", "method"}


def image_metadata(path):
    if not isinstance(path, str) or (match := _ASSET.fullmatch(path)) is None:
        raise ValueError("invalid material image reference")
    return match[1], IMAGE_MIMES.get(match[2])


def rendition_receipt_path(material, digest):
    return material / "visual-renditions" / f"{digest}.json"


def checked_image_file(material, path, size, limit):
    if not stat.S_ISDIR(ordinary(material / "assets").st_mode):
        raise ValueError("material image directory unavailable")
    info = ordinary(material / path)
    if not stat.S_ISREG(info.st_mode) or info.st_nlink != 1 or not 0 < info.st_size == size <= limit:
        raise ValueError("material image exceeds the byte limit or is unavailable")
    return info


def prepared_rendition(material, path, original_size):
    source_sha, original_mime = image_metadata(path)
    if original_mime is None or not MAX_VISION_BYTES < original_size <= MAX_IMAGE_BYTES:
        raise ValueError("unsupported original image")
    checked_image_file(material, path, original_size, MAX_IMAGE_BYTES)
    receipt_path = rendition_receipt_path(material, source_sha)
    if not stat.S_ISDIR(ordinary(receipt_path.parent).st_mode):
        raise ValueError("no usable visual rendition")
    info = ordinary(receipt_path)
    if not stat.S_ISREG(info.st_mode) or info.st_nlink != 1 or not 0 < info.st_size <= 4096:
        raise ValueError("invalid visual rendition receipt")
    receipt = json.loads(receipt_path.read_bytes())
    if not isinstance(receipt, dict) or receipt.keys() != {"relative_path", "size_bytes", "visual_rendition"}:
        raise ValueError("invalid visual rendition receipt")
    digest, mime = image_metadata(receipt["relative_path"])
    rendition = receipt["visual_rendition"]
    if (rendition.keys() != RENDITION_FIELDS or rendition["source_sha256"] != source_sha
            or rendition["source_size_bytes"] != original_size or digest == source_sha
            or (rendition["method"], mime) not in {("scale_png", "image/png"), ("scale_jpeg", "image/jpeg")}
            or any(type(rendition[k]) is not int or rendition[k] <= 0 for k in
                   ("source_width", "source_height", "width", "height", "orientation"))
            or rendition["orientation"] > 8 or max(rendition["width"], rendition["height"]) > 4096):
        raise ValueError("invalid visual rendition receipt")
    checked_image_file(material, receipt["relative_path"], receipt["size_bytes"], MAX_VISION_BYTES)
    return receipt


def image_attachment(material, block, number):
    path = block["path"]
    source_sha, mime = image_metadata(path)
    if mime is None:
        raise ValueError("image format is not supported by the visual reader")
    if block["size"] > MAX_VISION_BYTES:
        receipt = prepared_rendition(material, path, block["size"])
        digest, mime = image_metadata(receipt["relative_path"])
        return {**receipt, "attachment_ref": f"database-image:{number}:{source_sha}:{digest}", "sha256": digest,
                "mime_type": mime, "inline": True, "source_relative_path": path}
    info = checked_image_file(material, path, block["size"], MAX_VISION_BYTES)
    # The native artifact publisher verifies these actual bytes before dispatch.
    return {"attachment_ref": f"database-image:{number}:{source_sha}", "sha256": source_sha, "mime_type": mime,
            "size_bytes": info.st_size, "relative_path": path, "inline": True}
