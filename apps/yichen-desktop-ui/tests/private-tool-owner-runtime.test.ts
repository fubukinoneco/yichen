import assert from "node:assert/strict";
import test from "node:test";
import {
  createPrivateToolOwner,
  type PrivateToolOwnerConsumptionReceipt,
  type PrivateToolOwnerFinishReceipt,
  type PrivateToolOwnerStatus,
} from "../src/platform/private-tool-owner-runtime.js";
import { privateToolOwnerReceiptFixture } from "./fixtures/private-tool-owner-receipt-fixture.js";

const loanId = "loan.original";
function finished(): PrivateToolOwnerFinishReceipt {
  return privateToolOwnerReceiptFixture(loanId).finished;
}
function consumed(): PrivateToolOwnerConsumptionReceipt {
  return privateToolOwnerReceiptFixture(loanId).consumption;
}
function status(): PrivateToolOwnerStatus {
  return {
    schema_version: "1.0",
    loan_id: loanId,
    phase: "awaiting_consumption",
    execution_ref: "execution.original",
    target: { target_ref: "target.original", target_sha256: "4".repeat(64) },
    report: {
      execution_ref: "execution.original",
      report_ref: "report.original",
      report_sha256: "2".repeat(64),
      final_record_sha256: "3".repeat(64),
    },
    consumption_receipt: null,
    acknowledgement_request: null,
    acknowledgement_response: null,
    finished: null,
    execution_released: true,
  };
}
function fixture(operations = ["read", "list", "atomic_replace", "delete"]) {
  const calls: { name: string; protocol: string; payload: unknown }[] = [];
  let value: unknown = status();
  let listener: ((loanId: string) => Promise<void>) | undefined;
  let fail = false;
  const owner = createPrivateToolOwner(
    loanId,
    [
      {
        resource_ref: "owner",
        kind: "directory",
        relative_path: "instances/original/namespace",
        operations,
      },
    ],
    {
      command: async <T>(
        name: string,
        protocol: string,
        payload: unknown,
      ): Promise<T> => {
        calls.push({ name, protocol, payload });
        if (fail) throw new Error("native.owner_write_unknown");
        return structuredClone(value) as T;
      },
      listen: async (callback) => {
        listener = callback;
        return () => {
          listener = undefined;
        };
      },
    },
  );
  return {
    owner,
    calls,
    set: (next: unknown) => {
      value = next;
    },
    fail: () => {
      fail = true;
    },
    changed: async (id: string) => {
      await listener?.(id);
    },
  };
}

test("owner observes only its fixed original execution and forwards the original ACK without a list or new-submit path", async () => {
  const f = fixture();
  await f.owner.taskGet();
  await f.owner.terminalReportPull();
  const ack = {
    caller_idempotency_key: "ack.original",
    report_ref: "report.original",
    disposition: "accepted" as const,
  };
  await f.owner.terminalReportAck(ack);
  assert.deepEqual(
    f.calls.map((entry) => entry.payload),
    [
      { contract_version: 1, loan_id: loanId, request: { operation: "get" } },
      {
        contract_version: 1,
        loan_id: loanId,
        request: { operation: "terminal_report_pull" },
      },
      {
        contract_version: 1,
        loan_id: loanId,
        request: { operation: "terminal_report_ack", ...ack },
      },
    ],
  );
  assert.ok(f.calls.every((entry) => entry.name === "private_tool_owner_task"));
  assert.equal("taskSubmit" in f.owner, false);
  assert.equal("taskList" in f.owner, false);
});

