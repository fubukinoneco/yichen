import assert from "node:assert/strict";
import test from "node:test";
import { renderToStaticMarkup } from "react-dom/server";
import type { ComponentAuthorRuntimePort } from "../src/components/component-authoring-api.js";
import {
  acquireComponentInstanceResource,
  componentInstanceResourceCount,
} from "../src/components/component-instance-resource-owner.js";
import { bindComponentStandardToolRequirements } from "../src/components/component-standard-tool-authority.js";
import { ComponentWorkbenchRecoveryView } from "../src/components/component-standard-tools/llm-workbench-recovery.js";
import { generatedAuthorRendererDescriptors } from "../src/components/generated-author-renderers.js";

for (const componentId of ["yichen.inspiration_generator", "yichen.entry_wordbook"]) {
  test(`${componentId} recovery first render uses the real resource owner and releases shared leases`, () => {
    const instanceId = `recovery-view:${componentId}`;
    const leases: Array<{ release: () => void; value: unknown }> = [];
    const descriptor = generatedAuthorRendererDescriptors.find((entry) => entry.componentId === componentId);
    assert.ok(descriptor);
    const runtime = bindComponentStandardToolRequirements({
      componentId,
      instanceId,
      acquireInstanceResource: (resourceId, create) => {
        const lease = acquireComponentInstanceResource(componentId, instanceId, resourceId, create);
        leases.push(lease);
        return lease;
      },
    } as ComponentAuthorRuntimePort, componentId, descriptor.toolRequirements);
    try {
      // SSR runs the actual view and owner validation without starting task-list effects.
      const first = renderToStaticMarkup(<ComponentWorkbenchRecoveryView runtime={runtime} />);
      const second = renderToStaticMarkup(<ComponentWorkbenchRecoveryView runtime={runtime} />);
      assert.match(first, /class="component-task-recovery"/u);
      assert.equal(second, first);
      assert.equal(leases.length, 2);
      assert.equal(leases[0]?.value, leases[1]?.value);
      assert.equal(componentInstanceResourceCount(componentId, instanceId), 1);
      leases[0]?.release();
      assert.equal(componentInstanceResourceCount(componentId, instanceId), 1);
    } finally {
      for (const lease of leases) lease.release();
    }
    assert.equal(componentInstanceResourceCount(componentId, instanceId), 0);
  });
}

test("the host still rejects the former invalid recovery key before running its factory", () => {
  let factoryCalls = 0;
  assert.throws(() => acquireComponentInstanceResource(
    "yichen.inspiration_generator", "recovery-view:invalid", "workbench.task-recovery.v1",
    () => { factoryCalls += 1; return { value: null, dispose: () => {} }; },
  ), { message: "component.instance_resource.invalid_resource_id" });
  assert.equal(factoryCalls, 0);
  assert.equal(componentInstanceResourceCount("yichen.inspiration_generator", "recovery-view:invalid"), 0);
});
