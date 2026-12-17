import io
import os
import subprocess
import sys
import xml.etree.ElementTree as ET
from pathlib import Path
from zipfile import ZipFile

import pytest
from PIL import Image, ImageDraw

from core.shared.note_conversion import (
    NoteConversionError,
    convert_notes,
    inspect_notes,
    load_note_page,
    write_note_page,
)
from core.shared.note_conversion._docx import NS, publish_new_file, q
from core.shared.note_conversion._svg import safe_vector


def test_renderer_is_selected_before_any_module_is_loaded(tmp_path, monkeypatch):
    from core.shared.note_conversion.inkimage.lib.core import require

    name = "not_a_note_renderer"
    (tmp_path / f"{name}.py").write_text("raise AssertionError('unexpected import')", encoding="ascii")
    monkeypatch.syspath_prepend(str(tmp_path))
    with pytest.raises(NoteConversionError) as unavailable:
        require(name)
    assert unavailable.value.code == "runtime_unavailable"
    monkeypatch.setitem(sys.modules, "vtracer", object())
    with pytest.raises(NoteConversionError) as broken:
        require("vtracer")
    assert broken.value.code == "runtime_unavailable"


def test_ordered_album_original_bytes_and_reusable_preview(tmp_path):
    first, second = tmp_path / "first.without_jpeg_suffix", tmp_path / "second.png"
    first_image = Image.new("RGB", (320, 120), (61, 22, 28))
    first_image.save(first, format="JPEG")
    Image.new("RGBA", (120, 320), (10, 115, 30, 80)).save(second)
    output = tmp_path / "album.docx"
    detected = inspect_notes([second, first])
    assert detected["kind"] == "image" and detected["supported"] is True
    assert detected["output_formats"] == ["docx"]
    assert detected["photo_modes"] == ["auto", "image", "photo"]
    assert detected["trace_modes"] == ["off", "color", "pixel"]
    assert [(x["width"], x["height"], x["page_count"]) for x in detected["inputs"]] == [
        (120, 320, 1), (320, 120, 1),
    ]
    result = convert_notes([second, first], output, {})
    assert result["page_count"] == 2
    assert "source_pages" not in result
    assert result["processed_photos"] is False and result["warnings"] == []
    with ZipFile(output) as doc:
        assert doc.testzip() is None
        assert doc.read("word/media/page-0001.png") == second.read_bytes()
        assert doc.read("word/media/page-0002.jpg") == first.read_bytes()
        xml = ET.fromstring(doc.read("word/document.xml"))
        assert not xml.findall(".//w:pageBreakBefore", NS)
        assert [br.get(q("w", "type")) for br in xml.findall(".//w:br", NS)] == ["page"]
        runs = xml.findall("./w:body/w:p/w:r", NS)
        assert [[n.tag for n in run] for run in runs] == [
            [q("w", "drawing")], [q("w", "br"), q("w", "drawing")],
        ]
        ids = [blip.attrib[q("r", "embed")] for blip in xml.findall(".//a:blip", NS)]
        assert ids == ["rIdPage1", "rIdPage2"]
        assert [(r.get("Id"), r.get("Target")) for r in ET.fromstring(doc.read("word/_rels/document.xml.rels"))] == [
            ("rIdPage1", "media/page-0001.png"), ("rIdPage2", "media/page-0002.jpg"),
        ]
    with Image.open(io.BytesIO(load_note_page(output, 1, max_edge=160))) as page:
        assert page.size == (60, 160)
        pixel = page.getpixel((30, 80))
        assert pixel[3] == 80 and all(abs(a - b) <= 3 for a, b in zip(pixel[:3], (10, 115, 30)))
    with pytest.raises(NoteConversionError, match="outside the album"):
        load_note_page(output, 3)


