from copy import deepcopy
from types import SimpleNamespace

import pytest

from core.beichen_hub.contracts import ResponseConfirmationRequestItem, ResponseInputRequestItem
from core.beichen_hub.framework_content import interaction_question_text
from core.beichen_hub.information_control.adapters import LegacyHubResponseAdapter
from core.beichen_hub.xingshi_graph.safe_content import render_safe_ordered_content
from core.beichen_hub.delivery import _framework_checkpoint_preparation


@pytest.mark.parametrize("confirmation", [False, True])
def test_formal_question_keeps_original_structured_data_and_projects_only_readable_question(confirmation):
    item = (ResponseConfirmationRequestItem(interaction_id="wait_" + "1" * 32, prompt="Which target?", subject="Edit approval") if confirmation
            else ResponseInputRequestItem(interaction_id="wait_" + "2" * 32, prompt="Which target?",
                options=["First report", "I:/private/report.txt"], expected_format={"private": "not context"}))
    part = LegacyHubResponseAdapter._content_part(SimpleNamespace(response_id="question-response"), 0, item)
    original = part.model_dump(mode="json")
    frozen = deepcopy(original)
    assert original["data"]["prompt"] == "Which target?"
    assert original["data"]["interaction_id"] == item.interaction_id
    assert part.part_id == "question-response:part:0"
    rendered = render_safe_ordered_content([original])
    assert "prompt=Which target?" in rendered
    if confirmation:
        assert "subject=Edit approval" in rendered
        assert interaction_question_text(item) == "Edit approval\n\nWhich target?"
    else:
        assert interaction_question_text(item) == "Which target?"
        assert original["data"]["options"] == item.options
        assert "A=First report" in rendered and "B=[local-path omitted]" in rendered
    assert item.interaction_id not in rendered
    assert "expected_format" not in rendered and "not context" not in rendered
    assert original == frozen


@pytest.mark.parametrize("content_type", ["beichen.interaction.input_request", "beichen.interaction.confirmation_request"])
def test_question_readability_preserves_existing_redaction_and_utf8_budget(content_type):
    part = {"kind": "structured", "content_type": content_type, "data": {
        "subject": "Approval", "prompt": "Question I:/private/source.png data:image/png;base64,AAAA " + "中" * 2000,
        "interaction_id": "private-id", "metadata": {"secret": "never project"},
    }}
    text = render_safe_ordered_content([part])
    assert "prompt=Question" in text and "subject=Approval" in text
    assert "I:/private" not in text and "data:image" not in text
    assert "[local-path omitted]" in text and "[data-url omitted]" in text
    assert "private-id" not in text and "never project" not in text
    bounded = render_safe_ordered_content([part], max_output_bytes=91)
    assert len(bounded.encode("utf-8")) <= 91
    assert "\ufffd" not in bounded


def test_unrelated_structured_types_do_not_gain_prompt_or_subject_projection():
    assert render_safe_ordered_content([{"kind": "structured", "content_type": "unrelated", "data": {
        "prompt": "never expose", "subject": "nor this", "text": "existing safe text",
    }}]) == "structured(type=unrelated;text=existing safe text)"


@pytest.mark.parametrize("marker", [True, False, 1, "true", {"unexpected": "value"}])
def test_framework_checkpoint_preserves_only_the_known_boolean_question_projection_marker(marker):
    previous = {"framework_next_ordinal": 0, "framework_segment_count": 3, "framework_batch_size": 1,
                "framework_question_text_v1": marker, "unrelated": "must not be retained"}
    result = _framework_checkpoint_preparation(SimpleNamespace(reply_target=SimpleNamespace(adapter="yichen_framework")), previous, 1, 3)
    expected = {"framework_next_ordinal": 1, "framework_segment_count": 3, "framework_batch_size": 1}
    if type(marker) is bool:
        expected["framework_question_text_v1"] = marker
    assert result == expected
    assert previous["framework_next_ordinal"] == 0
