"""Project the fixed model inventory and exact source lock into a fresh Windows candidate."""
from __future__ import annotations

import argparse
from pathlib import Path
import sys

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT))

from tools.release.builtin_model_assets import stage


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--candidate", type=Path, required=True)
    args = parser.parse_args()
    try:
        rows = stage(args.candidate, ROOT)
    except (OSError, ValueError, KeyError, TypeError) as error:
        parser.exit(2, f"Builtin model staging refused: {error}\n")
    print(f"Staged builtin model inventory: {len(rows)} files, {sum(row['size_bytes'] for row in rows)} bytes")


if __name__ == "__main__":
    main()
