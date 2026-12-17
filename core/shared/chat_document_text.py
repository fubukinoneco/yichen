"""The bounded plain-document policy for a user's current conversation attachment."""

import mimetypes
from pathlib import PureWindowsPath


CHAT_TEXT_BYTES = 4 * 1024
_TYPES = {
    ".txt": ("text/plain",),
    ".md": ("text/markdown", "text/plain"),
    # Windows may register the CSV extension under Excel's MIME. The exact
    # .csv suffix, byte cap and strict text decoding still have to agree.
    ".csv": ("text/csv", "text/plain", "application/vnd.ms-excel"),
    ".tsv": ("text/tab-separated-values", "text/plain"),
    ".json": ("application/json", "text/plain"),
}


def conversation_filename_mime(name: str) -> str | None:
    """When the attachment owner only has a filename, don't depend on Windows file associations."""
    known = _TYPES.get(PureWindowsPath(name).suffix.lower())
    return known[0] if known else mimetypes.guess_type(name)[0]


def small_chat_document(name: str | None, mime: str | None, size: int | None) -> bool:
    return (type(size) is int and 0 < size <= CHAT_TEXT_BYTES
            and mime in _TYPES.get(PureWindowsPath(name or "").suffix.lower(), ()))


def decode_chat_document(raw: bytes, expected_size: int) -> str | None:
    if not 0 < len(raw) == expected_size <= CHAT_TEXT_BYTES:
        return None
    try:
        text = raw.decode("utf-8-sig")
    except UnicodeDecodeError:
        return None
    return text if not any((ord(c) < 32 and c not in "\r\n\t") or 127 <= ord(c) <= 159 for c in text) else None
