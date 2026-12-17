"""Source-pixel readback and notes-only tool contracts, without a model."""
import io
import json
import xml.etree.ElementTree as ET
from types import SimpleNamespace
from zipfile import ZipFile

import pytest
from PIL import Image, ImageDraw

from core.shared.note_conversion import NoteConversionError, convert_notes, inspect_notes, write_note_page
from core.shared.note_conversion._docx import AlbumWriter
from core.shared.note_conversion._svg import vector_and_bitmap
from core.shared.note_conversion.inkimage.lib.core import Options
from core.shared.note_skill_documents import NoteToolError, prepare_note_result, validate_note_arguments

_SVG_NS = "http://www.w3.org/2000/svg"


def test_read_page_crops_original_photo_pixels_without_rotating_or_upscaling(tmp_path):
    photo = tmp_path / "photo.jpg"
    image = Image.new("RGB", (80, 32), "red")
    ImageDraw.Draw(image).rectangle((40, 0, 79, 31), fill="blue")
    exif = Image.Exif()
    exif[274] = 6
    image.save(photo, exif=exif)
    original = photo.read_bytes()
    album = tmp_path / "album.docx"
    assert convert_notes([photo], album)["source_pages"] == [1]
    assert not inspect_notes([album])["supported"]  # Notebook still does not reconvert DOCX.
    args = {"source": {"attachment_id": "verified-id"}, "page": 1, "box": [50, 25, 100, 75]}
    validate_note_arguments("read_page", args)
    for kind, source in (("image", photo), ("album", album)):
        output = tmp_path / f"{kind}.png"
        result = prepare_note_result("read_page", args, sources=[source], target=output)
        assert result == {"status": "page_rendered", "format": "png", "kind": kind, "page": 1, "page_count": 1,
                          "rendered_from": "bitmap", "box": args["box"], "width": 40, "height": 16, "warnings": []}
        with Image.open(output) as cropped, Image.open(photo) as decoded:
            assert cropped.tobytes() == decoded.crop((40, 8, 80, 24)).tobytes()
            assert cropped.getexif().get(274) is None
    assert photo.read_bytes() == original


def test_page_reads_have_no_stale_source_cache_or_overwrite(tmp_path):
    image = tmp_path / "source.png"
    Image.new("RGB", (20, 12), "red").save(image)
    output = tmp_path / "first.png"
    assert write_note_page(image, 1, output)["box"] is None
    Image.new("RGB", (20, 12), "blue").save(image)
    with pytest.raises(NoteConversionError, match="already exists"):
        write_note_page(image, 1, output)
    current = tmp_path / "second.png"
    write_note_page(image, 1, current)
    with Image.open(output) as old, Image.open(current) as new:
        assert old.getpixel((0, 0)) == (255, 0, 0)
        assert new.getpixel((0, 0)) == (0, 0, 255)


def test_read_page_rejects_degenerate_magnification_without_a_png(tmp_path):
    image = tmp_path / "source.png"
    Image.new("RGB", (20, 12), "red").save(image)
    output = tmp_path / "never.png"
    with pytest.raises(NoteConversionError) as error:
        write_note_page(image, 1, output, box=[40, 10, 40.001, 90])
    assert error.value.code == "invalid_option" and not output.exists()


def test_pdf_crop_respects_visible_rotation_and_selected_album_number(tmp_path):
    pdf = pytest.importorskip("pymupdf")
    source = tmp_path / "rotated.pdf"
    with pdf.open() as doc:
        doc.new_page(width=200, height=100)
        page = doc.new_page(width=200, height=100)
        for x, y, color in [(0, 0, (1, 0, 0)), (100, 0, (0, 1, 0)), (0, 50, (0, 0, 1)), (100, 50, (1, 1, 0))]:
            page.draw_rect(pdf.Rect(x, y, x + 100, y + 50), fill=color, color=None)
        page.set_rotation(90)
        doc.save(source)
    album = tmp_path / "page-two-only.docx"
    converted = convert_notes([source], album, {"pages": "2", "quality": "preview"})
    assert converted["source_pages"] == [2]
    for kind, path, page_number, total in (("pdf", source, 2, 2), ("album", album, 1, 1)):
        result_path = tmp_path / f"{kind}.png"
        result = write_note_page(path, page_number, result_path, box=[2.7, 4.6, 30.8, 37.1])
        assert (result["kind"], result["page"], result["page_count"], result["rendered_from"]) == (
            kind, page_number, total, "vector",
        )
        with Image.open(result_path) as page:
            assert page.size == (778, 1800)
            assert page.convert("RGB").getpixel((380, 900)) == (0, 0, 255)
    with pytest.raises(NoteConversionError, match="outside the album"):
        write_note_page(album, 2, tmp_path / "bad.png")
    assert not (tmp_path / "bad.png").exists()


