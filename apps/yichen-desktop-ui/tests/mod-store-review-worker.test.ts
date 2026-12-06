import assert from "node:assert/strict";
import test from "node:test";
import {
  describeReviewSubject, listReviewMembers, readReviewHandbookPage, readReviewMemberPage,
} from "../../../tool_packages/modules/yichen.modstore/frontend/review-input-worker.js";
import type { PrivateToolBinding, PrivateToolCall, PrivateToolJson } from "../src/platform/private-tool-host-runtime.js";
import type { PrivateToolModuleReadonlyWorkerContext as Context } from "../src/platform/private-tool-worker-contract.js";
import { privateToolWorkerIdentity } from "../src/platform/private-tool-worker-runtime.js";
import { assemblePrivateToolHostResult, createMeasuredPrivateToolHandler, type PrivateToolDomainOutcome } from "../src/tools/standard-tools/private-tool-result-adapter.js";

const handbooks = [
  ["review.handbook", "handbooks/component_install.md"],
  ["review.handbook.conversation_plugin", "handbooks/conversation_plugin_install.md"],
  ["review.handbook.beichen_capability_protocol", "handbooks/beichen_capability_protocol_install.md"],
] as const;
const page = { text: "page", offset: 3, next_offset: 7, total_bytes: 7, complete: true };
const list = { items: ["item"], offset: 0, next_offset: 1, total_items: 1, complete: true };

function callFixture(handlerRef: string, args: PrivateToolCall["request"]["arguments"]) {
  const binding: PrivateToolBinding = { package_id: "yichen.modstore.review", package_version: 1,
    package_digest: "a".repeat(64), handler_ref: handlerRef, host_operation: "llm.workbench.tool_packages.call", max_result_bytes: 245760 };
  const call: PrivateToolCall = { loan_id: "loan:test", request_id: "request:test", authority_token: "synthetic",
    caller: { owner_person_id: "person:test", workspace_id: "workspace:test", caller_kind: "module", caller_id: "yichen.modstore", instance_id: "instance:test" },
    declaration: { task_port_ref: "port:llm-workbench-module-v2", caller_idempotency_key: "submit.test", declaration_sha256: "b".repeat(64), bindings: [binding] },
    root: { parent_request_id: "parent:test", root_execution_id: "root:test", public_execution_ref: `task:${"7".repeat(64)}`, external_task_ref: `modstore-review:${"8".repeat(64)}` },
    request: { schema_version: "1.0", operation: "execute", package_id: binding.package_id, package_version: binding.package_version,
      package_digest: binding.package_digest, handler_ref: binding.handler_ref, host_operation: binding.host_operation,
      attempt_ref: "attempt:test", idempotency_key: "call.test", effect_receipt_ref: null, current_owner_epoch: "epoch:test",
      arguments: args, execution_id: "execution:test", generation: 1, step_id: "step:test", controller_request_sha256: "c".repeat(64),
      timeout_ms: 30000, request_sha256: "d".repeat(64) } };
  return { binding, call };
}

function context(call: PrivateToolCall, offered: readonly string[], read: Context["readInputTextPage"]): Context {
  return { operation: "execute", arguments: call.request.arguments, identity: privateToolWorkerIdentity(call),
    resources: offered.map(resource_ref => ({ resource_ref, kind: "readonly_input", representation: "readonly_input",
      operations: resource_ref === "review.package" ? ["describe", "list", "read_text_page"] : ["read_text_page"],
      max_list_items: 100, max_text_page_bytes: 8192, max_result_bytes: 245760 })),
    describeInput: async ref => { assert.deepEqual([call.request.handler_ref, ref], ["modstore.review.describe", "review.package"]); return { frozen: true }; },
    listInput: async (ref, args) => { assert.deepEqual([call.request.handler_ref, ref], ["modstore.review.list_members", "review.package"]); assert.deepEqual(args, { offset: 0, limit: 1 }); return list; },
    readInputTextPage: read };
}

// The native port is a synthetic witness. Use the production adapter, which validates both
// the caller disposition and the native receipt, rather than inspecting only the worker reply.
function measuredRead(call: PrivateToolCall, domain: PrivateToolDomainOutcome) {
  const dimensions = "wall_time_ms active_time_ms tool_cost_units search_queries page_reads site_rate_units model_retries tool_retries protocol_corrections main_lease_ms child_lease_ms artifact_bytes model_projection_bytes ui_projection_bytes step_working_set_bytes database_write_bytes".split(" ");
  return { schema_version: "1.0", call, domain, host: { attempt_ref: call.request.attempt_ref, result_ref: "result:test", status: domain.status,
    executed: true, effect: false, effect_ref: null, outcome_known: true, receipt_ref: "receipt:test", responsibility_receipt_ref: null,
    measurement_responsibility_receipt_ref: null, completed_at_unix_ms: 10,
    cumulative_usage: Object.fromEntries(dimensions.map(key => [key, { state: "known", value: key === "tool_cost_units" ? 1 : 0 }])),
    measurement_provenance: [{ schema_version: "1.0", authority_ref: "host:private-tools.native-json.v1", source_kind: "package_host_receipt",
      source_receipt_ref: "receipt:test", source_receipt_sha256: "e".repeat(64), attempt_ref: call.request.attempt_ref, generation: 1,
      method_ref: "private-tools.native-readonly-input.logical.v1", measured_at_unix_ms: 10, cumulative: true, provenance_sha256: "f".repeat(64) }] } };
}

