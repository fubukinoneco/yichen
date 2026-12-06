import assert from "node:assert/strict";
import test from "node:test";
import type { StandardTaskReference } from "../../../.tmp/yichen-contracts/index.js";
import { DesktopRuntimeError } from "../src/platform/ipc-client.js";
import {
  createLocalStandardTaskRuntime,
  standardTaskControlAvailable,
  standardTaskControlKey,
  standardTaskViewKey,
} from "../src/platform/standard-task-runtime.js";

const reference: StandardTaskReference = {
  schema_version: 1,
  provider_id: "yichen.resource_manager",
  type_id: "yichen.resource_manager.stage1",
  task_ref: "stage1-run:original",
  owner_locator: "resource:7",
};

test("standard task runtime pins the authenticated source and forwards only finite commands with original references", async () => {
  const seen: Array<{ command: string; protocol: string; payload: unknown }> =
    [];
  const runtime = createLocalStandardTaskRuntime(
    "authenticated-personal-source",
    async <TRequest, TResponse>(
      command: string,
      protocol: string,
      payload: TRequest,
    ) => {
      seen.push({ command, protocol, payload });
      return { original_owner_response: true } as TResponse;
    },
  );
  const list = {
    schema_version: 1,
    provider_id: "yichen.resource_manager",
    type_id: null,
    limit: 200,
  };
  const control = {
    reference,
    expected_revision: "source:2:generation:3",
    caller_idempotency_key: "original-user-intent",
    action: "cancel" as const,
  };
  await runtime.list(list);
  await runtime.get(reference);
  await runtime.control(control);
  await runtime.report(reference);
  assert.deepEqual(seen, [
    {
      command: "standard_task_list",
      protocol: "standard_task.list",
      payload: { workspace_id: "authenticated-personal-source", request: list },
    },
    {
      command: "standard_task_get",
      protocol: "standard_task.get",
      payload: {
        workspace_id: "authenticated-personal-source",
        request: reference,
      },
    },
    {
      command: "standard_task_control",
      protocol: "standard_task.control",
      payload: {
        workspace_id: "authenticated-personal-source",
        request: control,
      },
    },
    {
      command: "standard_task_report",
      protocol: "standard_task.report",
      payload: {
        workspace_id: "authenticated-personal-source",
        request: reference,
      },
    },
  ]);
  assert.equal(
    standardTaskViewKey(reference),
    JSON.stringify([
      reference.provider_id,
      reference.type_id,
      reference.task_ref,
      reference.owner_locator,
    ]),
  );
  assert.deepEqual(
    Object.keys(runtime).sort(),
    ["control", "get", "list", "report"],
    "the retained view cannot submit, acknowledge, or invoke tools",
  );
});

test("control keys retain the original owner/source and finite intent without a growing map", async () => {
  const original = await standardTaskControlKey(
    "authenticated-owner-device/source-a",
    reference,
    "owner:epoch:7",
    "cancel",
  );
  assert.equal(
    original,
    await standardTaskControlKey(
      "authenticated-owner-device/source-a",
      { ...reference },
      "owner:epoch:7",
      "cancel",
    ),
  );
  for (const alternate of [
    await standardTaskControlKey(
      "other-authenticated-owner/source-a",
      reference,
      "owner:epoch:7",
      "cancel",
    ),
    await standardTaskControlKey(
      "authenticated-owner-device/source-b",
      reference,
      "owner:epoch:7",
      "cancel",
    ),
    await standardTaskControlKey(
      "authenticated-owner-device/source-a",
      reference,
      "owner:epoch:8",
      "cancel",
    ),
    await standardTaskControlKey(
      "authenticated-owner-device/source-a",
      reference,
      "owner:epoch:7",
      "pause",
    ),
    await standardTaskControlKey(
      "authenticated-owner-device/source-a",
      { ...reference, owner_locator: "resource:8" },
      "owner:epoch:7",
      "cancel",
    ),
  ])
    assert.notEqual(original, alternate);
  assert.match(original, /^system-panel:v1:[0-9a-f]{64}$/);
});

test("missing WebCrypto disables control explicitly and never substitutes a weak fallback key", async () => {
  const descriptor = Object.getOwnPropertyDescriptor(globalThis, "crypto");
  Object.defineProperty(globalThis, "crypto", {
    configurable: true,
    value: undefined,
  });
  try {
    assert.equal(standardTaskControlAvailable(), false);
    await assert.rejects(
      standardTaskControlKey("owner/source", reference, "job:7", "cancel"),
      (error) =>
        error instanceof DesktopRuntimeError &&
        error.code === "standard_task.control_crypto_unavailable",
    );
  } finally {
    if (descriptor === undefined) Reflect.deleteProperty(globalThis, "crypto");
    else Object.defineProperty(globalThis, "crypto", descriptor);
  }
});
