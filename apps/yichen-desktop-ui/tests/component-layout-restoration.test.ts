import assert from "node:assert/strict";
import test from "node:test";

import type {
  ComponentCatalogSnapshot,
  ComponentInstanceRecord,
  ComponentViewBinding,
} from "../../../.tmp/yichen-contracts/index.js";
import {
  commitPendingComponentProjectionRemoval,
  restoreComponentLayoutProjections,
  validateDormantComponentLayoutProjections,
} from "../src/components/component-layout-restoration.js";
import { ComponentProjectionHandoffError } from "../src/components/component-projection-handoff.js";
import {
  initialWindowManagerState,
  type PendingComponentProjection,
  type WindowManagerState,
} from "../src/windows/window-state.js";

function projection(
  instanceId: string,
  desktopId = "desktop.main",
  styleProfileRef = "fixture.layout.style.compact",
): PendingComponentProjection {
  return {
    desktopId,
    windowId: `saved-${instanceId}-${desktopId}`,
    instanceId,
    componentId: "fixture.layout",
    viewId: "fixture.layout.view.main",
    styleProfileRef,
    presentation: "desktop",
    hidden: false,
  };
}

function instance(
  instanceId: string,
  state: ComponentInstanceRecord["state"] = "active",
): ComponentInstanceRecord {
  return {
    contract_version: 1,
    instance_id: instanceId,
    component_id: "fixture.layout",
    component_version: "1.0.0",
    person_id: "person-01",
    workspace_id: "workspace-01",
    desktop_session_id: "desktop-personal",
    instance_label: null,
    state,
    revision: 3,
    created_at_unix_ms: 10,
  };
}

function catalog(): ComponentCatalogSnapshot {
  return {
    catalog: { generation: 1, catalog_hash: "a".repeat(64) },
    components: [
      {
        component_id: "fixture.layout",
        component_version: "1.0.0",
        display_name: "Layout Fixture",
        summary: "Minimal projection restoration fixture",
        icon_ref: "icon.fixture",
        provider_id: "provider.yichen",
        trust_level: "system",
        instance_policy: { kind: "multi" },
        instance_scope: "person",
        workspace_applicability: "personal_only",
        service_mode: "local_only",
        temporary_identity_allowed: false,
        enabled: true,
        view_ids: ["fixture.layout.view.main"],
        views: [
          {
            view_id: "fixture.layout.view.main",
            surface_id: "fixture.layout.surface.main",
            kind: "window",
            default_viewport_style_id: "fixture.layout.viewport.compact",
          },
        ],
        default_view_id: "fixture.layout.view.main",
        default_viewport_style_id: "fixture.layout.viewport.compact",
        viewport_styles: [
          {
            viewport_style_id: "fixture.layout.viewport.compact",
            display_name: "Compact",
            purpose: "Compact",
            supported_view_ids: ["fixture.layout.view.main"],
            geometry: geometry(),
            style_profile_ref: "fixture.layout.style.compact",
            background_policy: "none",
            effect_ids: [],
          },
          {
            viewport_style_id: "fixture.layout.viewport.wide",
            display_name: "Wide",
            purpose: "Wide",
            supported_view_ids: ["fixture.layout.view.main"],
            geometry: geometry(),
            style_profile_ref: "fixture.layout.style.wide",
            background_policy: "none",
            effect_ids: [],
          },
        ],
      },
    ],
  };
}

function binding(
  target: PendingComponentProjection,
  viewportStyleId: string,
): ComponentViewBinding {
  return {
    binding_id: `binding-${target.instanceId}-${target.desktopId}`,
    instance_id: target.instanceId,
    component_id: target.componentId,
    component_version: "1.0.0",
    title: "Layout Fixture",
    view_id: target.viewId,
    view_kind: "window",
    trust_level: "system",
    render_target: { kind: "host_builtin", renderer_id: "renderer.fixture" },
    geometry: geometry(),
    desktop_session_id: "desktop-personal",
    logical_desktop_id: target.desktopId,
    viewport_style_id: viewportStyleId,
    style_profile_ref: target.styleProfileRef,
    background_policy: "none",
    effect_ids: [],
    state: "active",
    revision: 1,
  };
}

function geometry() {
  return {
    min_width: 320,
    min_height: 240,
    default_width: 640,
    default_height: 480,
    max_width: null,
    max_height: null,
    resizable: true,
  };
}

