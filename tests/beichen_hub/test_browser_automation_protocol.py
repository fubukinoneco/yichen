from core.beichen_hub.sequence_protocol.browser_automation.http_text_fetch import (
    run,
)


def test_http_text_fetch_refuses_unclassified_file_url_without_reading(
    tmp_path,
) -> None:
    page = tmp_path / "page.html"
    page.write_text(
        "<html><head><style>body{}</style></head><body>"
        "<h1>Static page</h1><p>"
        + ("Readable content " * 20)
        + "</p><script>hidden()</script></body></html>",
        encoding="utf-8",
    )

    result = run(url=page.as_uri(), min_text_length=20)

    assert result["success"] is False
    assert result["route"] == "blocked"
    assert "text" not in result
