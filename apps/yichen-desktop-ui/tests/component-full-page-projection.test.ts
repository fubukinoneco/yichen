import assert from "node:assert/strict";
import test from "node:test";

import type {
  ComponentSummary,
  ComponentViewBinding,
} from "../../../.tmp/yichen-contracts/index.js";
import type { ComponentProjectionWindow } from "../src/components/component-full-page-projection.js";
import {
  activateComponentFullPageProjection,
  ComponentFullPageOperationGate,
  resolveComponentFullPageProjection,
  restoreComponentWindowProjection,
} from "../src/components/component-full-page-projection.js";

function journalSummary(): ComponentSummary {
  return {
    component_id: "yichen.journal",
    component_version: "0.2.0",
    display_name: "日志",
    summary: "Journal",
    icon_ref: "icon.journal",
    provider_id: "provider.yichen",
    trust_level: "system",
    instance_policy: { kind: "multi" },
    instance_scope: "person",
    workspace_applicability: "personal_only",
    service_mode: "local_only",
    temporary_identity_allowed: false,
    enabled: true,
    view_ids: [
      "yichen.journal.view.document.full_page",
      "yichen.journal.view.document.window",
    ],
    views: [
      {
        view_id: "yichen.journal.view.document.full_page",
        surface_id: "yichen.journal.surface.document",
        kind: "full_page",
        default_viewport_style_id: "yichen.journal.style.writing_desk",
      },
      {
        view_id: "yichen.journal.view.document.window",
        surface_id: "yichen.journal.surface.document",
        kind: "window",
        default_viewport_style_id: "yichen.journal.style.quick_capture",
      },
    ],
    default_view_id: "yichen.journal.view.document.window",
    default_viewport_style_id: "yichen.journal.style.quick_capture",
    viewport_styles: [
      {
        viewport_style_id: "yichen.journal.style.quick_capture",
        display_name: "速记",
        purpose: "Window",
        supported_view_ids: ["yichen.journal.view.document.window"],
        geometry: geometry(),
        style_profile_ref: "yichen.journal.style.quick_capture",
        background_policy: "none",
        effect_ids: [],
      },
      {
        viewport_style_id: "yichen.journal.style.writing_desk",
        display_name: "写作台",
        purpose: "Full page",
        supported_view_ids: [
          "yichen.journal.view.document.full_page",
          "yichen.journal.view.document.window",
        ],
        geometry: geometry(),
        style_profile_ref: "yichen.journal.style.writing_desk",
        background_policy: "none",
        effect_ids: [],
      },
    ],
  };
}

function componentWindow(): ComponentProjectionWindow {
  return {
    id: "window-journal",
    kind: "component_view",
    contextRef: "journal-01",
    bindingId: "binding-journal",
    bindingRevision: 1,
    instanceId: "journal-01",
    componentId: "yichen.journal",
    viewId: "yichen.journal.view.document.window",
    desktopSessionId: "desktop-personal",
    renderTarget: {
      kind: "host_builtin",
      renderer_id: "renderer.journal_document",
    },
    viewportStyleId: "yichen.journal.style.quick_capture",
    styleProfileRef: "yichen.journal.style.quick_capture",
    businessObjectRef: null,
    title: "日志",
    rect: { x: 40, y: 40, width: 560, height: 420 },
    minWidth: 440,
    minHeight: 320,
    maxWidth: 760,
    maxHeight: 720,
    resizable: true,
    locked: false,
    desktopId: "desktop.main",
    hidden: false,
    zIndex: 1,
    maximized: false,
    restoreRect: null,
  };
}

test("same-surface full-page resolution uses the declared writing-desk default", () => {
  const resolved = resolveComponentFullPageProjection(
    componentWindow(),
    journalSummary(),
  );
  assert.deepEqual(resolved, {
    status: "resolved",
    viewId: "yichen.journal.view.document.full_page",
    viewportStyleId: "yichen.journal.style.writing_desk",
  });
});

test("missing or unrelated full-page views are rejected without inventing a projection", () => {
  const summary = journalSummary();
  summary.views = summary.views.filter((view) => view.kind !== "full_page");
  summary.view_ids = summary.views.map((view) => view.view_id);
  assert.deepEqual(
    resolveComponentFullPageProjection(componentWindow(), summary),
    { status: "unsupported", reason: "full_page_unavailable" },
  );
});

test("activation and restore reuse the exact binding id and original projection", async () => {
  const window = componentWindow();
  const resolution = resolveComponentFullPageProjection(
    window,
    journalSummary(),
  );
  assert.equal(resolution.status, "resolved");
  if (resolution.status !== "resolved") return;
  const calls: Array<ReadonlyArray<string | number>> = [];
  const activate = async (
    instanceId: string,
    revision: number,
    viewId: string,
    desktopId: string,
    styleId: string,
  ) => {
    calls.push([instanceId, revision, viewId, desktopId, styleId]);
    return binding(viewId, styleId, calls.length, calls.length === 1);
  };
  const projected = await activateComponentFullPageProjection(
    window,
    resolution,
    7,
    activate,
  );
  assert.equal(projected.binding.binding_id, window.bindingId);
  assert.equal(projected.session.componentId, window.componentId);
  const restored = await restoreComponentWindowProjection(
    projected.session,
    7,
    activate,
  );
  assert.equal(restored.binding_id, window.bindingId);
  assert.equal(restored.view_id, window.viewId);
  assert.deepEqual(
    calls.map((call) => call.slice(2)),
    [
      [
        "yichen.journal.view.document.full_page",
        "desktop.main",
        "yichen.journal.style.writing_desk",
      ],
      [
        "yichen.journal.view.document.window",
        "desktop.main",
        "yichen.journal.style.quick_capture",
      ],
    ],
  );
});

test("operation gate ignores repeated open and close attempts", () => {
  const gate = new ComponentFullPageOperationGate();
  const opening = gate.beginOpen("window-journal");
  assert.ok(opening !== null);
  assert.equal(gate.beginOpen("window-journal"), null);
  assert.equal(gate.commitOpen(opening), true);
  const closing = gate.beginClose("window-journal");
  assert.ok(closing !== null);
  assert.equal(gate.beginClose("window-journal"), null);
  gate.abortClose(closing);
  const retry = gate.beginClose("window-journal");
  assert.ok(retry !== null);
  assert.equal(gate.commitClose(retry), true);
  assert.equal(gate.isIdle(), true);
});

function binding(
  viewId: string,
  styleId: string,
  revision: number,
  fullPage: boolean,
): ComponentViewBinding {
  return {
    binding_id: "binding-journal",
    instance_id: "journal-01",
    component_id: "yichen.journal",
    component_version: "0.2.0",
    title: "日志",
    view_id: viewId,
    view_kind: fullPage ? "full_page" : "window",
    trust_level: "system",
    render_target: {
      kind: "host_builtin",
      renderer_id: "renderer.journal_document",
    },
    geometry: geometry(),
    desktop_session_id: "desktop-personal",
    logical_desktop_id: "desktop.main",
    viewport_style_id: styleId,
    style_profile_ref: styleId,
    background_policy: "none",
    effect_ids: [],
    state: "active",
    revision,
  };
}

function geometry() {
  return {
    min_width: 440,
    min_height: 320,
    default_width: 560,
    default_height: 420,
    max_width: 1_200,
    max_height: 900,
    resizable: true,
  };
}
