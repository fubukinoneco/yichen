import assert from "node:assert/strict";
import test from "node:test";

import type {
  ComponentCatalogSnapshot,
  ComponentInstanceRecord,
  ComponentSummary,
  WorkspacePageDeclaration,
} from "../../../.tmp/yichen-contracts/index.js";
import {
  beginComponentInstanceDestroyConfirmation,
  cancelComponentInstanceDestroyConfirmation,
  componentInstanceCapacityMessage,
  componentInstanceControlConfirmationPolicy,
  componentInstanceLabel,
  componentInstanceMenuActions,
  componentWindowViewportStyles,
  createComponentInstanceDestroyConfirmation,
  executeComponentInstanceDestroyConfirmation,
  executeComponentInstanceDestroyWithCleanup,
  failComponentInstanceDestroyConfirmation,
  preferredComponentInstance,
  projectComponentCatalog,
  resolveComponentWindowViewportStyle,
} from "../src/components/component-catalog-model.js";

function component(
  componentId: string,
  policy: ComponentSummary["instance_policy"],
): ComponentSummary {
  return {
    component_id: componentId,
    component_version: "1.0.0",
    display_name: componentId === "yichen.music_player" ? "音乐播放器" : "日志",
    summary: "registered",
    icon_ref:
      componentId === "yichen.music_player" ? "icon.music" : "icon.journal",
    provider_id: "system",
    trust_level: "system",
    instance_policy: policy,
    instance_scope: "workspace",
    workspace_applicability: "personal_only",
    service_mode: "local_only",
    temporary_identity_allowed: false,
    enabled: true,
    view_ids: [`${componentId}.view.main`],
    views: [
      {
        view_id: `${componentId}.view.main`,
        surface_id: `${componentId}.surface.main`,
        kind: "window",
        default_viewport_style_id: `${componentId}.style.default`,
      },
    ],
    default_view_id: `${componentId}.view.main`,
    default_viewport_style_id: `${componentId}.style.default`,
    viewport_styles: [
      {
        viewport_style_id: `${componentId}.style.default`,
        display_name: "标准",
        purpose: "完整操作",
        supported_view_ids: [`${componentId}.view.main`],
        geometry: {
          min_width: 320,
          min_height: 240,
          default_width: 640,
          default_height: 480,
          max_width: null,
          max_height: null,
          resizable: true,
        },
        style_profile_ref: `${componentId}.profile.default`,
        background_policy: "none",
        effect_ids: [],
      },
      {
        viewport_style_id: `${componentId}.style.summary`,
        display_name: "摘要",
        purpose: "其他视图",
        supported_view_ids: [`${componentId}.view.summary`],
        geometry: {
          min_width: 240,
          min_height: 180,
          default_width: 360,
          default_height: 240,
          max_width: null,
          max_height: null,
          resizable: true,
        },
        style_profile_ref: `${componentId}.profile.summary`,
        background_policy: "none",
        effect_ids: [],
      },
    ],
  };
}

function instance(
  instanceId: string,
  componentId: string,
  state: ComponentInstanceRecord["state"],
  createdAt: number,
): ComponentInstanceRecord {
  return {
    contract_version: 1,
    instance_id: instanceId,
    component_id: componentId,
    component_version: "1.0.0",
    person_id: "person-1",
    workspace_id: "workspace-1",
    desktop_session_id: "session-1",
    instance_label: null,
    state,
    revision: 1,
    created_at_unix_ms: createdAt,
  };
}

const page: WorkspacePageDeclaration = {
  schema_version: 1,
  workspace_id: "workspace-1",
  display_name: "个人工作区",
  kind: "local_personal",
  fixed_modules: [],
  components: [
    {
      component_id: "yichen.journal",
      required_version: "1.0.0",
      display_name: "日志旧名称",
      default_view_id: "legacy.view",
      availability: "available",
    },
    {
      component_id: "yichen.music_player",
      required_version: "1.0.0",
      display_name: "音乐播放器",
      default_view_id: "legacy.music_player",
      availability: "available",
    },
  ],
  missing_components: [],
};

