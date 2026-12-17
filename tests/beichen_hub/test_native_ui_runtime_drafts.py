from __future__ import annotations

import asyncio
from copy import deepcopy
import os
from pathlib import Path
import sys
from urllib.parse import parse_qs, urlsplit

import pytest

sync_playwright = pytest.importorskip("playwright.sync_api").sync_playwright
UI = Path(__file__).resolve().parents[2] / "core/beichen_hub/native_ui"
DIMENSIONS = (
    "model_invocations", "model_input_tokens", "model_output_tokens", "tool_calls",
    "tool_active_milliseconds", "active_milliseconds", "retries", "proactive_contacts",
)
VIEW_ROUTES = {"persona-runtime": "/hub", "model-home": "/channels"}


def persisted_settings():
    return {
        "revision": 7,
        "personality_model": {
            "status": "ready", "revision": 1, "generation": 1,
            "user_max_concurrency": 8, "effective_concurrency": 1,
            "binding": {}, "routes": [],
        },
        "context_limits": {
            "max_context_tokens": 16384, "reserved_output_tokens": 1024,
            "max_model_output_tokens": 32000,
            "max_transcript_bytes": 65536, "compaction_target_ratio": 0.6,
            "max_input_tokens": 15360,
        },
        "conversation_debug": {"cot_enabled": False},
        "soft_budget": {
            "initial": dict.fromkeys(DIMENSIONS, 10),
            "renewal": dict.fromkeys(DIMENSIONS, 5),
            "no_progress_review_windows": 3,
        },
        "emergency_boundaries": {
            "max_active_seconds": 600, "interaction_timeout_seconds": 120,
            "max_consecutive_failed_tool_batches": 3, "crash_loop_fuse_count": 3,
            "default_hard_limits": {}, "default_wait_review_milliseconds": None,
        },
    }


@pytest.fixture(scope="module")
def browser():
    with pytest.MonkeyPatch.context() as patch:
        if sys.platform == "win32":
            patch.setattr(asyncio, "new_event_loop", asyncio.ProactorEventLoop)
        with sync_playwright() as playwright:
            options = {"headless": True}
            if os.environ.get("YICHEN_CHROMIUM_PATH"):
                options["executable_path"] = os.environ["YICHEN_CHROMIUM_PATH"]
            instance = playwright.chromium.launch(**options)
            try:
                yield instance
            finally:
                instance.close()


