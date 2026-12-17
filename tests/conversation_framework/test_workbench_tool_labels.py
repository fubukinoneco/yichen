import json
from pathlib import Path

from core.conversation_framework.design_documents import DESIGN_REFS
from core.conversation_framework.engineering_tools import NOTE_ENGINEERING_OPERATIONS
from core.conversation_framework.public_media_tools import PUBLIC_MEDIA_REF
from core.shared.note_skill_contract import NOTE_TOOL_NAMES
from core.shared.sequence_skill_wire import SKILL_MATERIAL_DESCRIPTOR_REF, SKILL_READ_DESCRIPTOR_REF


def _desktop_labels() -> dict[str, str]:
    root = Path(__file__).resolve().parents[2]
    path = root / "apps/yichen-desktop-ui/src/modules/conversation/interactive-tool-labels.json"
    return json.loads(path.read_text(encoding="utf-8"))


def test_desktop_tool_labels_match_production_note_descriptors_and_names():
    labels = _desktop_labels()
    for descriptor_ref, operation in NOTE_ENGINEERING_OPERATIONS.items():
        assert labels.get(descriptor_ref) == NOTE_TOOL_NAMES[operation], descriptor_ref
    assert {ref for ref in labels if ref.startswith("tool-package:")} == {
        ref for ref in NOTE_ENGINEERING_OPERATIONS if ref.startswith("tool-package:")
    }
    assert labels.get(SKILL_MATERIAL_DESCRIPTOR_REF)
    assert labels.get(SKILL_READ_DESCRIPTOR_REF)


def test_design_and_public_media_operations_have_distinct_desktop_labels():
    labels = _desktop_labels()
    refs = {*DESIGN_REFS, PUBLIC_MEDIA_REF}
    names = {labels[ref].strip() for ref in refs}
    assert len(names) == len(refs) and not names.intersection({"", "工具调用"})