test("catalog projection joins workspace declarations, registration metadata and live instances", () => {
  const catalog: ComponentCatalogSnapshot = {
    catalog: { generation: 4, catalog_hash: "hash" },
    components: [
      component("yichen.journal", { kind: "limited", max_instances: 2 }),
      component("yichen.music_player", { kind: "singleton" }),
    ],
  };
  const items = projectComponentCatalog(catalog, page, [
    instance("journal-old", "yichen.journal", "suspended", 10),
    instance("journal-new", "yichen.journal", "active", 20),
    instance("music-dead", "yichen.music_player", "destroyed", 30),
    {
      ...instance("other-workspace", "yichen.music_player", "active", 40),
      workspace_id: "workspace-2",
    },
  ]);

  assert.deepEqual(
    items.map((item) => item.componentId),
    ["yichen.journal", "yichen.music_player"],
  );
  assert.equal(items[0]?.displayName, "日志");
  assert.equal(items[0]?.defaultViewId, "yichen.journal.view.main");
  assert.deepEqual(
    items[0]?.instances.map((entry) => entry.instance_id),
    ["journal-new", "journal-old"],
  );
  const journal = items[0];
  assert.ok(journal);
  assert.equal(journal.mayCreateInstance, false);
  assert.equal(
    componentInstanceCapacityMessage(journal),
    "当前组件可创建实例上限为2，已满，请先清理旧实例。",
  );
  assert.equal(items[1]?.instances.length, 0);
  assert.equal(items[1]?.mayCreateInstance, true);
  assert.equal(preferredComponentInstance(journal)?.instance_id, "journal-new");
});

test("pending destruction holds capacity while destroyed instances release it", () => {
  const catalog: ComponentCatalogSnapshot = {
    catalog: { generation: 5, catalog_hash: "capacity-hash" },
    components: [
      component("yichen.journal", { kind: "limited", max_instances: 1 }),
    ],
  };
  const [pending] = projectComponentCatalog(catalog, page, [
    instance("journal-pending", "yichen.journal", "pending_destroy", 10),
  ]);
  assert.ok(pending);
  assert.equal(pending.instances.length, 0);
  assert.equal(pending.mayCreateInstance, false);
  assert.equal(
    componentInstanceCapacityMessage(pending),
    "当前组件可创建实例上限为1，已满，请先清理旧实例。",
  );

  const [destroyed] = projectComponentCatalog(catalog, page, [
    instance("journal-destroyed", "yichen.journal", "destroyed", 20),
  ]);
  assert.ok(destroyed);
  assert.equal(destroyed.instances.length, 0);
  assert.equal(destroyed.mayCreateInstance, true);
  assert.equal(componentInstanceCapacityMessage(destroyed), null);
});

test("instance commands expose lifecycle actions and mark destroy as dangerous", () => {
  const active = componentInstanceMenuActions(
    instance("journal-1", "yichen.journal", "active", 1),
  );
  assert.deepEqual(
    active.map((action) => action.action),
    ["activate", "suspend", "destroy"],
  );
  assert.equal(active.at(-1)?.dangerous, true);

  const suspended = componentInstanceMenuActions(
    instance("journal-2", "yichen.journal", "suspended", 1),
  );
  assert.deepEqual(
    suspended.map((action) => action.action),
    ["activate", "resume", "destroy"],
  );
  assert.equal(
    componentInstanceControlConfirmationPolicy("destroy"),
    "before_execution",
  );
  assert.equal(
    componentInstanceControlConfirmationPolicy("suspend"),
    "not_required",
  );
  assert.equal(
    componentInstanceControlConfirmationPolicy("resume"),
    "not_required",
  );
});

test("instance labels and style choices are projected without changing instance identity", () => {
  const record = {
    ...instance("journal-labeled", "yichen.journal", "active", 1),
    instance_label: "旅行日志",
  };
  const [item] = projectComponentCatalog(
    {
      catalog: { generation: 1, catalog_hash: "hash" },
      components: [
        component("yichen.journal", { kind: "limited", max_instances: 3 }),
      ],
    },
    page,
    [record],
  );
  assert.ok(item);
  assert.equal(componentInstanceLabel(item, record), "旅行日志");
  assert.deepEqual(
    componentWindowViewportStyles(item).map((style) => style.viewport_style_id),
    ["yichen.journal.style.default"],
  );
  assert.equal(record.instance_id, "journal-labeled");
});