def _fake_album(path, vector):
    bitmap = io.BytesIO()
    Image.new("RGB", (20, 10), "magenta").save(bitmap, format="PNG")
    with ZipFile(path, "w") as archive:
        writer = AlbumWriter(archive)
        writer.add_page(bitmap.getvalue(), "png", 20, 10, vector=vector)
        writer.finish()


def test_direct_samsung_selects_requested_page_without_rendering_first(tmp_path, monkeypatch):
    from core.shared.note_conversion import _api
    from core.shared.note_conversion.inkimage.lib import samsung

    note = tmp_path / "private-staged-file.bin"
    with ZipFile(note, "w") as archive:
        archive.writestr("note.note", b"")
        archive.writestr("a.page", bytes(8))
        archive.writestr("b.page", bytes(8))
    calls = []

    def render_only_selected(cmd, *, stdout, cwd, **_):
        calls.append(cmd[cmd.index("--pages") + 1])
        assert cmd[1] == str(note.resolve())
        stdout.write(b"2 visible page(s), 2 stored page record(s)\n")
        (cwd / "samsung.svg").write_text(
            f'<svg xmlns="{_SVG_NS}" width="20" height="10"><rect width="20" height="10" fill="blue"/></svg>',
            encoding="utf-8",
        )
        return SimpleNamespace(returncode=0)

    monkeypatch.setattr(_api, "samsung_program", lambda: "pinned-sdocx-cli")
    monkeypatch.setattr(samsung.subprocess, "run", render_only_selected)
    output = tmp_path / "second.png"
    receipt = write_note_page(note, 2, output)
    assert calls == ["2"] and receipt["kind"] == "samsung" and receipt["page_count"] == 2
    with Image.open(output) as page:
        assert page.convert("RGB").getpixel((900, 450)) == (0, 0, 255)


def test_crop_rerenders_vector_with_nonzero_origin_and_percentage_sizes(tmp_path):
    album = tmp_path / "vector.docx"
    _fake_album(album, f'''<svg xmlns="{_SVG_NS}" viewBox="10 20 200 100" width="200" height="100">
      <rect x="10" y="20" width="100%" height="100%" fill="red"/>
      <rect x="110" y="20" width="50%" height="100%" fill="blue"/>
    </svg>'''.encode())
    output = tmp_path / "expanded.png"
    receipt = write_note_page(album, 1, output, box=[62.5, 25, 87.5, 75])
    assert receipt["rendered_from"] == "vector"
    with Image.open(output) as page:
        assert page.size == (1800, 1800)
        assert page.convert("RGB").getextrema() == ((0, 0), (0, 0), (255, 255))


def test_inline_link_keeps_positioned_glyphs_in_both_album_parts():
    ns = {"s": _SVG_NS}
    svg = f'''<svg xmlns="{_SVG_NS}" xmlns:xlink="http://www.w3.org/1999/xlink" width="200" height="70">
      <rect width="200" height="70" fill="white"/>
      <text font-family="Arial, DejaVu Sans, sans-serif" font-size="22">
        <a href="mailto:contact@example.invalid" target="_blank" ping="https://example.invalid/ping"><tspan
          fill="#0054ff" x="15" y="30">Read label</tspan></a>
      </text>
      <a xlink:href="https://example.invalid" referrerpolicy="unsafe-url"><rect x="15" y="40" width="85" height="6" fill="green"/></a>
    </svg>'''.encode()
    vector, bitmap = vector_and_bitmap(svg, Options(quality="preview"))
    root = ET.fromstring(vector)
    span = root.find("s:text/s:tspan/s:tspan", ns)
    assert span is not None and span.text == "Read label"
    assert span.attrib == {"fill": "#0054ff", "x": "15", "y": "30"}
    assert root.find("s:g/s:rect", ns) is not None
    assert root.find(".//s:a", ns) is None
    assert all(value not in vector for value in (b"href", b"ping", b"target", b"referrerpolicy", b"example.invalid"))
    with Image.open(io.BytesIO(bitmap)) as page:
        pixels = page.convert("RGB")
        assert (0, 84, 255) in pixels.crop((15, 8, 160, 32)).getdata()
        assert pixels.getpixel((50, 41)) == (0, 128, 0)


def test_local_svg_crop_keeps_doubly_clipped_strokes_and_authored_clips(tmp_path):
    album = tmp_path / "ink.docx"
    _fake_album(album, f'''<svg xmlns="{_SVG_NS}" viewBox="0 0 100 100" width="100" height="100">
      <defs>
        <clipPath id="paper"><path transform="matrix(1,0,0,-1,0,100)"
          d="M0 0H100V100H0Z" clip-rule="evenodd"/></clipPath>
        <clipPath id="ink"><path transform="matrix(1,0,0,-1,0,100)"
          d="M0 0H72V100H0Z" clip-rule="evenodd"/></clipPath>
      </defs>
      <rect width="100%" height="100%" fill="white"/>
      <g clip-path="url(#paper)"><g clip-path="url(#ink)">
        <path transform="matrix(1,0,0,-1,0,100)" stroke-width=".4" stroke="red" fill="none" d="M12 90 L90 25"/>
      </g></g>
    </svg>'''.encode())
    output = tmp_path / "crop.png"
    receipt = write_note_page(album, 1, output, box=[9, 56, 93, 66])
    assert receipt["rendered_from"] == "vector"
    with Image.open(output) as page:
        rgb = page.convert("RGB")
        assert (255, 0, 0) in rgb.crop((0, 0, 1350, page.height)).getdata()
        assert rgb.crop((1360, 0, page.width, page.height)).getextrema() == ((255, 255), (255, 255), (255, 255))


