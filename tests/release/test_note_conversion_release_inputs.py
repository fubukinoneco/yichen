"""Exercise the reviewed Windows note source closure without building an executable."""
from hashlib import sha256
from pathlib import Path
from runpy import run_path
import sys
from types import ModuleType, SimpleNamespace
from zipfile import ZipFile

import pytest

from core.shared.note_conversion.inkimage.lib.core import _SAMSUNG_SHA256
from tools.sidecar import pyinstaller_note_conversion as note


ROOT = Path(__file__).resolve().parents[2]
EXPORT = run_path(str(ROOT / "tools/release/prepare-private-source-snapshot.py"))
SOURCE = EXPORT["source_policy"]
PINNED = {path.as_posix(): digest for path, digest in note.NOTE_CONVERSION_PINS.items()}
SAMSUNG_LICENSE = (note.SAMSUNG / "LICENSE").as_posix()
SAMSUNG_ZIP = (note.SAMSUNG / "sdocx-cli-1.0.1-source.zip").as_posix()
SAMSUNG_EXE = (note.SAMSUNG / "sdocx-cli-x86_64-windows.exe").as_posix()
OUTSIDE_CLOSURE = (
    "third_party/note-conversion/samsung/sdocx-cli-x86_64-linux",
    "third_party/note-conversion/samsung/sdocx-cli-aarch64-macos",
    "third_party/note-conversion/samsung/sdocx-cli-replacement.exe",
    "third_party/note-conversion/samsung/private-samples.zip",
    "core/shared/note_conversion/inkimage/vendor/extra.py",
    "core/shared/note_conversion/inkimage/vendor/inkterop/private.one",
    "core/another_tool/vendor/replacement.py",
)


def write_input(root, name, body):
    path = root / name
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_bytes(body)
    return {"path": name, "size_bytes": len(body), "sha256": sha256(body).hexdigest()}


def reviewed_plan(root, rows, key="reviewed"):
    area = root / ".validation"
    area.mkdir(exist_ok=True)
    plan = area / f"{key}.json"
    SOURCE.write_new_json(plan, {"kind": "d05_local_snapshot_plan", "publication_authorized": False, "rows": rows})
    return area / key, plan, SOURCE.digest_file(plan)


def test_runtime_excludes_only_reviewed_reportlab_type1_fonts(monkeypatch):
    def entry(relative):
        path = Path(relative)
        return str(Path("site-packages") / path), str(path.parent)

    excluded = [entry(f"reportlab/fonts/{stem}.pfb") for stem in (
        "_a______", "_ab_____", "_abi____", "_ai_____",
        "_er_____", "_eb_____", "_ei_____", "_ebi____",
        "com_____", "cob_____", "coo_____", "cobo____",
        "sy______", "zd______", "zx______", "zy______",
    )]
    retained = [entry(f"reportlab/fonts/{name}") for name in (
        "DarkGardenMK.pfb", "DarkGardenMK.afm", "DarkGarden-copying.txt", "DarkGarden.sfd",
        "Vera.ttf", "VeraBd.ttf", "VeraBI.ttf", "VeraIt.ttf", "bitstream-vera-license.txt",
        "callig15.pfb", "callig15.afm", "hb-test.ttf", "00readme.txt",
        "unlisted.pfb", "_a______.afm", "nested/_a______.pfb",
    )] + [entry("reportlab/other/_a______.pfb")]
    pdf_data = entry("pymupdf/fonts/_a______.pfb")
    pdf_binary = entry("pymupdf/_mupdf.pyd")
    metadata = {
        name: entry(f"{name}-1.0.dist-info/METADATA") for name in ("reportlab", "PyMuPDF")
    }
    packages = {
        "reportlab": (excluded + retained, [], ["reportlab.pdfbase.pdfmetrics"]),
        "pymupdf": ([pdf_data], [pdf_binary], ["pymupdf._mupdf"]),
    }
    hooks = ModuleType("PyInstaller.utils.hooks")
    hooks.collect_all = lambda name, *, include_py_files: packages.get(name, ([], [], []))
    hooks.collect_submodules = lambda _name, **_options: []
    hooks.copy_metadata = lambda name: [metadata[name]] if name in metadata else []
    monkeypatch.setitem(sys.modules, hooks.__name__, hooks)
    monkeypatch.setattr(note, "distribution", lambda _name: SimpleNamespace(files=()))
    monkeypatch.setattr(note, "collect_fixed_note_inputs", lambda _root: ([], []))

    data, binaries, imports = note.collect_note_runtime(ROOT)

    assert set(data) == {*retained, pdf_data, *metadata.values()}
    assert binaries == [pdf_binary]
    assert {"reportlab", "reportlab.pdfbase.pdfmetrics", "pymupdf", "pymupdf._mupdf"} <= set(imports)


def test_windows_source_and_legal_notice_identity_match_runtime():
    assert PINNED[SAMSUNG_EXE] == _SAMSUNG_SHA256[("Windows", "x86_64")]
    with ZipFile(ROOT / SAMSUNG_ZIP) as archive:
        assert archive.read("sdocx-sdocx-cli-v1.0.1/LICENSE") == (ROOT / SAMSUNG_LICENSE).read_bytes()
    assert all(SOURCE.selected(name) for name in PINNED)
    for name in OUTSIDE_CLOSURE:
        assert EXPORT["classify"](name)[0] == "excluded"
        assert not SOURCE.selected(name)