test("opening an existing projection keeps its selected style unless one is explicitly requested", () => {
  const registration = component("yichen.journal", {
    kind: "limited",
    max_instances: 3,
  });
  const defaultStyle = registration.viewport_styles[0];
  assert.ok(defaultStyle);
  const focusedStyle = {
    ...defaultStyle,
    viewport_style_id: "yichen.journal.style.focused",
    style_profile_ref: "yichen.journal.profile.focused",
  };
  const withFocusedStyle = {
    ...registration,
    viewport_styles: [defaultStyle, focusedStyle],
  };

  assert.equal(
    resolveComponentWindowViewportStyle(
      withFocusedStyle,
      registration.default_view_id,
      null,
      focusedStyle.viewport_style_id,
    )?.viewport_style_id,
    focusedStyle.viewport_style_id,
  );
  assert.equal(
    resolveComponentWindowViewportStyle(
      withFocusedStyle,
      registration.default_view_id,
      defaultStyle.viewport_style_id,
      focusedStyle.viewport_style_id,
    )?.viewport_style_id,
    defaultStyle.viewport_style_id,
  );
});

test("destroy confirmation binds the instance identity and optimistic revision", () => {
  const target = {
    ...instance("journal-7", "yichen.journal", "active", 1),
    revision: 7,
  };
  const confirmation = createComponentInstanceDestroyConfirmation(
    { componentId: "yichen.journal", displayName: "日志" },
    target,
  );

  assert.equal(confirmation.request.risk, "destructive");
  assert.deepEqual(confirmation.request.binding, {
    plan_id: "component.instance.destroy:journal-7:7",
    plan_version: 1,
    target_type: "component.instance",
    target_id: "journal-7",
    expected_revision: 7,
  });
  assert.match(confirmation.request.title, /销毁.*日志.*实例/);
  assert.match(confirmation.request.summary, /不可撤销/);
});

test("destroy confirmation cancellation is inert and confirmation calls only destroy", async () => {
  const confirmation = createComponentInstanceDestroyConfirmation(
    { componentId: "yichen.journal", displayName: "日志" },
    { ...instance("journal-8", "yichen.journal", "suspended", 1), revision: 4 },
  );
  let calls = 0;

  assert.equal(cancelComponentInstanceDestroyConfirmation(confirmation), null);
  assert.equal(calls, 0);

  const started = beginComponentInstanceDestroyConfirmation(
    confirmation,
    confirmation.request.binding,
  );
  assert.equal(started.busy, true);
  assert.equal(cancelComponentInstanceDestroyConfirmation(started), started);

  const succeeded = await executeComponentInstanceDestroyConfirmation(
    started,
    confirmation.request.binding,
    async (instanceId, expectedRevision, action) => {
      calls += 1;
      assert.equal(instanceId, "journal-8");
      assert.equal(expectedRevision, 4);
      assert.equal(action, "destroy");
      return true;
    },
  );
  assert.equal(succeeded, true);
  assert.equal(calls, 1);

  const failed = failComponentInstanceDestroyConfirmation(
    started,
    "销毁未完成",
  );
  assert.equal(failed.busy, false);
  assert.equal(failed.error, "销毁未完成");
  assert.equal(cancelComponentInstanceDestroyConfirmation(failed), null);
});

test("destroy confirmation rejects a stale or substituted binding", async () => {
  const confirmation = createComponentInstanceDestroyConfirmation(
    { componentId: "yichen.journal", displayName: "日志" },
    instance("journal-9", "yichen.journal", "active", 1),
  );
  let calls = 0;

  await assert.rejects(
    executeComponentInstanceDestroyConfirmation(
      confirmation,
      { ...confirmation.request.binding, expected_revision: 2 },
      async () => {
        calls += 1;
        return true;
      },
    ),
    /component\.destroy_confirmation_binding_mismatch/,
  );
  assert.equal(calls, 0);
});

test("component appearance cleanup starts only after confirmed destruction and cannot undo it", async () => {
  const confirmation = createComponentInstanceDestroyConfirmation(
    { componentId: "yichen.journal", displayName: "日志" },
    instance("journal-cleanup", "yichen.journal", "active", 1),
  );
  const calls: string[] = [];
  const result = await executeComponentInstanceDestroyWithCleanup(
    confirmation,
    confirmation.request.binding,
    async () => {
      calls.push("destroy");
      return true;
    },
    async () => {
      calls.push("cleanup");
      throw new Error("indexed db blocked");
    },
  );
  assert.deepEqual(calls, ["destroy", "cleanup"]);
  assert.deepEqual(result, {
    destroyed: true,
    appearanceCleanupFailed: true,
  });

  let cleanupCalled = false;
  const rejected = await executeComponentInstanceDestroyWithCleanup(
    confirmation,
    confirmation.request.binding,
    async () => false,
    async () => {
      cleanupCalled = true;
    },
  );
  assert.deepEqual(rejected, {
    destroyed: false,
    appearanceCleanupFailed: false,
  });
  assert.equal(cleanupCalled, false);
});
