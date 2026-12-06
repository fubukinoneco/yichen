from __future__ import annotations

from pathlib import Path

import pytest

from core.yichen_llm_workbench import material_worker


class _FakePdfDocument:
    def __init__(self, pages: int) -> None:
        self.pages = pages
        self.closed = False
        self.page_reads = 0

    def __len__(self) -> int:
        return self.pages

    def __getitem__(self, index: int):
        self.page_reads += 1
        raise AssertionError(f"page {index} must not be read after the limit is exceeded")

    def close(self) -> None:
        self.closed = True


class _ImageObject:
    def __init__(self, bounds: tuple[float, float, float, float]) -> None:
        self.bounds = bounds

    def get_bounds(self) -> tuple[float, float, float, float]:
        return self.bounds


class _TextPage:
    def __init__(
        self,
        text: str,
        image_rectangles: list[tuple[float, float, float, float]] | None = None,
    ) -> None:
        self.text = text
        self.image_rectangles = image_rectangles or []
        self.closed = False

    def get_size(self) -> tuple[float, float]:
        return (100.0, 100.0)

    def get_objects(self, filter=None):
        del filter
        return [_ImageObject(bounds) for bounds in self.image_rectangles]

    def get_textpage(self):
        return self

    def get_text_bounded(self) -> str:
        return self.text

    def close(self) -> None:
        self.closed = True


class _TextPdfDocument:
    def __init__(
        self,
        pages: list[str],
        image_rectangles: list[list[tuple[float, float, float, float]]] | None = None,
    ) -> None:
        self.pages = pages
        self.image_rectangles = image_rectangles or [[] for _ in pages]
        self.reads = [0 for _ in pages]
        self.closed = False

    def __len__(self) -> int:
        return len(self.pages)

    def __getitem__(self, index: int) -> _TextPage:
        self.reads[index] += 1
        return _TextPage(self.pages[index], self.image_rectangles[index])

    def close(self) -> None:
        self.closed = True


