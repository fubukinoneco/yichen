"""Desktop transport for the shared mechanical converter, not a model tool."""
from __future__ import annotations

import json
import sys
from pathlib import Path


def main(argv: list[str]) -> int:
    from core.shared.note_conversion import NoteConversionError, convert_notes, inspect_notes, write_note_page

    if len(argv) != 1:
        return 2
    action = None
    try:
        if argv[0] == "-":
            request = json.loads(sys.stdin.buffer.read(1024 * 1024 + 1))
        else:
            with Path(argv[0]).open(encoding="utf-8") as handle:
                request = json.load(handle)
        paths = [Path(path) for path in request["inputs"]]
        action = request["action"]
        if action == "inspect":
            result = inspect_notes(paths, allow_album=(request.get("options", {}).get("allow_album") is True))
        elif action == "convert":
            result = convert_notes(paths, Path(request["output"]), request["options"])
        elif action == "read_page":
            options = request["options"]
            if len(paths) != 1 or set(options) - {"page", "box"} or "page" not in options:
                return 2
            result = write_note_page(paths[0], options["page"], Path(request["output"]), box=options.get("box"))
        else:
            return 2
        print(json.dumps(result, ensure_ascii=True))
    except NoteConversionError as exc:
        if action == "read_page":
            print(json.dumps({"error": exc.code}, ensure_ascii=True))
        codes = {"runtime_unavailable": 3, "invalid_option": 4, "limits_exceeded": 5}
        return codes.get(exc.code, 1)
    except Exception:
        # Do not propagate filesystem details across the webview boundary.
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