def test_traced_photo_reads_original_bitmap_instead_of_approximation(tmp_path):
    album = tmp_path / "traced-photo.docx"
    _fake_album(album, f'''<svg xmlns="{_SVG_NS}" width="20" height="10" data-inkimage-trace="color">
      <rect width="20" height="10" fill="blue"/>
    </svg>'''.encode())
    output = tmp_path / "raster.png"
    assert write_note_page(album, 1, output, box=[0, 0, 50, 100])["rendered_from"] == "bitmap"
    with Image.open(output) as page:
        assert page.size == (10, 10) and page.getpixel((5, 5)) == (255, 0, 255)


def test_unrelated_docx_zip_and_external_svg_are_not_read_as_note_pages(tmp_path):
    source, album = tmp_path / "picture.svg", tmp_path / "linked.docx"
    vector = f'<svg xmlns="{_SVG_NS}" width="20" height="10"><image href="https://example.invalid/paper.png"/></svg>'
    source.write_text(vector, encoding="utf-8")
    _fake_album(album, vector.encode())
    ordinary, unrelated = tmp_path / "ordinary.docx", tmp_path / "collection.sdocx"
    prepare_note_result("export", {"title": "Draft", "blocks": [{"kind": "paragraph", "runs": [{"text": "Example"}]}]},
                        target=ordinary)
    with ZipFile(unrelated, "w") as archive:
        archive.write(source, "picture.svg")
    output = tmp_path / "never.png"
    for path in (source, ordinary, unrelated):
        assert not inspect_notes([path], allow_album=True)["supported"]
        with pytest.raises(NoteConversionError) as error:
            write_note_page(path, 1, output)
        assert error.value.code == "unsupported_format"
    with pytest.raises(NoteConversionError, match="non-local"):
        write_note_page(album, 1, output)
    assert not output.exists()


def test_album_never_uses_external_picture_relationship(tmp_path):
    valid, tampered = tmp_path / "valid.docx", tmp_path / "external.docx"
    _fake_album(valid, f'<svg xmlns="{_SVG_NS}" width="20" height="10"/>'.encode())
    with ZipFile(valid) as src, ZipFile(tampered, "w") as dst:
        for name in src.namelist():
            value = src.read(name)
            if name.endswith("/document.xml.rels"):
                root = ET.fromstring(value)
                root[0].attrib.update(TargetMode="External", Target="https://example.invalid/note.png")
                value = ET.tostring(root)
            dst.writestr(name, value)
    assert not inspect_notes([tampered], allow_album=True)["supported"]
    with pytest.raises(NoteConversionError) as error:
        write_note_page(tampered, 1, tmp_path / "never.png")
    assert error.value.code == "unsupported_format"


@pytest.mark.parametrize("changes", [
    {"page": 0}, {"page": True}, {"page": 1.5}, {"page": 65}, {"box": [0, 0, 0, 100]},
    {"box": [0, 100, 90, 80]}, {"box": [0, 0, 101, 100]}, {"box": [0, 0, float("nan"), 100]},
    {"box": [0, 0, 100]}, {"source": {"path": "a", "attachment_id": "b"}}, {"output_path": "unexpected.png"},
])
def test_note_page_arguments_are_bounded_and_cannot_select_an_output_path(changes):
    with pytest.raises(NoteToolError, match="note_arguments_invalid"):
        validate_note_arguments("read_page", {"source": {"attachment_id": "a"}, "page": 1, **changes})


@pytest.mark.parametrize("extension", ["docx", "ycnote"])
def test_empty_review_checklist_is_explicit_and_separate_from_clean_draft(tmp_path, extension):
    args = {"title": "Review", "review_items": [], "format": extension}
    validate_note_arguments("export", args)
    target = tmp_path / f"review.{extension}"
    assert prepare_note_result("export", args, target=target)["block_count"] == 0
    if extension == "docx":
        with ZipFile(target) as archive:
            texts = list(ET.fromstring(archive.read("word/document.xml")).itertext())
    else:
        main = json.loads(target.read_text(encoding="utf-8"))["document"]["content"]["main"]
        texts = [block["value"] for block in main]
    assert "本次未列出待确认项。" in texts
    with pytest.raises(NoteToolError, match="note_arguments_invalid"):
        validate_note_arguments("export", {**args, "blocks": [{"kind": "paragraph", "runs": [{"text": "Clean"}]}]})