test("owner resource ports retain their declared root and cannot borrow absent delete authority", async () => {
  const f = fixture(["read", "list", "atomic_replace"]);
  const port = f.owner.componentUserDataPort("owner");
  assert.equal(port.delete, undefined);
  f.set({ bytes: [65] });
  assert.deepEqual(
    await port.read("instances/original/namespace/head-0.json"),
    new Uint8Array([65]),
  );
  assert.deepEqual(f.calls[0]?.payload, {
    contract_version: 1,
    loan_id: loanId,
    operation: "read",
    resource_ref: "owner",
    relative_path: "instances/original/namespace/head-0.json",
  });
  await assert.rejects(
    async () => port.read("instances/another/namespace/head-0.json"),
    /owner_resource_denied/,
  );
  assert.equal(f.calls.length, 1);
  for (const path of [
    "instances/original/namespace/head-0.json",
    "../foreign",
    "C:/foreign",
    "/foreign",
  ])
    await assert.rejects(
      async () => f.owner.resourcePort("owner").read(path),
      /resource_path_invalid/,
    );
  await assert.rejects(
    async () =>
      port.read(
        "instances/original/namespace/instances/original/namespace/head-0.json",
      ),
    /resource_path_invalid/,
  );
  assert.equal(f.calls.length, 1);
  f.set({ entries: [] });
  assert.deepEqual(await port.list("instances/original/namespace"), []);
  assert.equal(
    (f.calls[1]?.payload as { relative_path: string }).relative_path,
    "instances/original/namespace",
  );
  assert.throws(
    () => f.owner.resourcePort("not-declared"),
    /owner_resource_unavailable/,
  );
  f.set({ applied: false });
  await assert.rejects(
    port.atomicReplace("instances/original/namespace/chunks/value.bin", [65]),
    /owner_response_invalid/,
  );
});

test("a lost owner write reply is not retried or reclassified as a confirmed no-effect operation", async () => {
  const f = fixture();
  f.fail();
  await assert.rejects(
    f.owner.resourcePort("owner").atomicReplace("head-0.json", [65]),
    /owner_write_unknown/,
  );
  assert.equal(f.calls.length, 1);
});

test("loan events only wake authenticated status reads and never release from an event's claims", async () => {
  const f = fixture();
  const observed: PrivateToolOwnerStatus[] = [];
  const stop = await f.owner.subscribe((state) => {
    observed.push(state);
  });
  await f.changed("loan.foreign");
  assert.equal(f.calls.length, 0);
  await f.changed(loanId);
  assert.equal(observed[0]?.phase, "awaiting_consumption");
  assert.deepEqual(f.calls[0]?.payload, {
    contract_version: 1,
    loan_id: loanId,
  });
  f.set({ ...status(), phase: "fully_released", finished: null });
  await assert.rejects(f.changed(loanId), /owner_response_invalid/);
  assert.equal(observed.length, 1);
  stop();
});

test("outer release needs the exact native finish proof, not execution Released or an uncompleted closing receipt", async () => {
  const f = fixture();
  assert.equal((await f.owner.status()).phase, "awaiting_consumption");
  f.set({
    ...status(),
    phase: "finalizing_owner",
    finished: { ...finished(), fully_released: false },
  });
  assert.equal((await f.owner.status()).finished?.fully_released, false);
  f.set({ ...status(), phase: "fully_released", finished: finished() });
  assert.equal((await f.owner.status()).finished?.fully_released, true);
  for (const invalid of [
    { ...status(), extra: true },
    { ...status(), loan_id: "loan.foreign" },
    {
      ...status(),
      phase: "fully_released",
      finished: { ...finished(), receipt_sha256: "invalid" },
    },
    {
      ...status(),
      phase: "fully_released",
      execution_released: false,
      finished: finished(),
    },
  ]) {
    f.set(invalid);
    await assert.rejects(f.owner.status(), /owner_response_invalid/);
  }
});

test("reconfirmation keeps the original historical consumption receipt and finish binds the actual final readback", async () => {
  const f = fixture();
  const proposal = {
    resource_ref: "owner",
    store_relative_path: "instances/original/namespace",
    revision: 4,
    body_sha256: "a".repeat(64),
  };
  f.set(consumed());
  const receipt = await f.owner.consume({
    ...proposal,
    binding_pointer: "/handoff",
  });
  assert.equal(
    receipt.revision,
    3,
    "native reconfirmation returns the first historical consumption receipt",
  );
  f.set(finished());
  assert.equal(
    (await f.owner.finish({ ...proposal, delivery_pointer: "/delivery" }))
      .fully_released,
    true,
  );
  await assert.rejects(
    f.owner.finish({ ...proposal, revision: 5, delivery_pointer: "/delivery" }),
    /owner_response_invalid/,
  );
});

