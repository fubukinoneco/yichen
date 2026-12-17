"""Native note attachment routing hints, not format or authorization evidence."""

from pathlib import PureWindowsPath


NATIVE_NOTE_SIGNATURE = "native_note_signature"
NATIVE_NOTE_RANGE_BYTES = 1024 * 1024
NOTE_ATTACHMENT_CAPABILITY = "beichen.notes.inspect"
NOTE_ATTACHMENT_READER = (
    "For a note export use beichen.notes.inspect with sources[].attachment_id. "
    "The name is only a hint; inspect checks the actual format."
)


def possible_vendor_note(filename: str | None) -> bool:
    return PureWindowsPath(filename or "").suffix.lower() in {".sdocx", ".hinote", ".one"}