@pytest.fixture
def native_page(browser):
    page = browser.new_page(viewport={"width": 1100, "height": 900})
    state = {"settings": persisted_settings(), "posts": [], "failure": None,
             "defer": False, "pending": [], "errors": [], "requests": [], "initializations": []}
    page.on("pageerror", lambda error: state["errors"].append(str(error)))
    html = (UI / "index.html").read_text(encoding="utf-8")
    replacements = {
        "NATIVE_UI_STYLES": "", "NATIVE_UI_SCRIPTS": "",
        "TITLE": "Isolated runtime draft wiring", "EMBEDDED": "true",
        "ASSISTANT_AVATAR_TAG": "", "BRAND": "Fixture",
        "SURFACE_LABEL": "Fixture", "NAV_LABEL": "Fixture",
        "NAVIGATION": "", "FLOATING_CHAT": "",
    }
    for key, value in replacements.items():
        html = html.replace("{{" + key + "}}", value)

    def serve(route):
        request = route.request
        parsed = urlsplit(request.url)
        state["requests"].append({"path": parsed.path, "method": request.method})
        if parsed.path == "/":
            view = parse_qs(parsed.query).get("v3", ["persona-runtime"])[0]
            target = VIEW_ROUTES[view]
            route.fulfill(content_type="text/html", body=(
                f'<html><body><iframe src="{target}?embedded=1&v3={view}"></iframe></body></html>'
            ))
        elif parsed.path in VIEW_ROUTES.values():
            route.fulfill(content_type="text/html", body=html)
        elif parsed.path == "/api/module01/settings":
            if request.method == "GET":
                route.fulfill(json=state["settings"])
                return
            payload = request.post_data_json
            state["posts"].append(payload)
            assert payload["action"] == "update_runtime_policy"
            assert set(payload) <= {
                "action", "expected_revision", "context_limits", "soft_budget",
                "emergency_boundaries", "conversation_debug",
            }
            if state["failure"]:
                route.fulfill(status=400, json={"error": "fixture_rejected", "message": state["failure"]})
                return
            if payload["expected_revision"] != state["settings"]["revision"]:
                route.fulfill(status=409, json={"error": "fixture_conflict", "message": "module01 runtime settings revision conflict"})
                return
            for group in ("context_limits", "soft_budget", "emergency_boundaries", "conversation_debug"):
                if group in payload:
                    state["settings"][group].update(deepcopy(payload[group]))
            context = state["settings"]["context_limits"]
            context["max_input_tokens"] = context["max_context_tokens"] - context["reserved_output_tokens"]
            state["settings"]["revision"] += 1
            response = {
                "settings": deepcopy(state["settings"]),
                "receipt": {"receipt_id": "fixture-receipt", "actual_revision": state["settings"]["revision"]},
            }
            if state["defer"]:
                state["pending"].append((route, response))
            else:
                route.fulfill(json=response)
        elif parsed.path == "/api/llm/channels":
            route.fulfill(json={"channels": []})
        elif parsed.path == "/api/search/channels" and request.method == "GET":
            route.fulfill(json={
                "schema_version": "2.0", "revision": 0,
                "primary": {"beichen": "local_no_api", "workbench": "local_no_api"},
                "channels": [
                    {"channel_id": "local_no_api", "enabled": True, "default_limit": 5,
                     "request_timeout_seconds": 15, "credential_present": False, "availability": "available"},
                ],
            })
        elif parsed.path == "/api/settings":
            route.fulfill(json={"roles": {}, "role_routes": {}})
        else:
            route.abort()

    page.route("**/*", serve)

    def open_view(view="persona-runtime"):
        page.goto(f"http://127.0.0.1:8767/?v3={view}")
        frame = page.frames[1]
        shared = (UI / "shared.js").read_text(encoding="utf-8")
        for key, value in {"PATH": urlsplit(frame.url).path, "EMBEDDED": "true", "ASSISTANT_NAME_JSON": '"Fixture"', "ASSISTANT_AVATAR_ATTR_JSON": '""'}.items():
            shared = shared.replace("{{" + key + "}}", value)
        frame.add_script_tag(content=shared)
        for name in ("settings-primitives.js", "navigation.js", "bridges.js", "pagination.js", "memes.js", "model-connection.js", "model-local-speech.js", "model-channel-editor.js", "model.js", "search-channels.js", "persona.js", "persona-runtime.js"):
            frame.add_script_tag(content=(UI / name).read_text(encoding="utf-8"))
        button = "saveConversationDebug" if view == "persona-runtime" else "savePrimaryModel"

        def diagnostic():
            snapshot = frame.evaluate("""id => ({
              pathname: location.pathname,
              routeView: new URLSearchParams(location.search).get('v3'),
              declaredPath: typeof path === 'undefined' ? null : path,
              currentView: typeof v3View === 'undefined' ? null : v3View,
              bootstrapError: document.querySelector('#app .message.error')?.textContent.slice(0, 400) || null,
              expectedControl: Boolean(document.getElementById(id)),
              appChildCount: document.getElementById('app').children.length,
              domIds: [...document.querySelectorAll('#app [id]')].slice(0, 20).map(node => node.id),
              loaders: [typeof loadPersonaV3, typeof loadForgeChannels, typeof ensureV3RefreshToolbar],
            })""", button)
            return {**snapshot, "pageErrors": state["errors"], "requests": state["requests"][-16:]}

        initial = diagnostic()
        assert initial["pathname"] == initial["declaredPath"] == VIEW_ROUTES[view], initial
        assert initial["routeView"] == initial["currentView"] == view, initial
        assert initial["loaders"] == ["function", "function", "function"], initial
        frame.add_script_tag(content=(UI / "bootstrap.js").read_text(encoding="utf-8"))
        try:
            frame.wait_for_function("id => Boolean(document.getElementById(id)) || Boolean(document.querySelector('#app .message.error'))", arg=button)
            initialized = diagnostic()
            assert initialized["expectedControl"] and not initialized["bootstrapError"] and not initialized["pageErrors"], initialized
            state["initializations"].append(initialized)
            frame.locator("#" + button).wait_for()
        except Exception as error:
            raise AssertionError(f"Synthetic native page initialization failed: {diagnostic()}") from error
        frame.locator(".v3RefreshToolbar").wait_for()
        return frame

    try:
        yield page, state, open_view
        assert state["errors"] == []
    finally:
        page.close()