@pytest.mark.parametrize("source_format", ["BMP", "GIF", "TIFF", "WEBP"])
def test_nonportable_input_formats_have_a_real_png_word_fallback(tmp_path, source_format):
    path = tmp_path / f"source.{source_format.lower()}"
    image = Image.new("RGB", (44, 32), (227, 91, 44))
    image.save(path, format=source_format, **({"lossless": True} if source_format == "WEBP" else {}))
    target = tmp_path / "album.docx"
    result = convert_notes([path], target)
    assert result["warnings"] == ["image_reencoded_for_docx"]
    with ZipFile(target) as doc:
        with Image.open(io.BytesIO(doc.read("word/media/page-0001.png"))) as embedded:
            assert embedded.format == "PNG"
            assert embedded.convert("RGB").tobytes() == image.tobytes()


def test_heic_photo_decodes_to_a_portable_png_page(tmp_path):
    heif = pytest.importorskip("pillow_heif")
    source = tmp_path / "camera.heic"
    heif.from_pillow(Image.new("RGB", (52, 36), (91, 170, 211))).save(str(source))
    assert inspect_notes([source])["inputs"][0]["width"] == 52
    target = tmp_path / "camera.docx"
    assert convert_notes([source], target)["warnings"] == ["image_reencoded_for_docx"]
    with Image.open(io.BytesIO(load_note_page(target, 1))) as image:
        assert image.format == "PNG" and image.size == (52, 36)
        rgb = image.convert("RGB").getpixel((20, 20))
        assert all(abs(actual - expected) < 10 for actual, expected in zip(rgb, (91, 170, 211)))


def test_multiframe_order_and_source_jpeg_are_preserved(tmp_path):
    first, second = tmp_path / "rotate.jpg", tmp_path / "stack.tiff"
    exif = Image.Exif()
    exif[274] = 6
    Image.new("RGB", (31, 42), "blue").save(first, exif=exif)
    Image.new("RGB", (30, 22), "red").save(
        second, save_all=True, append_images=[Image.new("RGB", (41, 28), "green")],
    )
    inspection = inspect_notes([first, second])
    assert (inspection["inputs"][0]["width"], inspection["inputs"][0]["height"]) == (42, 31)
    assert inspection["inputs"][1]["page_count"] == 2
    album = tmp_path / "rotated.docx"
    assert convert_notes([first, second], album)["page_count"] == 3
    with ZipFile(album) as doc:
        assert doc.read("word/media/page-0001.jpg") == first.read_bytes()
    for index, size, rgb in (
        (1, (31, 42), (0, 0, 254)), (2, (30, 22), (255, 0, 0)), (3, (41, 28), (0, 128, 0)),
    ):
        with Image.open(io.BytesIO(load_note_page(album, index))) as page:
            assert page.size == size and page.getpixel((0, 0)) == rgb


@pytest.mark.parametrize(("source_suffix", "part_suffix"), [("jpg", "jpg"), ("png", "png")])
def test_exif_rotation_is_only_applied_during_explicit_photo_processing(
    tmp_path, source_suffix, part_suffix,
):
    source = tmp_path / f"camera.{source_suffix}"
    frame = Image.new("RGB", (80, 32), "#cb3129")
    ImageDraw.Draw(frame).rectangle((40, 0, 79, 31), fill="#1c417f")
    exif = Image.Exif()
    exif[274] = 6
    frame.save(source, exif=exif)
    original_bytes = source.read_bytes()
    normal, processed = tmp_path / "original.docx", tmp_path / "processed.docx"
    normal_result = convert_notes([source], normal)
    with ZipFile(normal) as album:
        assert album.read(f"word/media/page-0001.{part_suffix}") == original_bytes
    assert normal_result["warnings"] == []
    for item in (source, normal):
        with Image.open(io.BytesIO(load_note_page(item, 1))) as read:
            assert read.size == (80, 32) and read.getpixel((5, 16))[0] > 150
    convert_notes([source], processed, {"process_photos": True, "mode": "image"})
    with Image.open(io.BytesIO(load_note_page(processed, 1))) as read:
        assert read.size == (32, 80) and read.getpixel((16, 5))[0] > 150
    assert source.read_bytes() == original_bytes