test("live consumption retains the complete historical locator without exposing a cold recovery entry", async () => {
  const f = fixture();
  const receipt = consumed();
  const proposal = {
    resource_ref: "owner",
    store_relative_path: "instances/original/namespace",
    revision: 3,
    body_sha256: "e".repeat(64),
    binding_pointer: "/handoff",
  };
  f.set(receipt);
  assert.deepEqual(
    (await f.owner.consume(proposal)).finalization,
    receipt.finalization,
  );
  assert.equal("inspect" in f.owner, false);
  assert.equal("recover" in f.owner, false);
  assert.ok(
    f.calls.every((entry) => entry.name === "private_tool_owner_consume"),
  );
  for (const finalization of [
    {
      ...receipt.finalization,
      task: { ...receipt.finalization.task, loan_id: "loan.foreign" },
    },
    {
      ...receipt.finalization,
      task: { ...receipt.finalization.task, task_port_ref: "port.foreign" },
    },
    {
      ...receipt.finalization,
      relative_path: "instances/foreign/finalization.json",
    },
    {
      ...receipt.finalization,
      identity: { ...receipt.finalization.identity, authority_token: "forged" },
    },
  ]) {
    f.set({ ...receipt, finalization });
    await assert.rejects(f.owner.consume(proposal), /owner_response_invalid/);
  }
});

test("live business finalization remains historical and never substitutes for actual owner release", async () => {
  const f = fixture();
  const receipt = finished();
  const proposal = {
    resource_ref: receipt.resource_ref,
    store_relative_path: receipt.store_relative_path,
    revision: receipt.revision,
    body_sha256: receipt.body_sha256,
    delivery_pointer: receipt.delivery_pointer,
  };
  f.set(receipt);
  const actual = await f.owner.finish(proposal);
  assert.equal(actual.business_finalization.runtime_release, "unattested");
  assert.equal(
    actual.business_finalization.runtime_evidence,
    "original_runtime",
  );
  for (const invalid of [
    { ...receipt, fully_released: false },
    {
      ...receipt,
      business_finalization: {
        ...receipt.business_finalization,
        runtime_release: "fully_released",
      },
    },
    {
      ...receipt,
      business_finalization: {
        ...receipt.business_finalization,
        fully_released: true,
      },
    },
    {
      ...receipt,
      business_finalization: {
        ...receipt.business_finalization,
        runtime_evidence: "cold_finalization_only",
      },
    },
    {
      ...receipt,
      business_finalization: {
        ...receipt.business_finalization,
        delivery: {
          ...receipt.business_finalization.delivery,
          body_sha256: "0".repeat(64),
        },
      },
    },
    {
      ...receipt,
      business_finalization: {
        ...receipt.business_finalization,
        acknowledgement_response: {
          ...receipt.business_finalization.acknowledgement_response,
          report_ref: "report.foreign",
        },
      },
    },
  ]) {
    f.set(invalid);
    await assert.rejects(f.owner.finish(proposal), /owner_response_invalid/);
  }
});

test("native unused status retires only this unadopted loan even when a duplicate Task reference is present", async () => {
  const f = fixture();
  const unused = {
    ...status(),
    phase: "fully_released",
    target: null,
    report: null,
    consumption_receipt: null,
    acknowledgement_request: null,
    acknowledgement_response: null,
    finished: null,
    execution_released: true,
  };
  f.set(unused);
  const actual = await f.owner.status();
  assert.equal(actual.execution_ref, "execution.original");
  assert.equal(
    actual.finished,
    null,
    "unused release cannot fabricate a completed Task or owner finish receipt",
  );
  for (const invalid of [
    { ...unused, target: status().target },
    { ...unused, resources: [] },
    {
      ...unused,
      acknowledgement_request: { caller_idempotency_key: "foreign.ack" },
    },
    { ...unused, acknowledgement_response: { acknowledged: true } },
    { ...unused, execution_released: false },
  ]) {
    f.set(invalid);
    await assert.rejects(f.owner.status(), /owner_response_invalid/);
  }
});
