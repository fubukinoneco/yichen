import json
import re
from types import SimpleNamespace
from xml.etree import ElementTree
from zipfile import ZipFile

from core.beichen_hub.capabilities.builtins import _ListCapabilitiesHandler
from core.beichen_hub.sequence_protocol.note_organizing import note_organizing_protocol_provider
from core.beichen_hub.sequence_protocol.official_skills import read_official_skill
from core.shared.note_skill_contract import NOTE_SKILL_ID, NOTE_SKILL_VERSION, note_tool_schema
from core.shared.note_ooxml import NS, q
from core.shared.note_skill_documents import prepare_note_result, validate_note_arguments


def test_vendor_keywords_disclose_the_same_readable_official_skill():
    protocols = note_organizing_protocol_provider().load()
    protocol, = protocols
    name, package = read_official_skill(protocol)
    assert name == "note-organizing" and protocol.version == NOTE_SKILL_VERSION
    service = SimpleNamespace(snapshot=lambda **_: SimpleNamespace(protocols=protocols))
    context = SimpleNamespace(catalog_snapshot=SimpleNamespace(disclosure_capabilities=()))
    for query in ("三星", "华为", "Huawei", ".sdocx", ".HiNote", "局部放大"):
        result = _ListCapabilitiesHandler(service).execute({"query": query}, context)
        assert [card["target_id"] for card in result["cards"]] == [NOTE_SKILL_ID]
    assert "beichen.notes.read_page" in package.body
    assert "source_pages" in package.body
    assert set(note_tool_schema("read_page")["required"]) == {"source", "page"}


def test_skill_export_examples_can_be_passed_to_the_actual_tool(tmp_path):
    protocol, = note_organizing_protocol_provider().load()
    _, package = read_official_skill(protocol)
    examples = [json.loads(x) for x in re.findall(r'`(\{"title":.*?\})`', package.body)]
    assert [set(item) for item in examples] == [
        {"title", "output_path", "blocks"}, {"title", "output_path", "review_items"}]
    assert examples[0]["output_path"] != examples[1]["output_path"]
    assert {block["kind"] for block in examples[0]["blocks"]} == {"heading", "paragraph", "table", "list"}
    for item in examples:
        validate_note_arguments("export", item)
        validate_note_arguments("export", {key: value for key, value in item.items() if key != "output_path"})
        target = tmp_path / item["output_path"]
        prepare_note_result("export", {**item, "output_path": str(target)}, target=target)
        with ZipFile(target) as archive:
            root = ElementTree.fromstring(archive.read("word/document.xml"))
        headings = ["".join(p.itertext()) for p in root.findall("w:body/w:p", NS)]
        assert headings[0] == item["title"] and headings.count(item["title"]) == 1
        rows = root.findall(".//w:tbl/w:tr", NS)
        if "blocks" in item:
            assert len(rows) == 2 and not root.findall(".//w:tblHeader", NS)
            assert rows[0].find("w:tc/w:tcPr/w:vMerge", NS).get(q("w", "val")) == "restart"
            assert rows[1].find("w:tc/w:tcPr/w:vMerge", NS).get(q("w", "val")) == "continue"
            assert ["".join(row.findall("w:tc", NS)[1].itertext()) for row in rows] == ["乙", "丙"]
        else:
            assert not rows and item["review_items"][0]["text"] in "".join(root.itertext())


def test_skill_two_row_header_preserves_merges_and_cell_break(tmp_path):
    protocol, = note_organizing_protocol_provider().load()
    _, package = read_official_skill(protocol)
    block, = [json.loads(x) for x in re.findall(r'`(\{"kind":"table",.*?\})`', package.body)]
    target = tmp_path / "header.docx"
    args = {"title": "Header", "blocks": [block], "output_path": str(target)}
    validate_note_arguments("export", args)
    prepare_note_result("export", args, target=target)
    with ZipFile(target) as archive:
        root = ElementTree.fromstring(archive.read("word/document.xml"))
    rows = root.findall(".//w:tbl/w:tr", NS)
    assert len(rows) == 2
    for row, action in zip(rows, ("restart", "continue"), strict=True):
        assert row.find("w:trPr/w:tblHeader", NS) is not None
        assert len(row.findall("w:tc", NS)) == 3
        assert [node.get(q("w", "val")) for node in row.findall("w:tc/w:tcPr/w:vMerge", NS)] == [action, action]
    assert [node.tag for node in rows[0].find("w:tc/w:p/w:r", NS) if node.tag != q("w", "rPr")] == [
        q("w", "t"), q("w", "br"), q("w", "t")]
    assert ["".join(cell.itertext()) for cell in rows[1].findall("w:tc", NS)] == ["", "", "子类"]
