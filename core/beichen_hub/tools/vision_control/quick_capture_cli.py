from __future__ import annotations

import argparse
import json
import math
import sys
import time
from pathlib import Path

if __package__:
    from .cache import (
        CACHE_DIR,
        DEFAULT_CACHE_FILES,
        DEFAULT_CLEANUP_COUNT,
        MAX_CACHE_FILES,
        capture_and_cache,
    )
    from .screen_capture import capture_target_png
    from .targets import (
        VisionCaptureTargetUnavailableError,
        capture_target_available,
        enumerate_capture_targets,
    )
else:
    sys.path.insert(0, str(Path(__file__).resolve().parent.parent))
    from vision_control.cache import (
        CACHE_DIR,
        DEFAULT_CACHE_FILES,
        DEFAULT_CLEANUP_COUNT,
        MAX_CACHE_FILES,
        capture_and_cache,
    )
    from vision_control.screen_capture import capture_target_png
    from vision_control.targets import (
        VisionCaptureTargetUnavailableError,
        capture_target_available,
        enumerate_capture_targets,
    )


MAX_TIMING_MS = 300_000


def _emit_capture_timing(timings: dict[str, float], started: float) -> None:
    durations = {
        "capture_ms": timings.get("capture_ms"),
        "encoding_ms": timings.get("encoding_ms"),
        "worker_local_ms": (time.perf_counter() - started) * 1000,
    }
    if any(
        isinstance(value, bool)
        or not isinstance(value, (int, float))
        or not math.isfinite(value)
        or not 0 <= value <= MAX_TIMING_MS
        for value in durations.values()
    ):
        return
    print(json.dumps({
        "type": "vision_control.capture_timing",
        **{key: round(value, 3) for key, value in durations.items()},
    }), file=sys.stderr)


def main(argv: list[str] | None = None) -> int:
    started = time.perf_counter()
    parser = argparse.ArgumentParser(description="vision_control quick screen capture")
    parser.add_argument("--output", help="absolute PNG output path (staging capture)")
    parser.add_argument("--resolution", default="720p", help="720p|1080p|2k|4k")
    parser.add_argument("--purpose", default="quick", help="capture cache purpose")
    parser.add_argument("--cache", action="store_true", help="write into the module cache")
    parser.add_argument("--max-files", type=int, default=DEFAULT_CACHE_FILES)
    parser.add_argument("--cleanup-count", type=int, default=DEFAULT_CLEANUP_COUNT)
    parser.add_argument("--cache-root", type=Path)
    parser.add_argument("--list-targets", action="store_true")
    parser.add_argument("--validate-target", action="store_true")
    parser.add_argument("--target-kind", choices=("display", "window"), default="display")
    parser.add_argument("--target-id")
    parser.add_argument("--diagnostics", action="store_true")
    parser.add_argument("--metadata-json", action="store_true")
    args = parser.parse_args(argv)
    timings: dict[str, float] | None = {} if args.diagnostics else None
    if args.list_targets:
        # This is a machine-readable subprocess contract. ASCII escaping keeps
        # the bytes valid UTF-8 even when a frozen Windows process inherits a
        # legacy console code page for non-ASCII window titles.
        print(json.dumps(enumerate_capture_targets(), ensure_ascii=True))
        return 0
    if args.validate_target:
        return (
            0
            if capture_target_available(args.target_kind, args.target_id)
            else 5
        )
    if args.cache:
        try:
            record = capture_and_cache(
                resolution=args.resolution,
                purpose=args.purpose,
                max_files=max(1, min(args.max_files, MAX_CACHE_FILES)),
                cleanup_count=max(
                    1,
                    min(
                        args.cleanup_count,
                        max(1, min(args.max_files, MAX_CACHE_FILES)),
                    ),
                ),
                cache_dir=args.cache_root if args.cache_root is not None else CACHE_DIR,
                target_kind=args.target_kind,
                target_id=args.target_id,
                timings=timings,
            )
        except VisionCaptureTargetUnavailableError as exc:
            print(str(exc), file=sys.stderr)
            return 5
        except Exception as exc:
            print(str(exc), file=sys.stderr)
            return 2
        print(record.get("path", ""))
        if timings is not None:
            _emit_capture_timing(timings, started)
        return 0
    if not args.output:
        print("--output required unless --cache is used", file=sys.stderr)
        return 4
    output = Path(args.output)
    metadata: dict[str, object] = {}
    try:
        data = capture_target_png(
            target_kind=args.target_kind,
            target_id=args.target_id,
            resolution=args.resolution,
            timings=timings,
            **({"metadata": metadata} if args.metadata_json else {}),
        )
    except VisionCaptureTargetUnavailableError as exc:
        print(str(exc), file=sys.stderr)
        return 5
    except Exception as exc:
        print(str(exc), file=sys.stderr)
        return 2
    try:
        output.write_bytes(data)
    except OSError as exc:
        print(f"write_failed: {exc}", file=sys.stderr)
        return 3
    if args.metadata_json:
        print(json.dumps(metadata, ensure_ascii=True))
    else:
        print(f"wrote {len(data)} bytes to {output}")
    if timings is not None:
        _emit_capture_timing(timings, started)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