def test_pdf_text_pages_rejects_oversized_document_without_silent_truncation(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    document = _FakePdfDocument(material_worker.MAX_PAGES + 1)
    monkeypatch.setattr(material_worker, "_pdf_document", lambda _path: document)

    with pytest.raises(material_worker._MaterialFailure) as captured:
        material_worker._pdf_text_pages(Path("oversized.pdf"), material_worker.MAX_PAGES)

    assert captured.value.code == "llm.workbench.material.page_limit_exceeded"
    assert document.page_reads == 0
    assert document.closed is True


@pytest.mark.parametrize("operation", [material_worker._probe, material_worker._extract])
def test_pdf_operations_return_stable_page_limit_error(
    monkeypatch: pytest.MonkeyPatch,
    tmp_path: Path,
    operation,
) -> None:
    source = tmp_path / "oversized.pdf"
    source.write_bytes(b"%PDF-fixture")
    document = _FakePdfDocument(material_worker.MAX_PAGES + 1)
    monkeypatch.setattr(material_worker, "_pdf_document", lambda _path: document)

    result = operation(
        {
            "input_path": str(source),
            "file_name": source.name,
            "max_input_bytes": material_worker.MAX_INPUT_BYTES,
            "max_output_bytes": material_worker.MAX_OUTPUT_TEXT_BYTES,
        }
    )

    assert result["ok"] is False
    assert result["code"] == "llm.workbench.material.page_limit_exceeded"
    assert document.page_reads == 0
    assert document.closed is True


def _normal_english_page(ordinal: int) -> str:
    return (
        f"Section {ordinal}. This is a normal machine-readable PDF page with "
        "enough words and numbers to support deterministic text extraction."
    )


def test_pdf_probe_indexes_are_bounded_uniform_and_include_edges() -> None:
    indexes = material_worker._uniform_sample_indexes(401, 32)
    assert len(indexes) == 32
    assert indexes[0] == 0
    assert indexes[-1] == 400
    assert indexes == sorted(set(indexes))
    assert max(right - left for left, right in zip(indexes, indexes[1:])) <= 13


def test_pdf_document_image_page_ratio_uses_the_exact_eighty_percent_boundary() -> None:
    assert material_worker._pdf_kind([True] * 4 + [False], 5) == "image"
    assert material_worker._pdf_kind([True] * 3 + [False], 4) == "text"
    assert material_worker._pdf_kind([True] * 26 + [False] * 6, 32) == "image"
    assert material_worker._pdf_kind([True] * 25 + [False] * 7, 32) == "text"


def test_pdf_page_requires_images_to_cover_eighty_percent_of_page_area() -> None:
    assert material_worker._pdf_open_page_is_image_dominant(
        _TextPage("hidden text", [(0.0, 0.0, 100.0, 80.0)])
    )
    assert not material_worker._pdf_open_page_is_image_dominant(
        _TextPage("normal text", [(0.0, 0.0, 50.0, 50.0)])
    )
    assert material_worker._pdf_open_page_is_image_dominant(
        _TextPage(
            "hidden text",
            [(0.0, 0.0, 60.0, 100.0), (40.0, 0.0, 100.0, 100.0)],
        )
    )
    assert not material_worker._pdf_open_page_is_image_dominant(
        _TextPage(
            "normal text",
            [(0.0, 0.0, 60.0, 60.0), (20.0, 20.0, 80.0, 80.0)],
        )
    )


def test_full_page_scan_with_text_layer_routes_ocr_but_local_illustration_stays_text(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    pages = [_normal_english_page(index) for index in range(5)]
    full_page = [[(0.0, 0.0, 100.0, 100.0)] for _ in range(4)] + [[]]
    scanned = _TextPdfDocument(pages, full_page)
    monkeypatch.setattr(material_worker, "_pdf_document", lambda _path: scanned)
    extracted, page_count, pdf_kind, warnings = material_worker._analyze_pdf_text(
        Path("scanned-with-hidden-text.pdf"),
        material_worker.MAX_PAGES,
        extract_full_text=True,
    )
    assert extracted == []
    assert page_count == 5
    assert pdf_kind == "image"
    assert warnings == []

    local_illustrations = [[(0.0, 0.0, 40.0, 40.0)] for _ in pages]
    text_pdf = _TextPdfDocument(pages, local_illustrations)
    monkeypatch.setattr(material_worker, "_pdf_document", lambda _path: text_pdf)
    extracted, page_count, pdf_kind, warnings = material_worker._analyze_pdf_text(
        Path("text-with-illustrations.pdf"),
        material_worker.MAX_PAGES,
        extract_full_text=True,
    )
    assert len(extracted) == page_count == 5
    assert pdf_kind == "text"
    assert warnings == []

    mixed_rectangles = full_page[:3] + local_illustrations[:2]
    mixed_pdf = _TextPdfDocument(pages, mixed_rectangles)
    monkeypatch.setattr(material_worker, "_pdf_document", lambda _path: mixed_pdf)
    extracted, page_count, pdf_kind, warnings = material_worker._analyze_pdf_text(
        Path("mixed-pages.pdf"),
        material_worker.MAX_PAGES,
        extract_full_text=True,
    )
    assert len(extracted) == page_count == 5
    assert pdf_kind == "text"
    assert warnings == []


def test_cjk_intercharacter_spaces_are_normalized_without_forcing_ocr() -> None:
    compact = "这是正常中文文本内容用于验证逐字空格规范化不会错误触发图像识别路径"
    spaced = " ".join(compact)
    normalized, collapsed = material_worker._normalize_pdf_text(spaced)
    assert normalized == compact
    assert collapsed == len(compact) - 1


def test_probe_reads_at_most_32_pages_and_full_extract_reads_each_page_once(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    pages = [_normal_english_page(index) for index in range(40)]
    probe_document = _TextPdfDocument(pages)
    monkeypatch.setattr(material_worker, "_pdf_document", lambda _path: probe_document)
    extracted, page_count, pdf_kind, warnings = material_worker._analyze_pdf_text(
        Path("normal.pdf"),
        material_worker.MAX_PAGES,
        extract_full_text=False,
    )
    assert extracted == []
    assert page_count == 40
    assert pdf_kind == "text"
    assert warnings == []
    assert sum(probe_document.reads) == 32
    assert probe_document.closed is True

    full_document = _TextPdfDocument(pages)
    monkeypatch.setattr(material_worker, "_pdf_document", lambda _path: full_document)
    extracted, page_count, pdf_kind, warnings = material_worker._analyze_pdf_text(
        Path("normal.pdf"),
        material_worker.MAX_PAGES,
        extract_full_text=True,
    )
    assert len(extracted) == page_count == 40
    assert pdf_kind == "text"
    assert warnings == []
    assert full_document.reads == [1] * 40
    assert full_document.closed is True
