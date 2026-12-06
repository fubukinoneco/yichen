import pytest

from core.beichen_hub.connectors.napcat_message import normalize_onebot_message


def test_cq_media_mentions_and_reply_are_decoded_before_media_processing():
    message, issues = normalize_onebot_message(
        "before[CQ:at,qq=123][CQ:image,file=abc.image][CQ:record,file=abc.amr]"
        "[CQ:video,file=abc.mp4][CQ:file,file_id=abc][CQ:reply,id=-123]after"
    )
    assert not issues
    assert [part["type"] for part in message] == ["text", "at", "image", "record", "video", "file", "reply", "text"]
    assert message[-2]["data"]["id"] == "-123"


def test_array_text_is_never_reinterpreted_or_mutated():
    original = [{"type": "text", "data": {"text": "[CQ:at,qq=all]"}}]
    result, issues = normalize_onebot_message(original)
    assert result == original and not issues
    assert original[0]["data"]["text"] == "[CQ:at,qq=all]"


def test_cq_decoding_is_single_pass_and_escaped_literal_is_not_an_action():
    result, _ = normalize_onebot_message("&#91;CQ:at,qq=all&#93; &amp;#91; [CQ:file,name=a&#44;b&amp;c]")
    assert result[0]["data"]["text"] == "[CQ:at,qq=all] &#91; "
    assert result[1]["data"]["name"] == "a,b&c"


def test_duplicate_attributes_remain_literal():
    result, _ = normalize_onebot_message("[CQ:at,qq=1,qq=all]")
    assert result == [{"type": "text", "data": {"text": "[CQ:at,qq=1,qq=all]"}}]


@pytest.mark.parametrize("value", ["", "unknown", -1, True, {}, None, "9" * 100])
def test_invalid_size_is_unknown_not_a_whole_event_failure(value):
    original = [{"type": "video", "data": {"file": "clip.mp4", "file_size": value,
                                            "size_bytes": value, "beichen_materialized": True}}]
    result, issues = normalize_onebot_message(original)
    assert result == [{"type": "video", "data": {"file": "clip.mp4"}}]
    assert issues == ("invalid_media_size",)
    assert original[0]["data"]["beichen_materialized"] is True


def test_numeric_size_is_retained_and_bounded_cq_tail_stays_text():
    result, issues = normalize_onebot_message("[CQ:image,file=x,file_size=000123]" * 300)
    assert result[0]["data"]["file_size"] == 123
    assert len(result) == 257
    assert result[-1]["type"] == "text"
    assert issues == ("cq_segment_limit",)


@pytest.mark.parametrize("url", ["HTTPS://example.com/Image.PNG?token=Case", " https://example.com/Image.PNG?token=Case "])
def test_http_url_is_canonicalized_without_changing_case_sensitive_resource(url):
    result, _ = normalize_onebot_message([{"type": "image", "data": {"url": url}}])
    assert result[0]["data"]["url"] == "https://example.com/Image.PNG?token=Case"
