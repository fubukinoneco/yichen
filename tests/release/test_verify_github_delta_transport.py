from __future__ import annotations

from email.message import Message
from io import BytesIO
import json
from urllib.error import HTTPError

import pytest

from tools.verify import verify_github_delta_transport as transport


TOKEN = "inert-test-installation-credential"


class Response(BytesIO):
    def __init__(self, status, body=b"", headers=()):
        super().__init__(body)
        self.status = status
        self.reads = []
        self.headers = Message()
        for name, value in headers:
            self.headers[name] = value

    def read(self, count):
        self.reads.append(count)
        return super().read(count)


class FixtureOpener:
    def __init__(self):
        self.pending = []
        self.calls = []

    def open(self, request, *, timeout):
        assert timeout == 20 and request.get_method() == "GET"
        self.calls.append(request)
        response = self.pending.pop(0)
        if isinstance(response, Exception):
            raise response
        return response


def metadata(obj):
    return Response(200, json.dumps(obj).encode())


def test_full_probe_exact_tag_latest_and_bounded_asset_reads():
    opener = FixtureOpener()
    opener.pending.append(metadata({"total_count": 1, "repositories": [
        {"id": transport.REPOSITORY_ID, "private": True, "full_name": transport.REPOSITORY}]}))
    prior, served_ranges = None, []
    redirect_host = "https://release-assets.githubusercontent.com/synthetic?not-a-real-signed-url=x"
    for i, (version, text) in enumerate((("0.2.0", b"baseline synthetic content\n"),
                                         ("0.2.1", b"updated synthetic content\n"))):
        assets, fixture = transport.delta_fixture(version, prior, text)
        rows = [{"id": 100 + 10*i + n, "name": name, "state": "uploaded", "size": len(body),
                 "digest": f"sha256:{transport.sha(body)}"} for n, (name, body) in enumerate(assets.items())]
        opener.pending.append(metadata({"draft": False, "prerelease": False, "tag_name": f"v{version}", "assets": rows}))
        sample = fixture["example_range"]
        opener.pending.extend(Response(200, body) for name, body in assets.items() if name != sample["asset"])
        if i == 1:
            headers = Message()
            headers["Location"] = redirect_host
            opener.pending.append(HTTPError(transport.REPO_API, 302, "ignored", headers, BytesIO()))
        start, end = sample["start"], sample["end"]
        range_response = Response(206, assets[sample["asset"]][start:end + 1],
            [("Content-Range", f"bytes {start}-{end}/{fixture['asset_size_bytes']}")])
        opener.pending.append(range_response)
        served_ranges.append(range_response)
        prior = fixture["target"]["build_id"]

    result = transport.run(transport.Probe(TOKEN, opener))
    assert not opener.pending and not result["installable"]
    assert [(row["operation"], row["payload_bytes"], row["range_http_gets"]) for row in result["releases"]] == [
        ("repair", 27, 1), ("upgrade", 26, 2)]
    assert [row.reads for row in served_ranges] == [[28], [27]]
    assert opener.calls[1].full_url.endswith("/releases/tags/v0.2.0")
    assert opener.calls[8].full_url.endswith("/releases/latest")
    assert all(call.get_header("Authorization") == f"Bearer {TOKEN}" for call in opener.calls[:-1])
    assert opener.calls[-1].header_items() == [("Accept-encoding", "identity"), ("Range", "bytes=540672-540697")]
    assert TOKEN not in json.dumps(result) and redirect_host not in json.dumps(result)


@pytest.mark.parametrize(("status", "headers", "reason"), [(200, [], "exact_range_not_served"),
    (206, [("Content-Range", "bytes 0-2/10")], "wrong_content_range"),
    (206, [("Content-Range", "bytes 2-4/10"), ("Content-Encoding", "gzip")], "inexact_asset_headers")])
def test_rejects_oversized_and_misaddressed_range_before_body_read(status, headers, reason):
    opener = FixtureOpener()
    response = Response(status, b"bad response", headers)
    opener.pending.append(response)
    with pytest.raises(ValueError, match=reason):
        transport.Probe(TOKEN, opener).read_asset(1, 3, span=(2, 4, 10))
    assert response.reads == []


def test_refuses_wrong_scope_and_unapproved_redirect_without_following():
    opener = FixtureOpener()
    opener.pending.append(metadata({"total_count": 1, "repositories": [{"id": 42, "private": True}]}))
    with pytest.raises(ValueError, match="test_installation_scope_differs"):
        transport.run(transport.Probe(TOKEN, opener))
    assert len(opener.calls) == 1
    opener.pending.append(Response(302, headers=[("Location", "https://release-assets.githubusercontent.com@elsewhere.test/file")]))
    with pytest.raises(ValueError, match="test_cdn_location_invalid"):
        transport.Probe(TOKEN, opener).read_asset(1, 3, span=(2, 4, 10))
    assert len(opener.calls) == 2


def test_scope_only_finishes_before_checking_or_reading_any_release(monkeypatch, capsys):
    opener = FixtureOpener()
    opener.pending.append(metadata({"total_count": 1, "repositories": [
        {"id": transport.REPOSITORY_ID, "private": True, "full_name": transport.REPOSITORY}]}))
    monkeypatch.setenv(transport.TOKEN_ENV, TOKEN)
    monkeypatch.setattr(transport, "build_opener", lambda *_handlers: opener)
    monkeypatch.setattr("sys.argv", ["verify_github_delta_transport.py", "--scope-only"])

    transport.main()

    assert len(opener.calls) == 1
    assert opener.calls[0].full_url == f"{transport.API}/installation/repositories?per_page=2"
    result = json.loads(capsys.readouterr().out)
    assert result == {"repository": transport.REPOSITORY, "repository_id": transport.REPOSITORY_ID,
                      "scope": "test_installation_repository_verified", "transport_tested": False}
