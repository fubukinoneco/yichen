"""Picklable web components that do not import the runtime test suites on spawn."""

from __future__ import annotations

import multiprocessing

from core.yichen_llm_workbench.web_open import (
    ManagedRobotsPolicyResult,
    WebFetchBudget,
    WebHttpResponse,
)
from core.yichen_llm_workbench.web_readers import WebReaderRegistry


class OnePageTransport:
    bounded_execution = True
    transport_ref = "test.web.transport"

    def fetch(self, target, *, limits, deadline, budget: WebFetchBudget):
        del target, limits, deadline, budget
        body = b"<html><title>Primary record</title><body>verified public fact</body></html>"
        return WebHttpResponse(
            status_code=200,
            headers={"content-type": "text/html; charset=utf-8"},
            compressed_body=body,
            decoded_body=body,
            transfer_payload_bytes=len(body),
            decompressed_bytes=len(body),
        )


class FixturePageTransport:
    transport_ref = "test.web.fixture-transport"

    def __init__(
        self,
        body: bytes,
        *,
        status_code: int = 200,
        content_type: str = "text/html; charset=utf-8",
    ) -> None:
        self.body = body
        self.status_code = status_code
        self.content_type = content_type

    def fetch(self, target, *, limits, deadline, budget: WebFetchBudget):
        del target, limits, deadline, budget
        return WebHttpResponse(
            status_code=self.status_code,
            headers={"content-type": self.content_type},
            compressed_body=self.body,
            decoded_body=self.body,
            transfer_payload_bytes=len(self.body),
            decompressed_bytes=len(self.body),
        )


class CountingPageTransport(OnePageTransport):
    def __init__(self) -> None:
        self._calls = multiprocessing.get_context("spawn").Value("i", 0)

    @property
    def calls(self) -> int:
        with self._calls.get_lock():
            return int(self._calls.value)

    def fetch(self, target, *, limits, deadline, budget: WebFetchBudget):
        with self._calls.get_lock():
            self._calls.value += 1
        return super().fetch(
            target,
            limits=limits,
            deadline=deadline,
            budget=budget,
        )


class SecretRedirectTransport:
    transport_ref = "test.web.secret-redirect-transport"

    def fetch(self, target, *, limits, deadline, budget: WebFetchBudget):
        del limits, deadline, budget
        if target.request_target == "/start":
            body = b"redirect"
            return WebHttpResponse(
                status_code=302,
                headers={"location": "https://second.test/final?token=redirect-secret"},
                compressed_body=body,
                decoded_body=body,
                transfer_payload_bytes=len(body),
                decompressed_bytes=len(body),
            )
        body = b"<html><body>redirected public record</body></html>"
        return WebHttpResponse(
            status_code=200,
            headers={"content-type": "text/html; charset=utf-8"},
            compressed_body=body,
            decoded_body=body,
            transfer_payload_bytes=len(body),
            decompressed_bytes=len(body),
        )


class AllowRobotsPolicy:
    bounded_execution = True
    policy_ref = "test.web.robots"

    def allowed_target(self, _page_target, _robots_target, *, deadline: float):
        del deadline
        return ManagedRobotsPolicyResult(
            allowed=True,
            transfer_payload_bytes=0,
            decompressed_bytes=0,
        )


class MeasuredRobotsPolicy(AllowRobotsPolicy):
    policy_ref = "test.web.robots.measured"

    def allowed_target(self, _page_target, _robots_target, *, deadline: float):
        del deadline
        return ManagedRobotsPolicyResult(
            allowed=True,
            transfer_payload_bytes=17,
            decompressed_bytes=19,
        )


class BoundedResolver:
    bounded_execution = True
    resolver_ref = "test.web.dns"

    def resolve(self, _hostname: str, _port: int, *, deadline: float):
        del deadline
        return ("93.184.216.34",)


class BoundedReaders:
    bounded_execution = True
    parser_execution_ref = "test.web.parser-worker"

    def __init__(self) -> None:
        self._inline = WebReaderRegistry(allow_inline_test_execution=True)

    def parse(self, content, **kwargs):
        return self._inline.parse(content, **kwargs)
