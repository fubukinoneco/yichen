import assert from "node:assert/strict";
import test from "node:test";
import type { ComponentViewBinding } from "../../../.tmp/yichen-contracts/index.js";
import { isDurableInspirationView, releaseDurableInspirationView } from "../src/components/component-durable-view-release.js";
import { acquireComponentInstanceResource, componentInstanceResourceCount } from "../src/components/component-instance-resource-owner.js";
import { registerComponentProjectionHandoff } from "../src/components/component-projection-handoff.js";
import { DesktopRuntimeError } from "../src/platform/ipc-client.js";

const componentId = "yichen.inspiration_generator";
const instanceId = "instance-" + "a".repeat(32);
const view = { componentId, instanceId, bindingId: "view-binding-" + "b".repeat(32), bindingRevision: 2,
  desktopId: "desktop.main", renderTarget: { kind: "host_builtin", renderer_id: "renderer.inspiration" } } as const;

function receipt(overrides: Partial<ComponentViewBinding> = {}): ComponentViewBinding {
  return { state: "released", binding_id: view.bindingId, component_id: componentId, instance_id: instanceId,
    logical_desktop_id: view.desktopId, revision: 3, ...overrides } as ComponentViewBinding;
}

test("primary close runs the continue handoff then releases only the exact authenticated binding", async () => {
  const actions: string[] = [];
  const unregister = registerComponentProjectionHandoff(componentId, instanceId, async (context) => {
    actions.push(`${context.executionDisposition}/${context.resourceDisposition}/${context.reason}`);
  });
  try {
    assert.equal(isDurableInspirationView(view, true), true);
    assert.equal(isDurableInspirationView(view, false), false);
    assert.equal(isDurableInspirationView({ ...view, bindingId: view.bindingId.replace("view-", "network-view-") }, true), false);
    assert.equal(isDurableInspirationView({ ...view, componentId: "yichen.other" }, true), false);
    await releaseDurableInspirationView(view, "projection_close", async (id, revision) => {
      assert.deepEqual([id, revision], [view.bindingId, view.bindingRevision]);
      actions.push("release primary");
      return receipt();
    });
    assert.deepEqual(actions, ["continue/release/projection_close", "release primary"]);
  } finally { unregister(); }
});

test("closing either view order cannot drop an operation holder and idle never pins resources", async () => {
  for (const order of ["primary first", "auxiliary first", "primary alone"] as const) {
    let disposed = 0;
    const acquire = () => acquireComponentInstanceResource(componentId, instanceId, "test.inspiration", () => ({
      value: { submits: 0 }, dispose: () => { disposed += 1; }, releasePolicy: "deferred",
    }));
    const primary = acquire();
    const auxiliary = order === "primary alone" ? null : acquire();
    const operation = acquire();
    const state = operation.value;
    if (order === "auxiliary first") auxiliary?.release();
    await releaseDurableInspirationView(view, "desktop_switch", async () => receipt());
    primary.release();
    auxiliary?.release();
    await Promise.resolve();
    assert.equal(disposed, 0);
    state.submits += 1;
    const reopened = acquire();
    assert.equal(reopened.value, state);
    assert.equal(reopened.value.submits, 1);
    operation.release();
    reopened.release();
    await Promise.resolve();
    assert.equal(disposed, 1);
    assert.equal(componentInstanceResourceCount(componentId, instanceId), 0);
  }
});

test("unconfirmed releases propagate so layout can restore; only an absent exact binding is settled", async () => {
  for (const result of [receipt({ revision: 8 }), receipt({ instance_id: "different" }), receipt({ state: "active" })]) {
    await assert.rejects(releaseDurableInspirationView(view, "projection_close", async () => result),
      /component.primary_release_unconfirmed/u);
  }
  await assert.rejects(releaseDurableInspirationView(view, "projection_close", async () => {
    throw new DesktopRuntimeError("component.view_binding_revision_conflict", "");
  }), { code: "component.view_binding_revision_conflict" });
  await releaseDurableInspirationView(view, "projection_close", async () => {
    throw new DesktopRuntimeError("component.view_binding_not_found", "");
  });
});
