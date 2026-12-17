"""Mechanical note tool execution and bounded, passive draft serialization."""
from __future__ import annotations

from datetime import datetime, timezone
from hashlib import sha256
import json
from pathlib import Path
import re
from uuid import uuid4
import xml.etree.ElementTree as ET
from zipfile import ZIP_DEFLATED, ZipFile

from jsonschema import Draft202012Validator, validators

from .note_skill_contract import note_format, note_tool_schema


MAX_NOTE_SOURCE_BYTES = 160 * 1024 * 1024
MAX_NOTE_RESULT_BYTES = 162 * 1024 * 1024
MAX_DRAFT_BYTES = 60 * 1024
_BODY = "#222222"
_BLUE = "#205493"
_TEAL = "#0E5755"
_GREEN = "#296338"
_RED = "#AD2925"
_YELLOW = "#FFEB70"
_STYLES = {
    "body": {}, "structure": {"bold": True}, "enumerator": {"color": _BLUE},
    "topic": {"color": _BLUE, "bold": True}, "exact": {"underline": True},
    "definition": {"color": _TEAL}, "example": {"color": _GREEN},
    "confusable": {"color": _RED}, "judgment": {"color": _RED, "bold": True},
    "unresolved": {"highlight": _YELLOW},
}
_STYLE_FIELDS = ("color", "bold", "italic", "underline", "highlight")
_LABELS = {"definition": "定义", "example": "例证", "confusable": "易混", "judgment": "判定", "takeaway": "要点"}
_REVIEW_LABELS = {"unclear": "待确认", "conflict": "矛盾", "possible_error": "疑错", "suggestion": "建议"}
_LEVELS = ("first", "second", "third", "fourth")
_SAFE_TEXT = re.compile(r"[\x09\x0a\x20-\ud7ff\ue000-\ufffd\U00010000-\U0010ffff]+\Z")
_NoteArguments = validators.extend(Draft202012Validator, type_checker=Draft202012Validator.TYPE_CHECKER.redefine(
    "integer", lambda _, value: type(value) is int))


class NoteToolError(ValueError):
    def __init__(self, code):
        self.code = code
        super().__init__(code)


def validate_note_arguments(operation, arguments):
    if not _NoteArguments(note_tool_schema(operation)).is_valid(arguments):
        raise NoteToolError("note_arguments_invalid")
    if operation == "read_page" and "box" in arguments:
        left, top, right, bottom = arguments["box"]
        if not (left < right and top < bottom):
            raise NoteToolError("note_arguments_invalid")
    output = arguments.get("output_path")
    if output is not None and Path(output).suffix.casefold() != "." + note_format(operation, arguments):
        raise NoteToolError("note_output_format_mismatch")
    if operation != "export":
        return
    try:
        if len(json.dumps(arguments, ensure_ascii=False).encode("utf-8")) > MAX_DRAFT_BYTES:
            raise NoteToolError("note_draft_limit")
    except UnicodeError as error:
        raise NoteToolError("note_draft_text_invalid") from error
    _validate_text(arguments["title"])
    if not arguments["title"].strip():
        raise NoteToolError("note_draft_text_invalid")
    for item in arguments.get("review_items", ()):
        _validate_text(item["location"])
        _validate_text(item["text"])
    for block in arguments.get("blocks", ()):
        if block["kind"] == "table":
            grid = _table_grid(block)
            width = len(grid[0])
            if "column_weights" in block and len(block["column_weights"]) != width:
                raise NoteToolError("note_table_shape_invalid")
            runs = (run for row in block["rows"] for cell in row for run in cell["runs"])
        elif block["kind"] == "list":
            for item in block["items"]:
                _validate_text(item["marker"])
                if not item["marker"].strip() or any(ch in item["marker"] for ch in "\n\t"):
                    raise NoteToolError("note_list_marker_invalid")
            runs = (run for item in block["items"] for run in item["runs"])
        else:
            runs = iter(block["runs"])
        for item in runs:
            _validate_text(item["text"])


