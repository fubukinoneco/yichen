from __future__ import annotations

import argparse
import hashlib
from pathlib import Path
from typing import Sequence

from core.beichen_hub.sidecar import SidecarBootstrapError, SidecarRoots

from .input_control import main as input_control_main
from .quick_capture_cli import main as quick_capture_main


UTILITY_ERROR = "vision_control.utility_request_invalid"


def _contained_path(root: Path, value: str) -> Path:
    candidate = Path(value)
    if not candidate.is_absolute():
        raise SidecarBootstrapError(UTILITY_ERROR)
    resolved = candidate.resolve(strict=False)
    try:
        resolved.relative_to(root)
    except ValueError as error:
        raise SidecarBootstrapError(UTILITY_ERROR) from error
    return resolved


def main(argv: Sequence[str] | None = None) -> int:
    parser = argparse.ArgumentParser(
        prog="beichen-sidecar vision-control",
        allow_abbrev=False,
    )
    parser.add_argument("utility", choices=("quick-capture", "input-control"))
    parser.add_argument("--data-root", required=True)
    parser.add_argument("--resource-root", required=True)
    parser.add_argument("--cache-scope")
    arguments, utility_arguments = parser.parse_known_args(argv)
    try:
        roots = SidecarRoots.resolve(arguments.data_root, arguments.resource_root)
        if arguments.utility == "input-control":
            return input_control_main(utility_arguments)

        if "--cache-root" in utility_arguments:
            raise SidecarBootstrapError(UTILITY_ERROR)
        if "--output" in utility_arguments:
            index = utility_arguments.index("--output")
            if index + 1 >= len(utility_arguments):
                raise SidecarBootstrapError(UTILITY_ERROR)
            utility_arguments[index + 1] = str(
                _contained_path(roots.data_root, utility_arguments[index + 1])
            )
        if "--cache" in utility_arguments:
            if not arguments.cache_scope:
                raise SidecarBootstrapError(UTILITY_ERROR)
            scope_digest = hashlib.sha256(
                arguments.cache_scope.encode("utf-8")
            ).hexdigest()[:32]
            cache_root = (
                roots.data_root
                / "runtime_state"
                / "vision-control"
                / "captures"
                / scope_digest
            )
            utility_arguments.extend(("--cache-root", str(cache_root)))
        return quick_capture_main([*utility_arguments, "--diagnostics"])
    except SidecarBootstrapError as error:
        parser.error(error.code)


if __name__ == "__main__":
    raise SystemExit(main())
