"""Timed source captions, kept distinct from coarse STT blocks."""

from __future__ import annotations

import html
import json
import math
import re

from .runtime import MediaToolError


def seconds(value: str) -> float:
    parts = value.replace(",", ".").split(":")
    if len(parts) not in {2, 3}:
        raise ValueError("invalid caption timestamp")
    result = 0.0
    for part in parts:
        result = result * 60 + float(part)
    return result


def parse_subtitles(raw: bytes, *, origin: str) -> list[dict]:
    if len(raw) > 8 * 1024 * 1024:
        raise MediaToolError("subtitle_size_limit", "Caption data exceeds 8 MiB.")
    try:
        text = raw.decode("utf-8-sig")
        rows: list[tuple[float, float, str]] = []
        if text.lstrip().startswith("{"):
            data = json.loads(text)
            if isinstance(data.get("body"), list):
                rows = [(float(item["from"]), float(item["to"]), str(item["content"])) for item in data["body"]]
            elif isinstance(data.get("events"), list):
                rows = [(float(item["tStartMs"]) / 1000,
                         (float(item["tStartMs"]) + float(item.get("dDurationMs", 0))) / 1000,
                         "".join(str(part.get("utf8", "")) for part in item.get("segs", [])))
                        for item in data["events"] if "tStartMs" in item and item.get("segs")]
        else:
            for block in re.split(r"\n\s*\n", text.replace("\r\n", "\n").replace("\r", "\n")):
                lines = block.splitlines()
                timing = next((i for i, line in enumerate(lines) if " --> " in line), None)
                if timing is None:
                    continue
                start, end = lines[timing].split(" --> ", 1)
                rows.append((seconds(start.strip()), seconds(end.split()[0]), "\n".join(lines[timing + 1:])))
        result = []
        for start, end, content in rows:
            content = html.unescape(re.sub(r"<[^>]*>", "", content)).strip()
            if not content:
                continue
            if not all(math.isfinite(item) for item in (start, end)) or start < 0 or end <= start:
                raise ValueError("invalid caption interval")
            result.append({"start_seconds": start, "end_seconds": end, "text": content,
                           "origin": origin, "timing_precision": "source_caption"})
        result.sort(key=lambda item: (item["start_seconds"], item["end_seconds"]))
        if len(result) > 100000:
            raise ValueError("too many captions")
        return result
    except (ValueError, KeyError, TypeError, UnicodeError, OverflowError) as exc:
        raise MediaToolError("subtitle_invalid", "Captions are not supported timed UTF-8 SRT, VTT, Bilibili JSON, or YouTube JSON3.") from exc