def wait_saved(frame, state_id):
    frame.wait_for_function("id => document.getElementById(id).textContent.startsWith('已保存')", arg=state_id)


def runtime_inputs(frame):
    return frame.evaluate("""() => Object.fromEntries([...document.querySelectorAll('.module01RuntimeForm input[type="number"]')]
      .map(input => [input.id, input.value]))""")


def open_migration_confirmation(page, frame):
    page.evaluate("""() => {
      const child = document.querySelector('iframe').contentWindow;
      const scope = {person_id:'synthetic-runtime-owner',personal_workspace_id:'synthetic-runtime-target',identity_epoch:1,worker_generation:1};
      const proposal = {proposal_id:'repair-' + 'a'.repeat(64),status:'awaiting_confirmation',kind:'maintenance',
        candidate_sha256:'b'.repeat(64),candidate:{owner_request:{canonical_memory_id:'synthetic-record'}}};
      window.runtimeMigrationActions = [];
      window.addEventListener('message', event => {
        const request = event.data;
        if (event.source !== child || event.origin !== location.origin || request?.source !== 'yichen.beichen.xingshi_formal') return;
        runtimeMigrationActions.push(request.action);
        let result, error;
        if (request.action === 'backup_reference' && request.payload.action === 'list') result = {references:[]};
        else if (request.action === 'repair_proposals') result = {proposals:[proposal]};
        else if (request.action === 'repair_owner' && request.payload.action === 'proposal_status'
          && request.payload.proposal_id === proposal.proposal_id) result = proposal;
        else error = 'fixture_unexpected_migration_action';
        child.postMessage({source:'yichen.desktop.xingshi_formal',version:1,request_id:request.request_id,
          ok:!error,...(error ? {error_code:error} : {result})}, location.origin);
      });
      child.postMessage({source:'yichen.desktop.xingshi_formal',version:1,ready:true,display_scope:scope}, location.origin);
    }""")
    frame.locator("#xingshiMigrationProposalSelect option[value^=repair]").wait_for(state="attached")
    proposal = "repair-" + "a" * 64
    frame.locator("#xingshiMigrationProposalSelect").select_option(proposal)
    frame.locator("#xingshiMigrationReview").click()
    frame.locator("#xingshiMigrationScopeConfirmed").wait_for()
    assert page.evaluate("runtimeMigrationActions") == ["backup_reference", "repair_proposals", "repair_owner"]
    return proposal


def test_concurrency_copy_matches_effective_limit_and_does_not_restore_a_control(native_page):
    _, state, open_view = native_page
    frame = open_view("model-home")
    text = frame.locator("#rolePage").inner_text()
    assert "有效上限固定为 1" in text
    assert "当前固定为 1，不开放修改。" in text
    assert "在“运行参数”中单独保存" not in text
    assert frame.locator("#rolePage .settings-field").filter(has_text="当前并发").locator("strong").inner_text() == "1"
    frame = open_view()
    assert frame.locator("#module01Concurrency").count() == 0
    assert frame.locator("#saveModule01Model").count() == 0
    assert state["posts"] == []
    print({"synthetic_native_initializations": state["initializations"]})