def test_format_fallback_does_not_rotate_exif_tagged_pixels(tmp_path):
    source = tmp_path / "camera.webp"
    frame = Image.new("RGB", (80, 32), "#cb3129")
    ImageDraw.Draw(frame).rectangle((40, 0, 79, 31), fill="#1c417f")
    exif = Image.Exif()
    exif[274] = 6
    frame.save(source, lossless=True, exif=exif)
    target = tmp_path / "portable.docx"
    assert convert_notes([source], target)["warnings"] == ["image_reencoded_for_docx"]
    with ZipFile(target) as archive:
        with Image.open(io.BytesIO(archive.read("word/media/page-0001.png"))) as read:
            assert read.size == frame.size and read.tobytes() == frame.tobytes()


def test_format_recognition_is_content_based_and_vivo_is_not_a_claim(tmp_path):
    samsung, huawei, unsupported = (tmp_path / n for n in ("s1.any", "h1.any", "NoteSync.db"))
    with ZipFile(samsung, "w") as archive:
        archive.writestr("one.page", b"test")
        archive.writestr("note.note", b"test")
    with ZipFile(huawei, "w") as archive:
        archive.writestr("notebook.jhinote", b"test")
        archive.writestr("pages/1.jhinote", b"test")
    unsupported.write_bytes(b"SQLite format 3\x00")
    assert inspect_notes([samsung])["kind"] == "samsung"
    assert inspect_notes([huawei])["kind"] == "huawei"
    assert inspect_notes([unsupported])["reason"] == "unsupported_format"
    assert inspect_notes([unsupported])["kind"] == "unsupported"
    assert inspect_notes([samsung, huawei])["reason"] == "only_photos_can_be_combined"


def test_inspection_does_not_load_the_samsung_worker(tmp_path, monkeypatch):
    from core.shared.note_conversion import _api

    with ZipFile(path := tmp_path / "sdocx.any", "w") as archive:
        archive.writestr("example.page", b"test")
        archive.writestr("note.note", b"test")

    def broken_installation():
        raise NoteConversionError("Bundled fixture missing.", code="runtime_unavailable")

    monkeypatch.setattr(_api, "samsung_program", broken_installation)
    assert inspect_notes([path])["supported"] is True
    target = tmp_path / "must-not-exist.docx"
    with pytest.raises(NoteConversionError) as error:
        convert_notes([path], target)
    assert error.value.code == "runtime_unavailable" and not target.exists()


def test_samsung_renderer_failure_closes_its_staged_archive(tmp_path, monkeypatch):
    from core.shared.note_conversion import _api, _svg
    from core.shared.note_conversion.inkimage.lib import samsung

    with ZipFile(source := tmp_path / "native.sdocx", "w") as archive:
        archive.writestr("example.page", b"test")
        archive.writestr("note.note", b"test")
    opened = []

    def native_pages(path, work, *_args, **_kwargs):
        with ZipFile(path) as archive:
            opened.append(archive)
            vector = work / "page.svg"
            vector.write_text('<svg xmlns="http://www.w3.org/2000/svg" width="10" height="10"/>', encoding="ascii")
            yield 1, 1, vector

    def missing_runtime(name):
        assert name == "resvg_py"
        raise NoteConversionError("Renderer not installed.", code="runtime_unavailable")

    monkeypatch.setattr(_api, "samsung_program", lambda: "pinned-sdocx-cli")
    monkeypatch.setattr(samsung, "convert_samsung", native_pages)
    monkeypatch.setattr(_svg, "require", missing_runtime)
    target = tmp_path / "never.docx"
    with pytest.raises(NoteConversionError) as error:
        convert_notes([source], target)
    assert error.value.code == "runtime_unavailable"
    assert len(opened) == 1 and opened[0].fp is None
    assert not target.exists() and not list(tmp_path.glob(".yichen-note-*"))