test("the three original handbook grants select exactly their bound logical entry, without adding a model argument", async () => {
  const { call } = callFixture("modstore.review.read_handbook", { offset: 3, limit: 4 });
  for (const [resource, entry] of handbooks) {
    const reads: unknown[] = [];
    const value = await readReviewHandbookPage(context(call, ["review.package", resource], async (ref, args) => {
      reads.push([ref, args]);
      assert.equal(ref, resource);
      assert.equal(args.entry_ref, entry);
      return page;
    }));
    assert.deepEqual(value.result, page);
    assert.deepEqual(reads, [[resource, { entry_ref: entry, offset: 3, limit: 4 }]]);
  }
});

test("missing, multiple, unsupported and caller-selected handbooks issue no reads; a stale or wrong-type grant never falls back", async () => {
  const [component, plugin, sequence] = handbooks;
  const { call } = callFixture("modstore.review.read_handbook", { offset: 3, limit: 4 });
  const unexpected = async () => assert.fail("no read was authorized");
  for (const offered of [[], [component[0], plugin[0]], [plugin[0], "review.handbook.unknown"], ["review.handbook.unknown"]]) {
    const outcome = await readReviewHandbookPage(context(call, ["review.package", ...offered], unexpected));
    assert.equal(outcome.error?.code, "modstore.review.handbook_binding_unavailable");
  }
  for (const extra of [{ entry_ref: sequence[1] }, { resource_ref: component[0] }, { limit: 8193 }]) {
    const supplied = callFixture("modstore.review.read_handbook", { offset: 3, limit: 4, ...extra }).call;
    assert.equal((await readReviewHandbookPage(context(supplied, [plugin[0]], unexpected))).disposition, "validation_failed");
  }
  for (const [presented, issued] of [[component, component], [sequence, plugin]] as const) {
    let reads = 0;
    await assert.rejects(readReviewHandbookPage(context(call, [presented[0]], async (ref, args) => {
      reads++;
      // The original 03 owner requires the plugin entry even when the old grant had a generic name.
      if (ref !== issued[0] || args.entry_ref !== plugin[1]) throw Error("mod_store.runtime_review_scope_mismatch");
      return page;
    })), /runtime_review_scope_mismatch/u);
    assert.equal(reads, 1);
  }
});

test("all four successful ModStore reads pass the original measured result adapter; the old disposition never reaches completion", async () => {
  const [pluginResource, pluginEntry] = handbooks[1];
  const cases: [string, PrivateToolCall["request"]["arguments"], (ctx: Context) => Promise<PrivateToolDomainOutcome>, PrivateToolJson][] = [
    ["modstore.review.describe", {}, describeReviewSubject, { frozen: true }],
    ["modstore.review.list_members", { offset: 0, limit: 1 }, listReviewMembers, list],
    ["modstore.review.read_member", { path: "member.txt", offset: 3, limit: 4 }, readReviewMemberPage, page],
    ["modstore.review.read_handbook", { offset: 3, limit: 4 }, readReviewHandbookPage, page],
  ];
  for (const [handler, args, run, expected] of cases) {
    const { binding, call } = callFixture(handler, args);
    const ctx = context(call, ["review.package", pluginResource], async (ref, request) => {
      assert.deepEqual([ref, request.entry_ref], handler === "modstore.review.read_member" ? ["review.package", "member.txt"] : [pluginResource, pluginEntry]);
      return page;
    });
    let completed = 0;
    const ports = { begin: async () => ({ state: "started" }), reconcile: async () => assert.fail("no reconcile"),
      complete: async (original: PrivateToolCall, domain: PrivateToolDomainOutcome) => { completed++; return measuredRead(original, domain); } };
    const mapped = await createMeasuredPrivateToolHandler(binding, { execute: () => run(ctx) }, ports).execute({ call });
    assert.deepEqual(mapped.result, expected);
    assert.deepEqual([mapped.status, mapped.disposition, mapped.executed, mapped.effect, mapped.effect_ref], ["succeeded", "applied", true, false, null]);
    assert.deepEqual(mapped.cumulative_usage.database_write_bytes, { state: "known", value: 0 });
    await assert.rejects(Promise.resolve(createMeasuredPrivateToolHandler(binding, { execute: async () => ({
      status: "succeeded", disposition: "read", retryable: false, retry_after_unix_ms: null, result: expected, error: null,
    }) }, ports).execute({ call })), /invalid_domain_result/u);
    assert.equal(completed, 1);
  }
});

test("native readonly provenance does not cover a component or a write", () => {
  const { call } = callFixture("modstore.review.describe", {});
  const domain: PrivateToolDomainOutcome = {
    status: "succeeded", disposition: "applied", retryable: false,
    retry_after_unix_ms: null, result: { frozen: true }, error: null,
  };
  const component: PrivateToolCall = { ...call, caller: { ...call.caller, caller_kind: "component" } };
  assert.throws(() => assemblePrivateToolHostResult(component, domain, measuredRead(component, domain)),
    /invalid_measurement_receipt/u);
  const write = measuredRead(call, domain);
  const withWrite = { ...write, host: { ...write.host, cumulative_usage: {
    ...write.host.cumulative_usage, database_write_bytes: { state: "known", value: 1 },
  } } };
  assert.throws(() => assemblePrivateToolHostResult(call, domain, withWrite), /invalid_measurement_receipt/u);
  const effect = measuredRead(call, domain);
  const withEffect = { ...effect, host: { ...effect.host, effect: true, effect_ref: "effect:test" } };
  assert.throws(() => assemblePrivateToolHostResult(call, domain, withEffect), /invalid_measurement_receipt/u);
});