def test_independent_saves_preserve_other_drafts_and_apply_only_own_readback(native_page):
    page, state, open_view = native_page
    frame = open_view()
    frame.locator("#runtimeMaxContext").fill("00032768")
    frame.locator("#runtimeMaxModelOutput").fill("0016000")
    assert frame.locator("#runtimeMaxModelOutput").get_attribute("max") == "32000"
    frame.locator("#runtimeReservedOutput").fill("0002048")
    frame.locator("#initial_tool_calls").fill("00123")
    frame.locator("#renewal_retries").fill("0010")
    frame.locator("#hard_active_milliseconds").fill("22222")
    frame.locator("#runtimeWaitReview").fill("3000")
    frame.locator("#runtimeCotEnabled").check()
    proposal = open_migration_confirmation(page, frame)
    frame.locator("#xingshiMigrationScopeConfirmed").check()
    drafts = runtime_inputs(frame)
    frame.evaluate("window.originalForm=document.querySelector('.module01RuntimeForm');window.originalToolbar=document.querySelector('.v3RefreshToolbar')")
    frame.locator("#saveConversationDebug").click()
    wait_saved(frame, "conversationDebugState")
    assert runtime_inputs(frame) == drafts
    assert set(state["posts"][0]) == {"action", "expected_revision", "conversation_debug"}
    assert state["settings"]["context_limits"]["max_context_tokens"] == 16384
    assert state["settings"]["context_limits"]["max_model_output_tokens"] == 32000
    assert state["settings"]["soft_budget"]["initial"]["tool_calls"] == 10
    assert frame.locator("#module01RuntimeRevision").inner_text() == "8"
    assert frame.locator("#runtimeMaxInput").inner_text() == "15360"

    frame.locator("#runtimeCotEnabled").uncheck()
    frame.locator("#saveModule01Runtime").click()
    wait_saved(frame, "module01RuntimeState")
    assert frame.locator("#runtimeCotEnabled").is_checked() is False
    assert state["settings"]["conversation_debug"]["cot_enabled"] is True
    assert "conversation_debug" not in state["posts"][1]
    assert state["posts"][1]["expected_revision"] == 8
    assert frame.locator("#runtimeMaxContext").input_value() == "32768"
    assert frame.locator("#runtimeMaxModelOutput").input_value() == "16000"
    assert state["settings"]["context_limits"]["max_model_output_tokens"] == 16000
    assert frame.locator("#runtimeReservedOutput").input_value() == "2048"
    assert frame.locator("#initial_tool_calls").input_value() == "123"
    assert frame.locator("#renewal_retries").input_value() == "10"
    assert frame.locator("#runtimeMaxInput").inner_text() == "30720"
    assert frame.locator("#module01RuntimeRevision").inner_text() == "9"
    assert frame.evaluate("originalForm===document.querySelector('.module01RuntimeForm')&&originalToolbar===document.querySelector('.v3RefreshToolbar')")
    assert frame.locator("#xingshiMigrationProposalSelect").input_value() == proposal
    assert "synthetic-record" in frame.locator("#xingshiMigrationCandidate").inner_text()
    assert frame.locator("#xingshiMigrationScopeConfirmed").is_checked()
    assert page.evaluate("runtimeMigrationActions") == ["backup_reference", "repair_proposals", "repair_owner"]
    frame.locator("[data-refresh-now]").click()
    assert "存在未保存修改" in frame.locator("[data-refresh-state]").inner_text()


@pytest.mark.parametrize("group", ["debug", "runtime"])
def test_failed_save_preserves_both_groups_and_restores_the_button(native_page, group):
    _, state, open_view = native_page
    frame = open_view()
    frame.locator("#runtimeMaxContext").fill("32768")
    frame.locator("#initial_tool_calls").fill("123")
    frame.locator("#runtimeCotEnabled").check()
    drafts = runtime_inputs(frame)
    persisted = deepcopy(state["settings"])
    state["failure"] = "isolated save failure"
    button_id, state_id = (("saveConversationDebug", "conversationDebugState") if group == "debug"
                           else ("saveModule01Runtime", "module01RuntimeState"))
    frame.locator("#" + button_id).click()
    frame.wait_for_function("id => document.getElementById(id).textContent.includes('isolated save failure')", arg=state_id)
    assert runtime_inputs(frame) == drafts
    assert frame.locator("#runtimeCotEnabled").is_checked()
    assert frame.locator("#" + button_id).is_enabled()
    assert frame.locator(".v3RefreshToolbar").count() == 1
    assert state["settings"] == persisted
    assert len(state["posts"]) == 1