test("stable instances restore exact per-desktop styles with same-instance serialization", async () => {
  const primary = projection("instance-shared");
  const secondary = projection(
    "instance-shared",
    "desktop.2",
    "fixture.layout.style.wide",
  );
  const calls: string[] = [];
  let activeCalls = 0;
  const result = await restoreComponentLayoutProjections([secondary, primary], {
    catalog: async () => {
      calls.push("catalog-header");
      return catalog();
    },
    listInstances: async () => {
      calls.push("lazy-instance-metadata");
      return [instance("instance-shared")];
    },
    controlInstance: async () => {
      throw new Error("not suspended");
    },
    activate: async (instanceId, _revision, _view, desktopId, styleId) => {
      activeCalls += 1;
      assert.equal(activeCalls, 1, "same instance activation must serialize");
      calls.push(`${instanceId}:${desktopId}:${styleId}`);
      await Promise.resolve();
      activeCalls -= 1;
      return binding(desktopId === "desktop.2" ? secondary : primary, styleId);
    },
    release: async () => undefined,
    transition: async (_componentId, _instanceId, operation) => operation(),
  });
  assert.equal(result.restored.length, 2);
  assert.deepEqual(result.permanent, []);
  assert.deepEqual(result.deferred, []);
  assert.deepEqual(calls, [
    "catalog-header",
    "lazy-instance-metadata",
    "instance-shared:desktop.2:fixture.layout.viewport.wide",
    "instance-shared:desktop.main:fixture.layout.viewport.compact",
  ]);
  assert.notEqual(
    result.restored[0]?.binding.binding_id,
    result.restored[1]?.binding.binding_id,
  );
});

test("startup does not resume a suspended instance without an explicit open", async () => {
  const suspended = projection("instance-suspended");
  let controlCalls = 0;
  let activationCalls = 0;
  const result = await restoreComponentLayoutProjections([suspended], {
    catalog: async () => catalog(),
    listInstances: async () => [instance("instance-suspended", "suspended")],
    controlInstance: async () => {
      controlCalls += 1;
      throw new Error("startup must not resume");
    },
    activate: async () => {
      activationCalls += 1;
      throw new Error("startup must not activate suspended instance");
    },
    release: async () => undefined,
  });
  assert.equal(controlCalls, 0);
  assert.equal(activationCalls, 0);
  assert.deepEqual(result.deferred, [
    { projection: suspended, reason: "instance_suspended" },
  ]);
});

test("a retired author projection is refused without activating component code", async () => {
  const saved = {
    ...projection("instance-retired"),
    componentId: "yichen.reader",
    viewId: "yichen.reader.view.main",
    styleProfileRef: "yichen.reader.style.full_page",
  };
  const legacyInstance = {
    ...instance(saved.instanceId),
    component_id: saved.componentId,
  };
  const result = await restoreComponentLayoutProjections([saved], {
    catalog: async () => catalog(),
    listInstances: async () => [legacyInstance],
    controlInstance: async () => {
      assert.fail("retired component must not be resumed");
    },
    activate: async () => {
      assert.fail("retired component must not be activated");
    },
    release: async () => {
      assert.fail("no component binding was acquired");
    },
  });

  assert.deepEqual(result.restored, []);
  assert.deepEqual(result.deferred, []);
  assert.deepEqual(result.permanent, [
    { projection: saved, reason: "component_missing" },
  ]);
  assert.deepEqual(
    validateDormantComponentLayoutProjections([saved], catalog(), [legacyInstance]),
    [{ projection: saved, reason: "component_missing" }],
  );
});

test("dormant projection validation removes stale hidden entries without activation", () => {
  const valid = { ...projection("instance-valid"), hidden: true };
  const missing = { ...projection("instance-removed"), hidden: true };
  const failures = validateDormantComponentLayoutProjections(
    [valid, missing],
    catalog(),
    [instance("instance-valid", "suspended")],
  );

  assert.deepEqual(failures, [
    { projection: missing, reason: "instance_missing" },
  ]);
});

test("permanent cleanup is committed only after layout save succeeds", async () => {
  const saved = projection("instance-stale");
  const manager: WindowManagerState = {
    ...initialWindowManagerState,
    layoutRevision: 4,
    pendingLayoutWindows: [
      {
        desktopId: saved.desktopId,
        window: {
          window_id: saved.windowId,
          kind: "component_view",
          target_id: saved.instanceId,
          component_id: saved.componentId,
          view_id: saved.viewId,
          style_profile_ref: saved.styleProfileRef,
          browser_url: null,
          browser_label: null,
          rect: { x: 10, y: 20, width: 500, height: 360 },
          z_order: 1,
          maximized: false,
          hidden: false,
          locked: true,
        },
      },
    ],
  };
  const deferred = await commitPendingComponentProjectionRemoval(
    manager,
    saved,
    async () => null,
  );
  assert.equal(deferred.disposition, "deferred");
  assert.equal(deferred.manager, manager);
  assert.equal(deferred.manager.pendingLayoutWindows.length, 1);

  const committed = await commitPendingComponentProjectionRemoval(
    manager,
    saved,
    async (next) => {
      assert.equal(next.pendingLayoutWindows.length, 0);
      return 5;
    },
  );
  assert.equal(committed.disposition, "committed");
  assert.equal(committed.manager.pendingLayoutWindows.length, 0);
  assert.equal(committed.manager.layoutRevision, 5);
});

