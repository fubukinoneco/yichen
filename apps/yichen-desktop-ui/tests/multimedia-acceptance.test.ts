import assert from "node:assert/strict";
import test from "node:test";
import type { ResourceUseModuleOpenTicket, ResourceUseModuleOpenResult, ResourceUseSnapshot } from "../../../.tmp/yichen-contracts/index.js";
import { ResourceUseCoordinator } from "../src/components/resources/resource-use-coordinator.js";
import { confirmResourceUseModuleOpen, ResourceUseAcceptanceUnknownError, type ResourceUseRuntimePort } from "../src/platform/resource-use.js";
const target = { kind: "local", resource_id: 1, item_id: "a" } as const;
const ticket: ResourceUseModuleOpenTicket = { use_id: "use-a", ticket_id: "ticket-a", module_id: "system.multimedia", source_id: "source-a",
  instance_policy: "existing", requested_instance_id: "i1", source: { kind: "media", media_kind: "audio", display_name: "a.wav", mime_type: "audio/wav", queue: [{ target, title: "a" }] } };
const result: ResourceUseModuleOpenResult = { status: "opened", instance_id: "i1", session_id: "lease-a", capabilities: ["open", "play"], reference_ownership: "transferred" };
const snapshot = (phase: ResourceUseSnapshot["phase"], receipt: ResourceUseModuleOpenResult | null = null): ResourceUseSnapshot => ({
  contract_version: 1, use_id: "use-a", target, pipeline_id: "resource.local.music/v1", route: "module", capabilities: ["open", "play"], phase,
  module_open_ticket: ticket, module_open_result: receipt, component_id: null, tool_id: null, instance_id: null, created_instance: false,
  browser_instance_id: null, component_command_id: null, module_id: "system.multimedia", error_code: null, created_at_unix_ms: 1, updated_at_unix_ms: 2,
});
function runtime() {
  const calls: string[] = [];
  const port: ResourceUseRuntimePort = { prepare: async () => { calls.push("prepare"); return snapshot("prepared"); },
    commit: async () => { calls.push("commit"); return snapshot("opening"); },
    cancel: async () => { calls.push("cancel"); return { cancelled: true, snapshot: snapshot("cancelled") }; },
    reportModuleOpen: async (_useId, _ticketId, receipt) => { calls.push(`report:${receipt.status}`); return snapshot("completed", receipt); } };
  return { calls, port };
}

test("the coordinator confirms the same use before the multimedia caller retires its old lease and never reports twice", async () => {
  const h = runtime();
  const coordinator = new ResourceUseCoordinator(h.port, undefined, async (_ticket, received, acceptance) => {
    assert.deepEqual(received, target); assert.ok(acceptance); h.calls.push("decoder-playable");
    await acceptance.accept(result); h.calls.push("retire-old-lease"); return result;
  });
  await coordinator.use(target, { instancePolicy: "existing", requestedInstanceId: "i1" });
  assert.deepEqual(h.calls, ["prepare", "commit", "decoder-playable", "report:opened", "retire-old-lease"]);
});

test("lost acceptance ACK queries precisely that use and accepts only an exact Completed receipt", async () => {
  const h = runtime();
  h.port.reportModuleOpen = async () => { h.calls.push("lost-ack"); throw new Error("lost_ack"); };
  h.port.status = async id => { assert.equal(id, "use-a"); h.calls.push("status"); return snapshot("completed", { ...result }); };
  await new ResourceUseCoordinator(h.port, undefined, async (_ticket, _target, acceptance) => { await acceptance!.accept(result); return result; }).use(target);
  assert.deepEqual(h.calls, ["prepare", "commit", "lost-ack", "status"]);
});

test("only confirmed Opening retries exactly the same result once", async () => {
  const h = runtime(); let attempts = 0;
  h.port.reportModuleOpen = async (_useId, _ticketId, receipt) => {
    h.calls.push("report"); assert.deepEqual(receipt, result);
    if (++attempts === 1) throw new Error("lost_ack"); return snapshot("completed", receipt);
  };
  h.port.status = async () => { h.calls.push("status"); return snapshot("opening"); };
  assert.equal((await confirmResourceUseModuleOpen(h.port, ticket, result)).phase, "completed");
  assert.deepEqual(h.calls, ["report", "status", "report"]);
});

test("unknown acceptance and a different historical Completed source never become failed or cancelled", async () => {
  for (const status of [null, snapshot("completed", { ...result, session_id: "different" })]) {
    const h = runtime();
    h.port.reportModuleOpen = async () => { h.calls.push("report"); throw new Error("lost_ack"); };
    h.port.status = async () => { h.calls.push("status"); if (status === null) throw new Error("offline"); return status; };
    const coordinator = new ResourceUseCoordinator(h.port, undefined, async (_ticket, _target, acceptance) => { await acceptance!.accept(result); return result; });
    await assert.rejects(coordinator.use(target), ResourceUseAcceptanceUnknownError);
    assert.deepEqual(h.calls, ["prepare", "commit", "report", "status"]);
  }
});

test("a never-settling result channel is bounded and does not allocate another use", async () => {
  const h = runtime(); h.port.reportModuleOpen = () => new Promise(() => undefined);
  h.port.status = () => new Promise(() => undefined);
  await assert.rejects(confirmResourceUseModuleOpen(h.port, ticket, result, { timeoutMs: 20 }), ResourceUseAcceptanceUnknownError);
  assert.deepEqual(h.calls, []);
});

test("a confirmed Opening followed by the same explicit native source refusal is a rejection, not fabricated Unknown", async () => {
  const h = runtime();
  const refusal = Object.assign(new Error("source_mismatch"), { code: "resource.use_module_source_mismatch" });
  h.port.reportModuleOpen = async () => { throw refusal; };
  h.port.status = async () => snapshot("opening");
  await assert.rejects(confirmResourceUseModuleOpen(h.port, ticket, result), error => error === refusal);
});
