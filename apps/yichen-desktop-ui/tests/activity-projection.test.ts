import assert from "node:assert/strict";
import test from "node:test";

import type {
  ActivityAuthorizedObject,
  IdentityAuthStatus,
  RuntimeModeStatus,
} from "../../../.tmp/yichen-contracts/index.js";
import { buildActivityContextEnvelope } from "../src/app/activity-projection.js";

const auth: IdentityAuthStatus = {
  phase: "authenticated",
  setup_state: "ready",
  identity_count: 1,
  default_identity: null,
  identities: [],
  session_kind: "formal_device",
  person_id: "a".repeat(64),
  display_name: "Person",
  device_id: "b".repeat(32),
  personal_workspace_id: "c".repeat(32),
};

const mode: RuntimeModeStatus = {
  mode: "personal",
  revision: 4,
  capability_policy: {
    desktop_workspace: true,
    personal_workspace: true,
    workspace_client: true,
    personal_device_service: true,
    personal_browser: true,
    personal_beichen: true,
    circle_service: false,
    member_registration: false,
    server_forum: false,
    service_gateway: false,
  },
};

test("base activity projection contains only structured committed facts", () => {
  const envelope = buildActivityContextEnvelope(
    {
      surfaceKind: "system_surface",
      surfaceId: "system:profile",
      title: "个人信息",
      component: null,
      scope: "system",
      moduleId: "system.profile",
    },
    auth,
    mode,
  );

  assert.equal(envelope.authorized_objects.length, 0);
  assert.equal(envelope.projection.workspace?.workspace_id, "c".repeat(32));
  assert.deepEqual(envelope.projection.fields, [
    {
      key: "runtime.mode",
      value: { type: "string", value: "personal" },
      source: "committed",
      committed_revision: 4,
    },
    {
      key: "activity.scope",
      value: { type: "string", value: "system" },
      source: "system",
      committed_revision: null,
    },
    {
      key: "activity.module",
      value: { type: "string", value: "system.profile" },
      source: "system",
      committed_revision: null,
    },
  ]);
  assert.ok(
    envelope.projection.available_capabilities.includes("system.read_summary"),
  );
  const serialized = JSON.stringify(envelope.projection);
  for (const forbidden of ["body", "draft", "selection_text", "raw_text"]) {
    assert.equal(serialized.includes(forbidden), false);
  }
});

test("desktop context is a bounded window inventory, not page body collection", () => {
  const context = {
    surfaceKind: "desktop" as const, surfaceId: "desktop:personal", title: "桌面",
    component: null, scope: "desktop" as const, moduleId: "system.desktop",
  };
  const project = (titles: ReadonlyArray<string>) => buildActivityContextEnvelope(context, auth, mode, [], null, null, titles)
    .projection.fields.find((field) => field.key === "activity.windows")?.value;
  assert.deepEqual(project(["日历", "浏览器"]), { type: "string", value: '可见窗口共 2 个："日历"、"浏览器"' });
  const many = project(Array.from({ length: 100 }, () => "\u{10000}".repeat(100)));
  assert.ok(many?.type === "string");
  assert.ok(new TextEncoder().encode(many.value).length <= 768);
  assert.match(many.value, /仅列前 8 个/u);
  assert.deepEqual(project([]), { type: "string", value: "可见窗口共 0 个" });
});

test("authorized object grants are attached only when explicitly supplied", () => {
  const grant: ActivityAuthorizedObject = {
    authorization_id: "grant-01",
    object: {
      object_type: "journal.entry",
      object_id: "entry-01",
      committed_revision: 3,
    },
    source: "explicit_user",
    allowed_fields: ["journal.body"],
    granted_at_unix_ms: 10,
    expires_at_unix_ms: 20,
  };
  const envelope = buildActivityContextEnvelope(
    {
      surfaceKind: "desktop",
      surfaceId: "desktop:personal",
      title: "桌面",
      component: null,
      scope: "desktop",
      moduleId: "system.desktop",
    },
    auth,
    mode,
    [grant],
  );

  assert.deepEqual(envelope.authorized_objects, [grant]);
  const authorized = envelope.authorized_objects[0];
  assert.ok(authorized);
  assert.equal("content" in authorized, false);
});

test("activity projection follows the selected remote workspace instead of local identity", () => {
  const envelope = buildActivityContextEnvelope(
    {
      surfaceKind: "system_surface",
      surfaceId: "system:components",
      title: "组件",
      component: null,
      scope: "component",
      moduleId: "system.component_catalog",
    },
    auth,
    mode,
    [],
    null,
    { workspace_id: "server.family", display_name: "家庭工作区" },
  );
  assert.deepEqual(envelope.projection.workspace, {
    workspace_id: "server.family",
    display_name: "家庭工作区",
  });
});

test("resource selection projects only a reference and bounded activity facts", () => {
  const envelope = buildActivityContextEnvelope(
    {
      surfaceKind: "system_surface",
      surfaceId: "system:resource-explorer",
      title: "资源浏览",
      component: null,
      scope: "resource",
      moduleId: "system.resource_explorer",
    },
    auth,
    mode,
    [],
    {
      object_type: "resource.record",
      object_id: "resource-12",
      committed_revision: null,
    },
  );

  assert.deepEqual(envelope.projection.selection, {
    object_type: "resource.record",
    object_id: "resource-12",
    committed_revision: null,
  });
  assert.ok(
    envelope.projection.available_capabilities.includes(
      "resource.read_metadata",
    ),
  );
  assert.ok(
    envelope.projection.available_capabilities.includes(
      "activity.selection_reference",
    ),
  );
  assert.equal(JSON.stringify(envelope).includes("resource.body"), false);
});
