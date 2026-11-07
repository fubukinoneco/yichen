import assert from "node:assert/strict";
import test from "node:test";

import type { ActivityContextEnvelope } from "../../../.tmp/yichen-contracts/index.js";
import { prepareAiConversationActivityContext } from "../src/ai/conversation-activity-context.js";

const context: ActivityContextEnvelope = {
  projection: {
    schema_version: 1,
    surface: {
      kind: "full_page",
      surface_id: "subpage:settings",
      title: "易辰设置",
    },
    workspace: {
      workspace_id: "workspace-01",
      display_name: "个人空间",
    },
    component: {
      component_id: "settings",
      instance_id: "settings-01",
      view_id: "general",
    },
    selection: {
      object_type: "settings.section",
      object_id: "general",
      committed_revision: 7,
    },
    available_capabilities: ["settings.read", "tools.catalog"],
    fields: [
      {
        key: "runtime.mode",
        value: { type: "string", value: "normal" },
        source: "system",
        committed_revision: null,
      },
      {
        key: "page.title",
        value: { type: "string", value: "易辰设置" },
        source: "system",
        committed_revision: null,
      },
    ],
  },
  authorized_objects: [
    {
      authorization_id: "auth-01",
      object: {
        object_type: "settings.section",
        object_id: "general",
        committed_revision: 7,
      },
      source: "explicit_user",
      allowed_fields: ["title"],
      granted_at_unix_ms: 1,
      expires_at_unix_ms: 2,
    },
  ],
};

test("disabled current-page information keeps only neutral conversation context", () => {
  const prepared = prepareAiConversationActivityContext(context, false);

  assert.equal(
    prepared.projection.surface.surface_id,
    "desktop:beichen-conversation",
  );
  assert.equal(prepared.projection.component, null);
  assert.equal(prepared.projection.selection, null);
  assert.deepEqual(prepared.authorized_objects, []);
  assert.deepEqual(prepared.projection.available_capabilities, [
    "settings.read",
    "tools.catalog",
  ]);
  assert.deepEqual(prepared.projection.fields, [
    context.projection.fields[0],
    {
      key: "yichen.page_info.enabled",
      value: { type: "boolean", value: false },
      source: "system",
      committed_revision: null,
    },
  ]);
});

test("enabled current-page information preserves the projected page grants", () => {
  const prepared = prepareAiConversationActivityContext(context, true);

  assert.equal(prepared.projection.surface, context.projection.surface);
  assert.equal(prepared.projection.component, context.projection.component);
  assert.equal(prepared.projection.selection, context.projection.selection);
  assert.equal(prepared.authorized_objects, context.authorized_objects);
  assert.deepEqual(prepared.projection.fields.at(-1), {
    key: "yichen.page_info.enabled",
    value: { type: "boolean", value: true },
    source: "system",
    committed_revision: null,
  });
});