def test_reviewed_snapshot_binds_real_note_build_closure_without_git(tmp_path, monkeypatch):
    names = {SOURCE.NOTE_CONVERSION_RECIPE, *PINNED}
    rows = [write_input(tmp_path, name, (ROOT / name).read_bytes()) for name in sorted(names)]
    for row in rows:
        if row["path"] in PINNED:
            row["asset_family"] = "fixed_note_conversion"
    for name in OUTSIDE_CLOSURE:
        write_input(tmp_path, name, b"Unreviewed synthetic fixture")
    report = EXPORT["audit"](tmp_path, names | set(OUTSIDE_CLOSURE))
    assert not report["source_issues"]
    assert {row["path"] for row in report["manual_review"]} == PINNED.keys()
    assert SOURCE._exported_program_names(tmp_path) == names

    output, plan, plan_sha = reviewed_plan(tmp_path, rows)
    EXPORT["copy_reviewed_snapshot"](tmp_path, output, plan, plan_sha)
    tree = output / "tree"
    receipt = output / "receipt.json"
    monkeypatch.setattr(SOURCE.subprocess, "run", lambda *_a, **_kw: pytest.fail("Export build must not require Git."))
    snapshot = SOURCE.snapshot(tree, source_export=(receipt, SOURCE.digest_file(receipt)))
    assert {row["path"] for row in snapshot["files"]} == names
    assert all(not (tree / name).exists() for name in OUTSIDE_CLOSURE)

    data, hidden_imports = note.collect_fixed_note_inputs(tree)
    assert {(Path(source).relative_to(tree).as_posix(), destination) for source, destination in data} == {
        (SAMSUNG_LICENSE, "note-conversion/samsung"), (SAMSUNG_ZIP, "note-conversion/samsung"),
        (SAMSUNG_EXE, "note-conversion/samsung"),
        *((f"{note.INKIMAGE}/licenses/{name}", f"{note.INKIMAGE}/licenses") for name in
          ("Huawei-Notes-Exporter-LICENSE", "Inkterop-LICENSE", "Inkterop-NOTICE")),
    }
    assert len(hidden_imports) == 20
    assert {"core.shared.note_conversion.inkimage.vendor." + name for name in
            ("huawei_notes_exporter.archive", "huawei_notes_exporter.render",
             "inkterop.formats.onenote.reader", "inkterop.formats.onenote.onestore")} <= set(hidden_imports)

    # A matching replacement file and receipt still cannot supersede the reviewed vendor pin.
    substituted = write_input(tree, SAMSUNG_LICENSE, b"Supposed replacement license")
    changed_receipt = output / "changed-receipt.json"
    changed = SOURCE.read_json(receipt)
    changed["files"] = [substituted if row["path"] == SAMSUNG_LICENSE else row for row in changed["files"]]
    SOURCE.write_new_json(changed_receipt, changed)
    with pytest.raises(ValueError, match="release.note_conversion_input_digest_mismatch:.*LICENSE"):
        SOURCE.snapshot(tree, source_export=(changed_receipt, SOURCE.digest_file(changed_receipt)))
    with pytest.raises(ValueError, match="Fixed note input digest mismatch:.*LICENSE"):
        note.collect_fixed_note_inputs(tree)


def test_absent_note_closure_cannot_be_bound_as_build_source(tmp_path):
    row = write_input(tmp_path, SOURCE.NOTE_CONVERSION_RECIPE, (ROOT / SOURCE.NOTE_CONVERSION_RECIPE).read_bytes())
    output, plan, plan_sha = reviewed_plan(tmp_path, [row])
    EXPORT["copy_reviewed_snapshot"](tmp_path, output, plan, plan_sha)
    receipt = output / "receipt.json"
    with pytest.raises(ValueError, match="release.note_conversion_input_missing"):
        SOURCE.snapshot(output / "tree", source_export=(receipt, SOURCE.digest_file(receipt)))
    with pytest.raises(FileNotFoundError):
        note.collect_fixed_note_inputs(output / "tree")


def test_export_rejects_an_unreviewed_or_substituted_fixed_input_before_writing(tmp_path):
    row = write_input(tmp_path, SAMSUNG_LICENSE, (ROOT / SAMSUNG_LICENSE).read_bytes())
    output, plan, plan_sha = reviewed_plan(tmp_path, [row], "no-asset-review")
    with pytest.raises(EXPORT["SnapshotError"], match="snapshot.export_path_not_admitted"):
        EXPORT["copy_reviewed_snapshot"](tmp_path, output, plan, plan_sha)
    assert not output.exists()

    row = write_input(tmp_path, SAMSUNG_ZIP, b"Not the corresponding upstream archive")
    row["asset_family"] = "fixed_note_conversion"
    output, plan, plan_sha = reviewed_plan(tmp_path, [row], "different-archive")
    with pytest.raises(EXPORT["SnapshotError"], match="snapshot.note_conversion_digest_not_admitted"):
        EXPORT["copy_reviewed_snapshot"](tmp_path, output, plan, plan_sha)
    assert not output.exists()