def test_samsung_does_not_attach_a_pdf_to_an_unverified_visible_page(monkeypatch):
    from core.shared.note_conversion.inkimage.lib import samsung

    entries = ["stored-1.page"]
    assert samsung._visible_paper_entries(None, entries, 1) == entries
    monkeypatch.setattr(samsung, "pdf_records", lambda *_: [])
    assert samsung._visible_paper_entries(None, entries, 2) is None
    monkeypatch.setattr(samsung, "pdf_records", lambda *_: [(0, 0, (0, 0, 100, 100))])
    with pytest.raises(NoteConversionError, match="Cannot verify PDF background positions"):
        samsung._visible_paper_entries(None, entries, 2)


def test_rejected_container_and_bad_photo_do_not_publish(tmp_path):
    unsafe = tmp_path / "unsafe.hinote"
    with ZipFile(unsafe, "w") as archive:
        archive.writestr("notebook.jhinote", b"test")
        archive.writestr("pages/1.jhinote", b"test")
        archive.writestr("../invalid", b"test")
    assert inspect_notes([unsafe])["reason"] == "container_invalid"
    first, second = tmp_path / "valid.png", tmp_path / "truncated.png"
    Image.new("RGB", (500, 760), "red").save(first)
    second.write_bytes(first.read_bytes()[:80])
    output = tmp_path / "never.docx"
    with pytest.raises(NoteConversionError):
        convert_notes([first, second], output)
    assert not output.exists()
    assert not list(tmp_path.glob(".yichen-note-*"))


def test_no_clobber_or_misleading_photo_options(tmp_path):
    src = tmp_path / "image.png"
    Image.new("RGB", (80, 100), "red").save(src)
    existing = tmp_path / "existing.docx"
    existing.write_bytes(b"kept")
    with pytest.raises(NoteConversionError) as err:
        convert_notes([src], existing)
    assert err.value.code == "output_exists" and existing.read_bytes() == b"kept"
    with pytest.raises(FileExistsError):
        publish_new_file(src, existing)
    assert existing.read_bytes() == b"kept" and src.is_file()
    output = tmp_path / "new.docx"
    with pytest.raises(NoteConversionError) as err:
        convert_notes([src], output, {"process_photos": True, "corners": [(0, 0)] * 4, "full_page": True})
    assert err.value.code == "invalid_option" and not output.exists()
    with pytest.raises(NoteConversionError) as err:
        convert_notes([src], output, {"format": "pdf"})
    assert err.value.code == "invalid_option" and not output.exists()
    result = convert_notes([src], output, {"process_photos": False, "mode": "photo", "trace": "color"})
    with ZipFile(output) as zip:
        assert result["processed_photos"] is False
        assert zip.read("word/media/page-0001.png") == src.read_bytes()
        assert "word/media/page-0001.svg" not in zip.namelist()


def test_exact_trace_is_a_vector_part_with_a_standard_png_fallback(tmp_path):
    source = tmp_path / "marks.png"
    Image.new("RGBA", (24, 20), (15, 90, 133, 83)).save(source)
    out = tmp_path / "marks.docx"
    result = convert_notes([source], out, {"process_photos": True, "mode": "image", "trace": "pixel"})
    assert result["processed_photos"] is True
    with ZipFile(out) as archive:
        content = ET.fromstring(archive.read("word/document.xml"))
        assert content.find(".//asvg:svgBlip", NS).get(q("r", "embed")) == "rIdPage1Svg"
        svg = ET.fromstring(archive.read("word/media/page-0001.svg"))
        assert svg.get("data-inkimage-trace") == "pixel"
        assert svg[0].tag.endswith("}path") and svg[0].get("fill-opacity") is not None
        with Image.open(io.BytesIO(archive.read("word/media/page-0001.png"))) as image:
            assert image.getpixel((12, 10)) == (15, 90, 133, 83)