def test_cas_conflict_keeps_drafts_reports_external_change_and_never_retries_a_write(native_page):
    _, state, open_view = native_page
    frame = open_view()
    frame.locator("#runtimeMaxContext").fill("32768")
    frame.locator("#initial_tool_calls").fill("123")
    frame.locator("#runtimeCotEnabled").check()
    drafts = runtime_inputs(frame)
    state["settings"]["revision"] = 12
    state["settings"]["context_limits"]["max_context_tokens"] = 24576
    frame.locator("#saveConversationDebug").click()
    frame.wait_for_function("document.getElementById('conversationDebugState').textContent.includes('请核对后再保存')")
    assert "设置已变化，当前输入仍保留" in frame.locator("#conversationDebugState").inner_text()
    assert frame.locator("#module01RuntimeRevision").inner_text() == "12"
    assert runtime_inputs(frame) == drafts
    assert frame.locator("#runtimeCotEnabled").is_checked()
    assert len(state["posts"]) == 1
    assert state["settings"]["conversation_debug"]["cot_enabled"] is False
    assert frame.locator("#saveConversationDebug").is_enabled()


@pytest.mark.parametrize("group", ["debug", "runtime"])
def test_readback_preserves_edits_made_while_a_save_is_pending(native_page, group):
    page, state, open_view = native_page
    frame = open_view()
    frame.locator("#runtimeMaxContext").fill("32768")
    frame.locator("#runtimeCotEnabled").check()
    state["defer"] = True
    button_id, state_id = (("saveConversationDebug", "conversationDebugState") if group == "debug"
                           else ("saveModule01Runtime", "module01RuntimeState"))
    with page.expect_request(lambda request: request.method == "POST"):
        frame.locator("#" + button_id).click()
    frame.locator("#runtimeMaxContext").fill("65536")
    frame.locator("#runtimeCotEnabled").uncheck()
    assert len(state["pending"]) == 1
    route, response = state["pending"].pop()
    route.fulfill(json=response)
    wait_saved(frame, state_id)
    assert frame.locator("#runtimeMaxContext").input_value() == "65536"
    assert frame.locator("#runtimeCotEnabled").is_checked() is False
    assert frame.locator("#" + button_id).is_enabled()
    assert len(state["posts"]) == 1


def test_retired_dom_and_new_authenticated_document_do_not_reuse_old_drafts(native_page):
    page, state, open_view = native_page
    frame = open_view()
    frame.locator("#runtimeMaxContext").fill("32768")
    frame.locator("#runtimeCotEnabled").check()
    assert state["posts"] == []
    frame.evaluate("""() => {
      window.oldDebugSave = document.getElementById('saveConversationDebug').onclick;
      window.oldRuntimeSave = document.getElementById('saveModule01Runtime').onclick;
    }""")
    assert state["posts"] == []
    state["defer"] = True
    with page.expect_request(lambda request: request.method == "POST"):
        frame.locator("#saveConversationDebug").click()
    state["settings"] = persisted_settings()
    state["settings"]["revision"] = 20
    state["settings"]["context_limits"]["max_context_tokens"] = 8192
    frame.evaluate("loadModule01RuntimeSettings(app)")
    frame.locator("#runtimeMaxContext").fill("12288")
    route, response = state["pending"].pop()
    route.fulfill(json=response)
    frame.evaluate("Promise.resolve().then(oldDebugSave).then(oldRuntimeSave)")
    assert frame.locator("#runtimeMaxContext").input_value() == "12288"
    assert frame.locator("#runtimeCotEnabled").is_checked() is False
    assert frame.locator("#module01RuntimeRevision").inner_text() == "20"
    assert not frame.locator("#conversationDebugState").inner_text().startswith("已保存")
    assert len(state["posts"]) == 1

    frame = open_view()
    assert frame.locator("#runtimeMaxContext").input_value() == "8192"
    assert frame.locator("#runtimeCotEnabled").is_checked() is False
    assert frame.locator("#module01RuntimeRevision").inner_text() == "20"
    assert frame.evaluate("Object.values(sessionStorage).every(value => !value.includes('12288')&&!value.includes('32768'))")
