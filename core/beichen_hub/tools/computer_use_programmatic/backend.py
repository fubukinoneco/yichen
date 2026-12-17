"""Fresh offline Chromium, with exactly one approved request per navigation."""

from __future__ import annotations

import asyncio
import os
from pathlib import Path
from tempfile import TemporaryDirectory
from typing import Any, Protocol

import httpx

from .contract import Fill, JobPlan, LoopbackTarget, MAX_BODY_BYTES, MAX_FORM_BYTES, MAX_READ_CHARS, Navigate, Read, Submit


class JobFailure(RuntimeError):
    """A safe, bounded diagnostic, without browser errors, URLs or page data."""


class JobFence(Protocol):
    def check(self) -> None: ...
    def begin_submit(self) -> None: ...
    def observe(self, step: int, text: str, truncated: bool) -> None: ...
    def verified(self, text: str) -> None: ...


class _NavigationBroker:
    def __init__(self, target: LoopbackTarget, client: httpx.AsyncClient, page: Any, fence: JobFence) -> None:
        self._target = target
        self._client = client
        self._page = page
        self._fence = fence
        self._expected: tuple[str, str] | None = None
        self._delivered = False
        self._error: str | None = None
        self._inflight: asyncio.Task[str] | None = None
        self._closed = False

    async def route(self, route: Any) -> None:
        expected = self._expected
        request = route.request
        if self._closed or expected is None or (request.method, request.url) != expected or not request.is_navigation_request():
            await self._abort(route)
            return
        # Popups and frames do not get to spend the main page's one request.
        try:
            is_main_frame = request.frame == self._page.main_frame
        except Exception:
            is_main_frame = False
        if not is_main_frame:
            await self._abort(route)
            return
        self._expected = None
        try:
            self._fence.check()
            method, _ = expected
            body: bytes | None = None
            if method == "POST":
                body = request.post_data_buffer or b""
                if (
                    request.headers.get("content-type") != "application/x-www-form-urlencoded"
                    or len(body) > MAX_FORM_BYTES
                ):
                    raise JobFailure("form_not_allowed")
                # Once handed to transport, a lost reply does not prove no effect.
                self._fence.begin_submit()
            self._inflight = asyncio.create_task(self._forward(expected, body))
            document = await self._inflight
            self._fence.check()
            # No target-supplied redirects, cookies, auth, reporting, or cache headers
            # reach Chromium. It renders the returned document without site networking.
            await route.fulfill(
                status=200,
                body=document,
                headers={
                    "Content-Type": "text/html; charset=utf-8",
                    "Cache-Control": "no-store",
                    "Referrer-Policy": "no-referrer",
                    "X-Content-Type-Options": "nosniff",
                    "Content-Security-Policy": (
                        "default-src 'none'; base-uri 'none'; style-src 'unsafe-inline'; "
                        "sandbox allow-forms allow-same-origin; "
                        f"form-action {self._target.origin}"
                    ),
                },
            )
            self._delivered = True
        except JobFailure as exc:
            self._error = str(exc)
            await self._abort(route)
        except httpx.HTTPError:
            self._error = "target_transport_failed"
            await self._abort(route)
        except asyncio.CancelledError:
            await self._abort(route)
        except Exception:
            self._error = "navigation_not_confirmed"
            await self._abort(route)
        finally:
            self._inflight = None

    async def _forward(self, expected: tuple[str, str], body: bytes | None) -> str:
        headers = {"Accept-Encoding": "identity", "Cache-Control": "no-store"}
        if body is not None:
            headers["Content-Type"] = "application/x-www-form-urlencoded"
        async with self._client.stream(*expected, content=body, headers=headers) as response:
            if (
                response.status_code != 200
                or response.headers.get("content-type", "").lower() != "text/html; charset=utf-8"
                or response.headers.get("content-encoding", "identity").lower() != "identity"
            ):
                raise JobFailure("target_response_rejected")
            received = bytearray()
            async for chunk in response.aiter_raw(chunk_size=8_192):
                self._fence.check()
                if len(received) + len(chunk) > MAX_BODY_BYTES:
                    raise JobFailure("target_body_too_large")
                received.extend(chunk)
        try:
            return received.decode("utf-8", errors="strict")
        except UnicodeDecodeError as exc:
            raise JobFailure("target_response_rejected") from exc

    @staticmethod
    async def _abort(route: Any) -> None:
        try:
            await route.abort("blockedbyclient")
        except Exception:
            pass  # Chromium may already have closed the receiving route.

    async def stop(self) -> None:
        self._closed = True
        self._expected = None
        inflight = self._inflight
        if inflight is not None and not inflight.done():
            inflight.cancel()
            await asyncio.gather(inflight, return_exceptions=True)

    async def navigate(self, path: str, *, submit: Any = None) -> None:
        self._fence.check()
        method = "GET" if submit is None else "POST"
        allowed = path in self._target.read_paths if method == "GET" else path == self._target.submit_path
        if not allowed:
            raise JobFailure("path_not_authorized")
        url = self._target.origin + path
        self._expected = (method, url)
        self._delivered = False
        self._error = None
        try:
            if submit is None:
                await self._page.goto(url, wait_until="domcontentloaded")
            else:
                async with self._page.expect_event("domcontentloaded"):
                    await submit.click()
        except Exception as exc:
            raise JobFailure(self._error or "navigation_not_confirmed") from exc
        finally:
            self._expected = None
        if not self._delivered or self._page.url != url:
            raise JobFailure(self._error or "navigation_not_confirmed")