test("missing instances and stale styles are permanent but transient activation stays retryable", async () => {
  const missing = projection("instance-missing");
  const stale = projection(
    "instance-stale-style",
    "desktop.main",
    "style.removed",
  );
  const retryable = projection("instance-retryable");
  const result = await restoreComponentLayoutProjections(
    [missing, stale, retryable],
    {
      catalog: async () => catalog(),
      listInstances: async () => [
        instance("instance-stale-style"),
        instance("instance-retryable"),
      ],
      controlInstance: async () => {
        throw new Error("not suspended");
      },
      activate: async () => {
        throw new Error("temporary host unavailable");
      },
      release: async () => undefined,
    },
  );
  assert.deepEqual(
    result.permanent.map(({ projection, reason }) => [
      projection.instanceId,
      reason,
    ]),
    [
      ["instance-missing", "instance_missing"],
      ["instance-stale-style", "style_missing"],
    ],
  );
  assert.deepEqual(
    result.deferred.map(({ projection, reason }) => [
      projection.instanceId,
      reason,
    ]),
    [["instance-retryable", "activate_failed"]],
  );
});

test("a typed handoff failure remains owned by the handoff diagnostic layer", async () => {
  const retryable = projection("instance-handoff");
  const result = await restoreComponentLayoutProjections([retryable], {
    catalog: async () => catalog(),
    listInstances: async () => [instance("instance-handoff")],
    controlInstance: async () => {
      throw new Error("not suspended");
    },
    activate: async () => binding(retryable, "fixture.layout.style.compact"),
    release: async () => undefined,
    transition: async () => {
      throw new ComponentProjectionHandoffError("handler_failed");
    },
  });
  assert.deepEqual(result.deferred, [
    { projection: retryable, reason: "handoff_failed" },
  ]);
});

test("blocked instances remain deferred and suspended instances resume before binding", async () => {
  const blocked = projection("instance-blocked");
  const suspended = projection("instance-suspended");
  let resumed = false;
  const result = await restoreComponentLayoutProjections(
    [blocked, suspended],
    {
      catalog: async () => catalog(),
      listInstances: async () => [
        instance("instance-blocked", "blocked_dependency"),
        instance("instance-suspended", "suspended"),
      ],
      controlInstance: async (instanceId) => {
        resumed = true;
        return { instance: instance(instanceId), released_bindings: [] };
      },
      activate: async (instanceId, _revision, _view, desktopId, styleId) =>
        binding(projection(instanceId, desktopId), styleId),
      release: async () => undefined,
    },
    { resumeSuspended: true },
  );
  assert.equal(resumed, true);
  assert.equal(result.restored.length, 1);
  assert.equal(result.restored[0]?.projection.instanceId, "instance-suspended");
  assert.deepEqual(result.deferred, [
    { projection: blocked, reason: "dependency_blocked" },
  ]);
});

test("a mismatched activation is released before remaining retryable", async () => {
  const saved = projection("instance-mismatch");
  const mismatched = binding(saved, "fixture.layout.viewport.compact");
  mismatched.logical_desktop_id = "desktop.wrong";
  const released: Array<[string, number]> = [];
  const result = await restoreComponentLayoutProjections([saved], {
    catalog: async () => catalog(),
    listInstances: async () => [instance(saved.instanceId)],
    controlInstance: async () => {
      throw new Error("not suspended");
    },
    activate: async () => mismatched,
    release: async (bindingId, expectedRevision) => {
      released.push([bindingId, expectedRevision]);
    },
  });

  assert.deepEqual(released, [[mismatched.binding_id, mismatched.revision]]);
  assert.deepEqual(result.restored, []);
  assert.deepEqual(result.deferred, [
    { projection: saved, reason: "binding_mismatch" },
  ]);
});

test("failed mismatch compensation carries the exact orphan for retry", async () => {
  const saved = projection("instance-orphan");
  const mismatched = binding(saved, "fixture.layout.viewport.compact");
  mismatched.logical_desktop_id = "desktop.wrong";
  const result = await restoreComponentLayoutProjections([saved], {
    catalog: async () => catalog(),
    listInstances: async () => [instance(saved.instanceId)],
    controlInstance: async () => {
      throw new Error("not suspended");
    },
    activate: async () => mismatched,
    release: async () => {
      throw new Error("release unavailable");
    },
  });

  assert.deepEqual(result.deferred, [
    {
      projection: saved,
      reason: "binding_compensation_failed",
      orphanedBinding: {
        bindingId: mismatched.binding_id,
        expectedRevision: mismatched.revision,
      },
    },
  ]);
});

test("resume rejects a cross-owner instance before activation", async () => {
  const saved = projection("instance-suspended-owner");
  let activated = false;
  const result = await restoreComponentLayoutProjections(
    [saved],
    {
      catalog: async () => catalog(),
      listInstances: async () => [instance(saved.instanceId, "suspended")],
      controlInstance: async () => ({
        instance: {
          ...instance(saved.instanceId),
          person_id: "person-other",
        },
        released_bindings: [],
      }),
      activate: async () => {
        activated = true;
        return binding(saved, "fixture.layout.viewport.compact");
      },
      release: async () => undefined,
    },
    { resumeSuspended: true },
  );
  assert.equal(activated, false);
  assert.deepEqual(result.deferred, [
    { projection: saved, reason: "resume_failed" },
  ]);
});
