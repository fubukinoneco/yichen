import assert from "node:assert/strict";
import test from "node:test";
import { createPlanningRuntime } from "../src/modules/planning/api.js";
import {
  planningOpenTargetForRuntime,
  planningRuntimeViewKey,
} from "../src/modules/planning/view-scope.js";

test("sidebar navigation discards old runtime targets synchronously, even for a reused textual scope", () => {
  const runtime = (scopeKey: string) =>
    createPlanningRuntime({
      scopeKey,
      invoke: async () => {
        throw new Error("No host access expected");
      },
    });
  const alice = runtime("alice:workspace");
  const bob = runtime("bob:workspace");
  const reauthenticatedAlice = runtime("alice:workspace");
  const target = {
    finance: {
      kind: "record" as const,
      title: "Private draft",
      amount: "99",
      category: "Private",
    },
  };
  const bound = { runtime: alice, target };
  assert.equal(planningOpenTargetForRuntime(alice, bound), target);
  assert.equal(planningOpenTargetForRuntime(bob, bound), undefined);
  assert.equal(
    planningOpenTargetForRuntime(reauthenticatedAlice, bound),
    undefined,
  );
  assert.equal(planningOpenTargetForRuntime(null, bound), undefined);
  assert.notEqual(
    planningRuntimeViewKey(alice),
    planningRuntimeViewKey(reauthenticatedAlice),
  );
  assert.equal(planningOpenTargetForRuntime(alice, undefined), undefined);
  alice.dispose();
  bob.dispose();
  reauthenticatedAlice.dispose();
});