def _validate_text(value):
    if _SAFE_TEXT.fullmatch(value) is None:
        raise NoteToolError("note_draft_text_invalid")


def safe_source_name(value):
    leaf = re.split(r"[\\/]", value)[-1]
    leaf = re.sub(r'[\x00-\x1f<>:"|?*]', "_", leaf).strip(" .")
    if not leaf:
        return "note-input"
    path = Path(leaf)
    return "note-" + path.stem[:140] + path.suffix[:20]


def copy_note_bytes(reader, writer, size, *, limit, assert_current):
    if type(size) is not int or not 0 < size <= limit:
        raise NoteToolError("note_file_size_limit")
    observed = 0
    digest = sha256()
    while observed < size:
        assert_current()
        chunk = reader.read(min(1024 * 1024, size - observed))
        if not chunk:
            raise NoteToolError("note_file_changed")
        if writer.write(chunk) != len(chunk):
            raise OSError("incomplete note write")
        digest.update(chunk)
        observed += len(chunk)
    if reader.read(1):
        raise NoteToolError("note_file_changed")
    return digest.hexdigest()


def prepare_note_result(operation, arguments, *, sources=(), target=None, assert_current=lambda: None):
    """Execute only against host-staged inputs and a private, fresh target."""
    if operation in {"inspect", "convert", "read_page"}:
        from .note_conversion_client import run_conversion

        def cancelled():
            try:
                assert_current()
            except Exception:
                return True
            return False

        try:
            if operation == "inspect":
                return {"status": "inspected", **run_conversion(
                    "inspect", sources, options={"allow_album": True}, cancellation_check=cancelled)}
            if operation == "read_page":
                options = {key: arguments[key] for key in ("page", "box") if key in arguments}
                result = run_conversion("read_page", sources, target, options, cancellation_check=cancelled)
                assert_current()
                return result
            result = run_conversion("convert", sources, target, {"format": "docx", **arguments.get("options", {})},
                                    cancellation_check=cancelled)
            return {"status": "converted", **{key: value for key, value in result.items() if key != "output_path"}}
        except ValueError as error:
            code = getattr(error, "code", None)
            raise NoteToolError(code if code else "note_conversion_failed") from error
    if operation == "export":
        fmt = note_format(operation, arguments)
        _export(arguments, target, fmt)
        review = "review_items" in arguments
        return {"status": "exported", "format": fmt, "edition": "review_checklist" if review else "final_notes",
                "block_count": len(arguments["review_items"] if review else arguments["blocks"]),
                "layout_notes": (["list_numbering_preserved_as_fixed_labels"]
                                 if any(block["kind"] == "list" for block in arguments.get("blocks", ())) else [])}
    raise NoteToolError("note_arguments_invalid")


def _format(run, *, heading=False, header=False):
    return {"color": _BLUE if heading else _BODY, **({"bold": True} if heading or header else {}),
            **_STYLES[run.get("style", "body")],
            **{key: run[key] for key in _STYLE_FIELDS if key in run}}


def _labeled_runs(block):
    label = block.get("label")
    if label is None:
        return block["runs"]
    return [{"text": _LABELS[label] + "：", "style": label if label in _STYLES else "structure", "bold": True},
            *block["runs"]]


def _table_grid(block):
    rows = block["rows"]
    width = sum(cell.get("colspan", 1) for cell in rows[0])
    header = block.get("header_rows", 1)
    if not 1 <= width <= 8 or header > len(rows):
        raise NoteToolError("note_table_shape_invalid")
    grid = [[None] * width for _ in rows]
    for row_index, row in enumerate(rows):
        col = 0
        for cell in row:
            while col < width and grid[row_index][col] is not None:
                col += 1
            across, down = cell.get("colspan", 1), cell.get("rowspan", 1)
            if col + across > width or row_index + down > len(rows):
                raise NoteToolError("note_table_shape_invalid")
            if row_index < header < row_index + down:
                raise NoteToolError("note_table_header_span_invalid")
            for i in range(row_index, row_index + down):
                for j in range(col, col + across):
                    if grid[i][j] is not None:
                        raise NoteToolError("note_table_shape_invalid")
                    grid[i][j] = (row_index, col, cell)
            col += across
        if any(item is None for item in grid[row_index]):
            raise NoteToolError("note_table_shape_invalid")
    return grid