def test_color_trace_uses_curves_when_source_is_opaque(tmp_path):
    pytest.importorskip("vtracer")
    image = Image.new("RGB", (80, 45), "#fccdaf")
    ImageDraw.Draw(image).ellipse((10, 4, 43, 34), fill="#403760")
    source = tmp_path / "curves.png"
    image.save(source)
    out = tmp_path / "curves.docx"
    convert_notes([source], out, {"process_photos": True, "mode": "image", "trace": "color"})
    with ZipFile(out) as doc:
        vector = ET.fromstring(doc.read("word/media/page-0001.svg"))
        assert vector.get("data-inkimage-trace") == "color"
        assert sum(node.tag.endswith("}path") for node in vector.iter()) >= 2


def test_original_photo_processing_can_detect_and_rectify_a_skewed_paper(tmp_path):
    pytest.importorskip("cv2")
    source = tmp_path / "paper.png"
    photo = Image.new("RGB", (280, 320), (36, 51, 58))
    draw = ImageDraw.Draw(photo)
    corners = [(51, 26), (233, 57), (244, 287), (28, 268)]
    draw.polygon(corners, fill=(239, 221, 194))
    draw.polygon([(43, 121), (237, 145), (244, 287), (28, 268)], fill=(168, 156, 137))
    draw.line([(62, 185), (185, 204)], fill=(31, 98, 107), width=5)
    photo.save(source)
    original = tmp_path / "original.docx"
    auto = tmp_path / "auto.docx"
    manual = tmp_path / "manual.docx"
    convert_notes([source], original)
    convert_notes([source], auto, {"process_photos": True, "mode": "auto"})
    convert_notes([source], manual, {"process_photos": True, "mode": "photo", "corners": corners})
    with Image.open(io.BytesIO(load_note_page(original, 1))) as frame:
        assert frame.size == photo.size
    for corrected in (auto, manual):
        with Image.open(io.BytesIO(load_note_page(corrected, 1))) as frame:
            assert frame.width < photo.width and frame.height < photo.height
            light = frame.convert("RGB").getpixel((frame.width // 2, frame.height * 3 // 4))
            assert light[0] > 175 and light[0] > light[2]


def test_pdf_passive_svg_and_preview_page_order(tmp_path):
    pdf = pytest.importorskip("pymupdf")
    source = tmp_path / "pages.pdf"
    with pdf.open() as doc:
        doc.new_page(width=220, height=170).draw_rect(pdf.Rect(20, 20, 110, 100), fill=(1, 0, 0))
        doc.new_page(width=220, height=170).draw_rect(pdf.Rect(20, 20, 110, 100), fill=(0, 0, 1))
        doc.save(source)
    assert inspect_notes([source])["inputs"][0]["page_count"] == 2
    target = tmp_path / "page-2.docx"
    assert convert_notes([source], target, {"pages": "2"})["source_pages"] == [2]
    with ZipFile(target) as archive:
        assert "word/media/page-0001.svg" in archive.namelist()
    for source_path, page_number in ((source, 2), (target, 1)):
        with Image.open(io.BytesIO(load_note_page(source_path, page_number, max_edge=220))) as image:
            red, green, blue = image.getpixel((60, 60))
            assert blue > 240 and red < 10 and green < 10


def test_svg_rejects_asset_references_and_readback_does_not_follow_links():
    ns = "http://www.w3.org/2000/svg"
    with pytest.raises(NoteConversionError, match="non-local"):
        safe_vector(f'<svg xmlns="{ns}"><image href="https://example.invalid/paper.png"/></svg>'.encode())


@pytest.mark.parametrize(("fixture", "kind"), [
    ("samsung-upstream.sdocx", "samsung"),
    ("huawei-real.hinote", "huawei"),
    ("onenote-real.one", "onenote"),
])
def test_upstream_format_fixture(tmp_path, fixture, kind):
    explicit_root = os.environ.get("YICHEN_NOTE_FORMAT_FIXTURES")
    if not explicit_root or not (source := Path(explicit_root) / fixture).is_file():
        pytest.skip("No separately staged upstream format fixture.")
    target = tmp_path / "converted.docx"
    inspection = inspect_notes([source])
    assert inspection["kind"] == kind and inspection["supported"] is True
    result = convert_notes([source], target, {"quality": "preview"})
    assert result["kind"] == kind and result["page_count"] >= 1
    with ZipFile(target) as archive:
        assert archive.testzip() is None
        assert all(f"word/media/page-{i:04d}.svg" in archive.namelist() for i in range(1, result["page_count"] + 1))
    with Image.open(io.BytesIO(load_note_page(target, 1, max_edge=600))) as page:
        assert len(set(page.convert("RGB").getdata())) > 3
    direct = tmp_path / "direct.png"
    selected = result["page_count"]
    receipt = write_note_page(source, selected, direct)
    assert (receipt["kind"], receipt["page"], receipt["page_count"]) == (kind, selected, selected)
    assert receipt["rendered_from"] == "vector"
    with Image.open(direct) as page:
        assert len(page.convert("RGB").getcolors(page.width * page.height)) > 3
    # Repeated inspections and crops from the album do not re-run the vendor.
    source_args = inspect_notes([target], allow_album=True)
    assert source_args["already_converted"] and source_args["inputs"][0]["page_count"] == selected
    receipt = write_note_page(target, selected, tmp_path / "album.png", box=[5, 5, 95, 95])
    assert receipt["kind"] == "album" and receipt["rendered_from"] == "vector"
    if kind == "huawei":
        # The two bands predominantly contain native black ink, not the printed PDF text.
        detail = tmp_path / "huawei-ink.png"
        assert write_note_page(target, 2, detail, box=[9, 56, 93, 66])["rendered_from"] == "vector"
        with Image.open(detail) as page:
            gray = page.convert("L")
            assert sum(gray.crop((0, 0, gray.width, 90)).histogram()[:150]) > 2500
            assert sum(gray.crop((0, 219, gray.width, gray.height)).histogram()[:150]) > 4000


def test_public_samsung_link_labels_stay_visible_without_navigation(tmp_path):
    location = os.environ.get("YICHEN_NOTE_LINK_FIXTURE")
    if not location or not (source := Path(location)).is_file():
        pytest.skip("No separately staged public Samsung basic-formatting fixture.")
    target = tmp_path / "passive-links.docx"
    assert convert_notes([source], target, {"quality": "preview", "pages": "1,2,4"})["source_pages"] == [1, 2, 4]
    ns = {"s": "http://www.w3.org/2000/svg"}
    coordinates = [
        [(181, 701, 1334), (231, 875, 1406), (48, 473, 1478)],
        [(197, 541, 86)],
        [(96, 325, 704)],
    ]
    with ZipFile(target) as archive:
        for n, lines in enumerate(coordinates, 1):
            part = f"word/media/page-{n:04d}"
            vector = ET.fromstring(archive.read(part + ".svg"))
            assert vector.find(".//s:a", ns) is None
            assert len(vector.findall(".//s:text/s:tspan/s:tspan[@fill='#0054ff']", ns)) == len(lines)
            for node in vector.iter():
                for key, value in node.attrib.items():
                    if key.rsplit("}", 1)[-1] == "href":
                        assert value.startswith(("#", "data:image/"))
            with Image.open(io.BytesIO(archive.read(part + ".png"))) as page:
                rgb = page.convert("RGB")
            for left, right, baseline in lines:
                # Measure blue glyph bodies above the separately drawn underline.
                frame = rgb.crop((round(left * rgb.width / 1080), round((baseline - 42) * rgb.height / 1527),
                                  round(right * rgb.width / 1080), round((baseline - 7) * rgb.height / 1527)))
                assert sum(b > 160 and r < 120 and b - r > 80 for r, _, b in frame.getdata()) > 100


def test_converter_import_has_no_ai_runtime():
    proc = subprocess.run(
        [sys.executable, "-B", "-c",
         "import sys; import core.shared.note_conversion; "
         "assert not any(n.startswith(('core.yichen_llm_workbench', 'core.llm_core', "
         "'core.beichen_hub')) for n in sys.modules)"],
        capture_output=True, text=True, check=False,
    )
    assert proc.returncode == 0, proc.stderr
