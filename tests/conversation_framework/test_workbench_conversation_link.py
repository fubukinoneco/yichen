import pytest

from core.shared.workbench_control_wire import workbench_conversation_link


def test_link_matches_the_desktop_copy_format_without_a_live_turn_or_grant():
    project, conversation, agent = (f"{n:032x}" for n in (1, 7, 107))
    assert workbench_conversation_link("QA 空间/一", project, conversation, agent) == (
        "yichen://workbench/QA%20%E7%A9%BA%E9%97%B4%2F%E4%B8%80/"
        "00000000000000000000000000000001/00000000000000000000000000000007?"
        "agent_uid=0000000000000000000000000000006b")
    for args in [("", project, conversation, agent), ("a\nb", project, conversation, agent),
                 ("QA", project, conversation, agent + "&other=1")]:
        with pytest.raises(ValueError):
            workbench_conversation_link(*args)