def _column_weights(block, width):
    return block.get("column_weights", [1] * width)


def _list_runs(item):
    return [{"text": item["marker"] + " ", "style": "structure"}, *item["runs"]]


def _export(arguments, target, fmt):
    title = {"text": arguments["title"], "style": "structure"}
    if "review_items" in arguments:
        blocks = [{"kind": "paragraph", "runs": [
            {"text": _REVIEW_LABELS[item["kind"]] + "：", "style": "structure",
             **({"highlight": _YELLOW} if item["kind"] != "suggestion" else {})},
            {"text": item["location"] + " · ", "style": "structure"}, {"text": item["text"]},
        ]} for item in arguments["review_items"]]
        if not blocks:
            blocks = [{"kind": "paragraph", "runs": [{"text": "本次未列出待确认项。"}]}]
    else:
        blocks = arguments["blocks"]
    if fmt == "ycnote":
        target.write_text(json.dumps(_native_note(title, blocks), ensure_ascii=False,
                                     separators=(",", ":")), encoding="utf-8")
        return
    with ZipFile(target, "x", compression=ZIP_DEFLATED) as archive:
        _write_docx(archive, title, blocks)


def _native_note(title, blocks):
    def native_runs(runs, **role):
        return [{"value": run["text"], "rowMargin": 1.35,
                 **({"type": run["script"]} if "script" in run else {}),
                 **{key: value for key, value in _format(run, **role).items() if value is not None}}
                for run in runs]

    def heading(runs, level):
        return {"type": "title", "level": _LEVELS[level - 1], "value": "",
                "valueList": native_runs(runs, heading=True)}

    main = [heading([title], 1), {"value": "\n"}]
    for block in blocks:
        if block["kind"] == "heading":
            main.append(heading(block["runs"], block["level"]))
        elif block["kind"] == "paragraph":
            indent = block.get("indent", 0)
            if indent:
                main.append({"value": "\u3000" * indent, "color": _BODY})
            main.extend(native_runs(_labeled_runs(block)))
        elif block["kind"] == "list":
            for index, item in enumerate(block["items"]):
                if index:
                    main.append({"value": "\n"})
                if indent := item.get("indent", 0):
                    main.append({"value": "\u3000" * indent, "color": _BODY})
                main.extend(native_runs(_list_runs(item)))
        else:
            rows = block["rows"]
            header = block.get("header_rows", 1)
            weights = _column_weights(block, len(_table_grid(block)[0]))
            main.append({"type": "table", "value": "",
                         "colgroup": [{"width": 560 * weight / sum(weights)} for weight in weights],
                         "trList": [{"height": 28, **({"pagingRepeat": True} if index < header else {}), "tdList": [
                             {"colspan": cell.get("colspan", 1), "rowspan": cell.get("rowspan", 1),
                              "value": native_runs(cell["runs"], header=index < header) or [{"value": ""}],
                              **({"backgroundColor": "#EDF0F3"} if index < header else {})} for cell in row]}
                             for index, row in enumerate(rows)]})
        main.append({"value": "\n"})
    return {"format": "yichen-notebook", "version": 1, "documentVersion": 1, "document": {
        "id": f"note_{uuid4()}", "title": title["text"], "revision": 0,
        "updatedAt": datetime.now(timezone.utc).isoformat(timespec="milliseconds").replace("+00:00", "Z"),
        "page": {"paper": "A4", "landscape": False, "margins": [22, 22, 22, 22]},
        "content": {"header": [], "main": main, "footer": []}, "leaves": [],
    }}


