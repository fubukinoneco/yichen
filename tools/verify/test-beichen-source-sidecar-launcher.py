from __future__ import annotations

import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile


ROOT = Path(__file__).resolve().parents[2]
SOURCE = ROOT / "tools" / "verify" / "beichen-source-sidecar-launcher.rs"


def run() -> None:
    if os.name != "nt":
        raise SystemExit("Windows-only launcher test")
    rustc = shutil.which("rustc")
    if rustc is None:
        raise SystemExit("rustc is required")

    with tempfile.TemporaryDirectory(prefix="beichen-source-launcher-") as raw_temp:
        temp = Path(raw_temp)
        runtime = temp / "runtime"
        source_root = temp / "source root"
        entrypoint = source_root / "tools" / "sidecar" / "beichen-sidecar-entry.py"
        runtime.mkdir()
        entrypoint.parent.mkdir(parents=True)
        inherited = temp / "inherited path"
        inherited.mkdir()
        (source_root / "launcher_source_probe.py").write_text("VALUE = 'current-source'\n", encoding="utf-8")
        (inherited / "launcher_source_probe.py").write_text("VALUE = 'stale-installed-copy'\n", encoding="utf-8")
        (inherited / "launcher_inherited_probe.py").write_text("VALUE = 'inherited-path-preserved'\n", encoding="utf-8")
        output = temp / "observed.json"
        entrypoint.write_text(
            """
import json
import os
from pathlib import Path
import sys
import launcher_source_probe
import launcher_inherited_probe

Path(os.environ["LAUNCHER_TEST_OUTPUT"]).write_text(
    json.dumps({
        "args": sys.argv[1:],
        "cwd": str(Path.cwd()),
        "stdin": sys.stdin.read(),
        "token": os.environ.get("YICHEN_BEICHEN_SESSION_TOKEN"),
        "source": launcher_source_probe.VALUE,
        "inherited": launcher_inherited_probe.VALUE,
    }),
    encoding="utf-8",
)
raise SystemExit(37)
""".lstrip(),
            encoding="utf-8",
        )

        launcher = runtime / "beichen-sidecar.exe"
        subprocess.run(
            [rustc, "--edition=2021", str(SOURCE), "-o", str(launcher)],
            check=True,
        )
        (runtime / "source-root.txt").write_text(
            str(source_root.resolve()) + "\n", encoding="utf-8"
        )
        (runtime / "python-command.txt").write_text(
            str(Path(sys.executable).resolve()) + "\n", encoding="utf-8"
        )
        env = os.environ.copy()
        env["LAUNCHER_TEST_OUTPUT"] = str(output)
        env["YICHEN_BEICHEN_SESSION_TOKEN"] = "opaque-test-token"
        env["PYTHONPATH"] = str(inherited)
        completed = subprocess.run(
            [str(launcher), "--alpha", "two words"],
            input="forwarded input",
            text=True,
            env=env,
            capture_output=True,
            timeout=30,
        )
        assert completed.returncode == 37, completed
        observed = json.loads(output.read_text(encoding="utf-8"))
        assert observed == {
            "args": ["--alpha", "two words"],
            "cwd": str(source_root.resolve()),
            "stdin": "forwarded input",
            "token": "opaque-test-token",
            "source": "current-source",
            "inherited": "inherited-path-preserved",
        }

        (runtime / "source-root.txt").write_text("relative-root\n", encoding="utf-8")
        rejected = subprocess.run(
            [str(launcher)],
            text=True,
            capture_output=True,
            timeout=10,
        )
        assert rejected.returncode != 0
        assert rejected.stdout == ""
        assert "source root must be absolute" in rejected.stderr
        assert "opaque-test-token" not in rejected.stderr

    print("beichen source sidecar launcher smoke test: ok")


if __name__ == "__main__":
    run()
