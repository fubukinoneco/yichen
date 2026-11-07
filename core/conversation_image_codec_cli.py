"""One-shot codec for a directory exclusively prepared by the native owner."""
from __future__ import annotations

import argparse
import hashlib
import json
from pathlib import Path
import stat

from .conversation_image_codec import MAX_ORIGINAL_BYTES, prepare_image


def prepare_directory(directory: Path) -> dict:
    if not directory.is_absolute() or not stat.S_ISDIR(directory.lstat().st_mode):
        raise ValueError("image_directory_invalid")
    source = directory / "input"
    info = source.lstat()
    if not stat.S_ISREG(info.st_mode) or not 0 < info.st_size <= MAX_ORIGINAL_BYTES:
        raise ValueError("image_size_invalid")
    with source.open("rb") as stream:
        data = stream.read(MAX_ORIGINAL_BYTES + 1)
    prepared = prepare_image(data)
    original_sha256 = hashlib.sha256(prepared.original).hexdigest()

    def describe(metadata: dict, sha256: str) -> dict:
        return {
            "mime_type": metadata["mime_type"],
            "size_bytes": metadata["size_bytes"],
            "width": metadata["width"],
            "height": metadata["height"],
            "animated": metadata["frames"] > 1,
            "sha256": sha256,
        }

    small = None
    if prepared.small is not None:
        small_sha256 = (
            original_sha256 if prepared.small is prepared.original
            else hashlib.sha256(prepared.small).hexdigest()
        )
        with (directory / "small").open("xb") as output:
            output.write(prepared.small)
        small = describe(prepared.small_metadata, small_sha256)
    return {
        "version": 1,
        "original": describe(prepared.original_metadata, original_sha256),
        "small": small,
        "small_error": prepared.small_error,
    }


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--directory", required=True, type=Path)
    arguments = parser.parse_args(argv)
    try:
        result = prepare_directory(arguments.directory)
    except ValueError as error:
        result = {"error": str(error)}
    except OSError:
        result = {"error": "image_io_failed"}
    print(json.dumps(result, ensure_ascii=True, separators=(",", ":")))
    return 1 if "error" in result else 0


if __name__ == "__main__":
    raise SystemExit(main())
