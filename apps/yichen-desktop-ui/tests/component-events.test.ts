import assert from "node:assert/strict";
import test from "node:test";

import type {
  ComponentViewBinding,
  EventEnvelope,
} from "../../../.tmp/yichen-contracts/index.js";
import {
  COMPONENT_VIEW_ACTIVATED_EVENT,
  COMPONENT_VIEW_RELEASED_EVENT,
  windowActionFromComponentEvent,
} from "../src/core/component-events.js";

test("component events create and release only their bound frontend view", () => {
  const binding = componentBinding();
  const opened = windowActionFromComponentEvent(
    event(COMPONENT_VIEW_ACTIVATED_EVENT, binding),
  );
  assert.deepEqual(opened, {
    type: "window.component_projection_materialized",
    desktopId: "desktop.main",
    binding,
  });
  const closed = windowActionFromComponentEvent(
    event(COMPONENT_VIEW_RELEASED_EVENT, { ...binding, state: "released" }),
  );
  assert.deepEqual(closed, { type: "window.close", windowId: "binding-01" });
  assert.throws(() =>
    windowActionFromComponentEvent(
      event(COMPONENT_VIEW_ACTIVATED_EVENT, { ...binding, state: "released" }),
    ),
  );
});

function event(
  name: string,
  payload: ComponentViewBinding,
): EventEnvelope<ComponentViewBinding> {
  return {
    protocol_version: { major: 0, minor: 1 },
    trace: {
      trace_id: "0123456789abcdef0123456789abcdef",
      span_id: "0123456789abcdef",
      parent_span_id: null,
    },
    event_id: "event-01",
    event: name,
    sequence: 1,
    emitted_at_unix_ms: 1,
    payload,
  };
}

function componentBinding(): ComponentViewBinding {
  return {
    binding_id: "binding-01",
    instance_id: "instance-01",
    component_id: "fixture.component",
    component_version: "1.0.0",
    title: "Component Fixture",
    view_id: "fixture.component.view.summary",
    view_kind: "window",
    trust_level: "system",
    render_target: { kind: "host_builtin", renderer_id: "renderer.fixture" },
    geometry: {
      min_width: 320,
      min_height: 240,
      default_width: 700,
      default_height: 520,
      max_width: 800,
      max_height: 600,
      resizable: true,
    },
    desktop_session_id: "desktop-01",
    logical_desktop_id: "desktop.main",
    viewport_style_id: "fixture.component.style.default",
    style_profile_ref: "fixture.component.default",
    background_policy: "none",
    effect_ids: [],
    state: "active",
    revision: 1,
  };
}
