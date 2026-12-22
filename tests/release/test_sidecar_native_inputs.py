"""Packaging-source checks, independent of any installed desktop or model."""
from pathlib import Path
from runpy import run_path

import pytest


ROOT = Path(__file__).resolve().parents[2]
HELPER = run_path(str(ROOT / "tools/sidecar/windows_native_inputs.py"))
LIBS = ("libssl-3-x64.dll", "libcrypto-3-x64.dll", "liblzma.dll")


def fixture(tmp_path):
    project = tmp_path.resolve() / "project"
    base = project.parent / "python"
    venv = project / "venv"
    out = project / "build/runtime/test"
    native = base / "Library/bin"
    (base / "conda-meta").mkdir(parents=True)
    native.mkdir(parents=True)
    (out / "_internal").mkdir(parents=True)
    rows = []
    for name in LIBS:
        (native / name).write_bytes(name.encode())
        (out / "_internal" / name).write_bytes(name.encode())
        rows.append((name, str(native / name), "BINARY"))
    return rows, project, base, venv, out


def test_ambient_path_is_not_an_input(tmp_path, monkeypatch):
    rows, project, base, venv, out = fixture(tmp_path)
    monkeypatch.setenv("PATH", str(tmp_path / "unrelated"))
    windows = tmp_path.resolve() / "Windows"
    (windows / "System32").mkdir(parents=True)
    (venv / "Scripts").mkdir(parents=True)
    expected = (base, base / "Library/bin", venv / "Scripts", windows / "System32", windows)
    assert HELPER["search_path"](base, venv, windows) == ";".join(map(str, expected))
    with pytest.raises(ValueError, match="Ambiguous"):
        HELPER["search_path"](base, venv / "two;paths", windows)
    pyd = venv / "Lib/site-packages/vendor/addon.pyd"
    pyd.parent.mkdir(parents=True)
    pyd.write_bytes(b"payload")
    (out / "_internal/addon.pyd").write_bytes(b"payload")
    rows.append((pyd.name, str(pyd), "EXTENSION"))
    assert HELPER["check_native_inputs"](rows, project, base, venv, out) == 4


@pytest.mark.parametrize("bad", ("old_cache", "shim", "mixed", "missing", "changed", "extra", "vendor", "alias"))
def test_inherited_or_stale_native_inputs_block_the_manifest(tmp_path, bad):
    rows, project, base, venv, out = fixture(tmp_path)
    crypto = LIBS[1]
    if bad in ("old_cache", "shim"):
        name = crypto if bad == "old_cache" else "api-ms-win-core-test.dll"
        ambient = base.parent / "other/bin" / name
        ambient.parent.mkdir(parents=True)
        ambient.write_bytes(name.encode())
        rows[1] = (name, str(ambient), "BINARY")
    elif bad == "mixed":
        (base / crypto).write_bytes(crypto.encode())
        rows[1] = (crypto, str(base / crypto), "BINARY")
    elif bad == "missing":
        rows.pop()
    elif bad == "changed":
        (out / "_internal" / crypto).write_bytes(b"?" * len(crypto))
    elif bad == "extra":
        (out / "_internal/extra.dll").write_bytes(b"extra")
    elif bad == "vendor":
        nested = venv / "Lib/site-packages/vendor" / crypto
        nested.parent.mkdir(parents=True)
        nested.write_bytes(crypto.encode())
        rows[1] = (crypto, str(nested), "DATA")
    else:
        rows[1] = ("../" + crypto, rows[1][1], "BINARY")
    with pytest.raises(ValueError):
        HELPER["check_native_inputs"](rows, project, base, venv, out)


@pytest.mark.parametrize("sidecar", ("beichen-sidecar", "llm-workbench-sidecar"))
def test_both_freezers_scope_the_path_and_verify_before_manifest(sidecar):
    script = (ROOT / f"tools/sidecar/build-{sidecar}.ps1").read_text(encoding="utf-8")
    build = script.index("-m PyInstaller")
    assert script.index(f"$nativeInputs path {sidecar}") < script.index("$env:PATH = $freezerPath") < build
    restore = script.index("$env:PATH = $previousPath")
    assert build < script.index("} finally {", build) < restore
    assert restore < script.index(f"$nativeInputs verify {sidecar} --work") < script.index("$manifestFiles =")