class PlaywrightChromium:
    """Host-configured runtime; no install, CDP attach, personal profile or UI fallback."""

    def __init__(self, *, executable: Path, scratch_root: Path) -> None:
        if not executable.is_absolute() or not scratch_root.is_absolute():
            raise ValueError("programmatic runtime paths must be absolute")
        self._executable = executable.resolve(strict=True)
        self._scratch_root = scratch_root.resolve(strict=True)
        if (
            self._executable.name.lower() != "chrome-headless-shell.exe"
            or not self._executable.is_file()
            or not self._scratch_root.is_dir()
        ):
            raise ValueError("approved Chromium headless shell and scratch directory are required")

    async def run(self, target: LoopbackTarget, plan: JobPlan, fence: JobFence) -> None:
        fence.check()
        if os.name != "nt":
            raise JobFailure("browser_runtime_unavailable")
        try:
            from playwright.async_api import Error as BrowserError, async_playwright
        except ImportError as exc:
            raise JobFailure("browser_runtime_unavailable") from exc

        profile = TemporaryDirectory(prefix="programmatic-cu-", dir=self._scratch_root)
        try:
            private_root = profile.name
            runtime = async_playwright()
            context = None
            pending: list[asyncio.Task[Any]] = []
            try:
                startup = asyncio.create_task(runtime.start())
                pending.append(startup)
                playwright = await asyncio.shield(startup)
                env = {name: os.environ[name] for name in ("SystemRoot", "SystemDrive", "WINDIR") if name in os.environ}
                env.update({name: private_root for name in ("HOME", "USERPROFILE", "APPDATA", "LOCALAPPDATA", "TEMP", "TMP")})
                try:
                    launch = asyncio.create_task(playwright.chromium.launch_persistent_context(
                        Path(private_root) / "profile",
                        executable_path=self._executable,
                        headless=True,
                        chromium_sandbox=True,
                        env=env,
                        args=[
                            "--host-resolver-rules=MAP * ~NOTFOUND",
                            "--force-webrtc-ip-handling-policy=disable_non_proxied_udp",
                            "--no-proxy-server",
                        ],
                        offline=True,
                        java_script_enabled=False,
                        accept_downloads=False,
                        service_workers="block",
                        timeout=plan.timeout_seconds * 1_000,
                        downloads_path=private_root,
                    ))
                    pending.append(launch)
                    context = await asyncio.shield(launch)
                except BrowserError as exc:
                    raise JobFailure("browser_runtime_launch_failed") from exc
                context.set_default_timeout(plan.timeout_seconds * 1_000)
                async with httpx.AsyncClient(
                    transport=httpx.AsyncHTTPTransport(
                        verify=target._tls, trust_env=False, retries=0,
                        limits=httpx.Limits(max_connections=1, max_keepalive_connections=0),
                    ),
                    trust_env=False,
                    follow_redirects=False,
                    timeout=5.0,
                ) as client:
                    page = context.pages[0] if context.pages else await context.new_page()
                    async def close_socket(socket: Any) -> None:
                        await socket.close(code=1008, reason="programmatic CU does not allow WebSocket")
                    await context.route_web_socket("**/*", close_socket)
                    broker = _NavigationBroker(target, client, page, fence)
                    await context.route("**/*", broker.route)
                    try:
                        actions = asyncio.create_task(self._execute(plan, target, page, broker, fence))
                        pending.append(actions)
                        # Keep the Playwright waiter attached until the browser settles it.
                        await asyncio.shield(actions)
                    finally:
                        await broker.stop()
            finally:
                close = asyncio.create_task(self._close(runtime, context, pending))
                try:
                    closed = await asyncio.shield(close)
                except asyncio.CancelledError:
                    if not await close:
                        raise JobFailure("browser_cleanup_unconfirmed")
                    raise
                if not closed:
                    raise JobFailure("browser_cleanup_unconfirmed")
        finally:
            try:
                profile.cleanup()
            except OSError as exc:
                raise JobFailure("browser_cleanup_unconfirmed") from exc

    @staticmethod
    async def _close(runtime: Any, context: Any, pending: list[asyncio.Task[Any]]) -> bool:
        closed = True
        if context is not None:
            try:
                async with asyncio.timeout(2):
                    await context.close()
            except Exception:
                closed = False
        try:
            async with asyncio.timeout(2):
                await runtime.__aexit__(None, None, None)
        except Exception:
            closed = False
        if pending:
            settled, unsettled = await asyncio.wait(pending, timeout=1)
            for task in settled:
                if not task.cancelled():
                    task.exception()
            if unsettled:
                closed = False
        return closed

    @staticmethod
    async def _read(page: Any, test_id: str) -> str:
        return (await page.get_by_test_id(test_id).inner_text()).strip()

    async def _execute(
        self, plan: JobPlan, target: LoopbackTarget, page: Any, broker: _NavigationBroker, fence: JobFence,
    ) -> None:
        verify = plan.verify
        if verify is not None:
            await broker.navigate(verify.path)
            before = await self._read(page, verify.test_id)
            if before == verify.equals:
                raise JobFailure("readback_already_matches")
        for index, step in enumerate(plan.steps):
            fence.check()
            if isinstance(step, Navigate):
                await broker.navigate(step.path)
            elif isinstance(step, Read):
                value = await self._read(page, step.test_id)
                fence.observe(index, value[:MAX_READ_CHARS], len(value) > MAX_READ_CHARS)
            elif isinstance(step, Fill):
                editable = page.locator('textarea, input[type="text"]')
                await page.get_by_test_id(step.test_id).and_(editable).fill(step.text)
            elif isinstance(step, Submit) and target.submit_path is not None:
                form_button = page.locator('button[type="submit"]')
                await broker.navigate(target.submit_path, submit=page.get_by_test_id(step.test_id).and_(form_button))
        if verify is not None:
            await broker.navigate(verify.path)
            after = await self._read(page, verify.test_id)
            if after != verify.equals:
                raise JobFailure("readback_mismatch")
            fence.verified(after)