def _write_docx(archive, title, blocks):
    from .note_ooxml import q, write_package

    def w(parent, tag, **attributes):
        return ET.SubElement(parent, q("w", tag), {q("w", key): str(value) for key, value in attributes.items()})

    def paragraph(parent, runs, *, level=None, indent=0, title_line=False, header=False):
        p = w(parent, "p")
        pp = w(p, "pPr")
        if level is not None or title_line:
            w(pp, "keepNext")
        w(pp, "spacing", before=140 if level else 0, after=120 if level or title_line else 90,
          line=324, lineRule="auto")
        if indent:
            w(pp, "ind", left=360 * indent)
        if level is not None:
            w(pp, "outlineLvl", val=level - 1)
        for run in runs:
            r = w(p, "r")
            props = w(r, "rPr")
            style = _format(run, heading=level is not None or title_line, header=header)
            if style.get("bold"):
                w(props, "b")
            if style.get("italic"):
                w(props, "i")
            w(props, "color", val=style["color"][1:].upper())
            w(props, "sz", val=36 if title_line else 30 - 2 * level if level else 22)
            if style.get("underline"):
                w(props, "u", val="single")
            if style.get("highlight"):
                w(props, "shd", val="clear", fill=style["highlight"][1:].upper())
            if "script" in run:
                w(props, "vertAlign", val=run["script"])
            for piece in re.split(r"([\n\t])", run["text"]):
                if piece in ("\n", "\t"):
                    w(r, "br" if piece == "\n" else "tab")
                elif piece:
                    text = w(r, "t")
                    text.set("{http://www.w3.org/XML/1998/namespace}space", "preserve")
                    text.text = piece

    document = ET.Element(q("w", "document"))
    body = w(document, "body")
    paragraph(body, [title], title_line=True)
    for block in blocks:
        if block["kind"] == "list":
            for item in block["items"]:
                paragraph(body, _list_runs(item), indent=item.get("indent", 0))
            continue
        if block["kind"] != "table":
            paragraph(body, _labeled_runs(block), level=block.get("level"), indent=block.get("indent", 0))
            continue
        table = w(body, "tbl")
        props = w(table, "tblPr")
        w(props, "tblW", type="pct", w=5000)
        borders = w(props, "tblBorders")
        for edge in ("top", "left", "bottom", "right", "insideH", "insideV"):
            w(borders, edge, val="single", sz=4, color="B5BDC8")
        grid = w(table, "tblGrid")
        placements = _table_grid(block)
        header = block.get("header_rows", 1)
        weights = _column_weights(block, len(placements[0]))
        widths = [round(9412 * weight / sum(weights)) for weight in weights]
        for width in widths:
            w(grid, "gridCol", w=width)
        for index, row in enumerate(placements):
            tr = w(table, "tr")
            if index < header:
                w(w(tr, "trPr"), "tblHeader")
            for col, (start, left, cell) in enumerate(row):
                if left != col:
                    continue
                across, down = cell.get("colspan", 1), cell.get("rowspan", 1)
                tc = w(tr, "tc")
                tcp = w(tc, "tcPr")
                w(tcp, "tcW", type="dxa", w=sum(widths[col:col + across]))
                if across > 1:
                    w(tcp, "gridSpan", val=across)
                if down > 1:
                    w(tcp, "vMerge", val="restart" if index == start else "continue")
                if index < header:
                    w(tcp, "shd", val="clear", fill="EDF0F3")
                paragraph(tc, cell["runs"] if index == start else (), header=index < header)
    section = w(body, "sectPr")
    w(section, "pgSz", w=11906, h=16838)
    w(section, "pgMar", top=1247, right=1247, bottom=1247, left=1247, header=0, footer=0, gutter=0)
    write_package(archive, document, ET.Element(q("pkg", "Relationships")))
