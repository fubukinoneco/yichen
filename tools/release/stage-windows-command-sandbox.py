"""Stage the pinned standalone MXC runtime, or bind it to a newly written seal."""
from __future__ import annotations

import argparse
from pathlib import Path
import sys
from zipfile import BadZipFile

if __name__ == "__main__":
    sys.path.insert(0, str(Path(__file__).resolve().parents[2]))

from tools.release.release_source_inputs import read_json
from tools.release.windows_command_sandbox_assets import admit_sealed_catalog, check_symphonia_projection, stage, stage_java, stage_tools


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--candidate", required=True, type=Path)
    mode = parser.add_mutually_exclusive_group(required=True)
    mode.add_argument("--source", type=Path)
    mode.add_argument("--python-source", type=Path)
    mode.add_argument("--java-source", type=Path)
    mode.add_argument("--check-seal", action="store_true")
    parser.add_argument("--require-symphonia-notices", action="store_true",
                        help="Check the companion notices and their source inputs on a newly built candidate")
    parser.add_argument("--profile", choices=("test", "internal", "official"))
    args = parser.parse_args()
    if bool(args.source or args.python_source or args.java_source) != bool(args.profile):
        parser.error("--profile is required for staging only")
    if args.require_symphonia_notices and not args.check_seal:
        parser.error("--require-symphonia-notices requires --check-seal")
    try:
        if args.check_seal:
            manifest = read_json(args.candidate / "yichen-release-manifest.json")
            if not admit_sealed_catalog(manifest,
                    read_json(args.candidate / "dependency-catalog.json"), signing=False):
                raise ValueError("release.command_sandbox_catalog_lock_missing")
            if args.require_symphonia_notices:
                check_symphonia_projection(args.candidate, manifest)
        elif args.source:
            stage(args.source.absolute(), args.candidate, args.profile)
        elif args.python_source:
            stage_tools(args.python_source.absolute(), args.candidate, args.profile)
        else:
            stage_java(args.java_source.absolute(), args.candidate, args.profile)
    except (OSError, ValueError, BadZipFile, KeyError, TypeError, AttributeError) as error:
        parser.exit(2, f"{error}\n")


if __name__ == "__main__":
    main()
