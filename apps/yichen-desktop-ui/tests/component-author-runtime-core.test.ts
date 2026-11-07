import assert from "node:assert/strict";
import test from "node:test";

import type {
  ComponentContentPatchEnvelope,
  ComponentInstanceCommand,
  InstanceRuntimeEntry,
  InstanceStatusDraft,
} from "../../../.tmp/yichen-contracts/index.js";
import {
  type ComponentAuthorRuntimeBackend,
  type ComponentAuthorRuntimeDiagnosticInput,
  type ComponentAuthorRuntimeDiagnostics,
  type ComponentAuthorRuntimeServices,
  createComponentAuthorRuntimePortCore,
} from "../src/components/component-author-runtime-core.js";

const componentId = "yichen.journal";
const instanceId = "journal-pure-instance";

function entry(ownerId = componentId): InstanceRuntimeEntry {
  return {
    instance: {
      contract_version: 1,
      owner_kind: "component",
      owner_id: ownerId,
      instance_id: instanceId,
      person_id: "original-person",
      workspace_id: "original-workspace",
      lifecycle: "active",
      revision: 4,
    },
    status: null,
  };
}

function status(): InstanceStatusDraft {
  return {
    title: "Original",
    summary: null,
    dirty: true,
    current_object_ref: null,
    selection_ref: null,
    safe_fields: [],
    available_commands: [],
  };
}

function backend(): ComponentAuthorRuntimeBackend {
  return {
    status: async () => entry(),
    publishStatus: async () => entry(),
    content: async () => ({ snapshot: null, pending_patches: [] }),
    publishContent: async () => ({ snapshot: null, pending_patches: [] }),
    rejectContentPatch: async () => ({ snapshot: null, pending_patches: [] }),
    pullCommands: async () => ({ commands: [], remaining: 0 }),
    acknowledgeCommand: async (_instanceId, commandId) => ({
      acknowledged_command_id: commandId,
      remaining: 0,
    }),
    subscribeCommands: async () => () => {},
    subscribeContentPatches: async () => () => {},
    writeFile: async () => {
      throw new Error("component.isolated_method_unsupported");
    },
  };
}

function injectedRealm() {
  const records: ComponentAuthorRuntimeDiagnosticInput[] = [];
  const notifications: ComponentAuthorRuntimeDiagnosticInput[] = [];
  const authorRecords: ComponentAuthorRuntimeDiagnosticInput[] = [];
  const diagnostics: ComponentAuthorRuntimeDiagnostics = {
    diagnosticTraceId: () => "1".repeat(32),
    recordYichenDiagnostic: async (input) => {
      records.push(input);
    },
    notifyYichenDiagnostic: (input) => {
      notifications.push(input);
    },
    recordYichenDiagnosticWithoutNotification: async (input) => {
      authorRecords.push(input);
    },
  };
  const services: ComponentAuthorRuntimeServices = {
    registerProjectionHandoff: () => () => {},
    acquireInstanceResource: (
      _componentId,
      _instanceId,
      _resourceId,
      create,
    ) => {
      const original = create();
      return { value: original.value, release: () => void original.dispose() };
    },
    acquireInstanceService: (_componentId, _instanceId, _serviceId, create) => {
      const original = create();
      return { value: original.value, release: () => void original.dispose() };
    },
  };
  return { diagnostics, services, records, notifications, authorRecords };
}

test("pure author assembly keeps factories, handlers and leases in the injected realm", async () => {
  const realm = injectedRealm();
  const calls: unknown[][] = [];
  const controller = { original: true };
  let disposals = 0;
  const create = () => ({
    value: controller,
    dispose: () => {
      disposals += 1;
    },
  });
  const handler = () => undefined;
  const unregister = () => undefined;
  const runtime = createComponentAuthorRuntimePortCore(
    componentId,
    instanceId,
    {
      backend: {
        ...backend(),
        status: async (...args) => {
          calls.push(["status", ...args]);
          return entry();
        },
        publishStatus: async (...args) => {
          calls.push(["publishStatus", ...args]);
          return entry();
        },
        pullCommands: async (...args) => {
          calls.push(["pullCommands", ...args]);
          return { commands: [], remaining: 0 };
        },
      },
      diagnostics: realm.diagnostics,
      services: {
        registerProjectionHandoff: (...args) => {
          calls.push(["handoff", ...args]);
          return unregister;
        },
        acquireInstanceResource: (...args) => {
          calls.push(["resource", ...args]);
          return realm.services.acquireInstanceResource(...args);
        },
        acquireInstanceService: (...args) => {
          calls.push(["service", ...args]);
          return realm.services.acquireInstanceService(...args);
        },
      },
    },
  );
  assert.ok(Object.isFrozen(runtime));
  assert.equal(runtime.registerProjectionHandoff(handler), unregister);
  const resource = runtime.acquireInstanceResource("original-resource", create);
  assert.ok(runtime.acquireInstanceService);
  const service = runtime.acquireInstanceService("original-controller", create);
  assert.equal(resource.value, controller);
  assert.equal(service.value, controller);
  assert.deepEqual(calls.slice(0, 3), [
    ["handoff", componentId, instanceId, handler],
    ["resource", componentId, instanceId, "original-resource", create],
    ["service", componentId, instanceId, "original-controller", create],
  ]);
  await runtime.getStatus();
  const originalStatus = status();
  await runtime.publishStatus(4, originalStatus);
  await runtime.pullCommands();
  assert.deepEqual(calls.slice(3), [
    ["status", instanceId],
    ["publishStatus", instanceId, 4, originalStatus],
    ["pullCommands", instanceId, 32],
  ]);
  assert.equal(disposals, 0, "assembly does not dispose the injected owner");
  resource.release();
  service.release();
  assert.equal(disposals, 2);
  assert.deepEqual(realm.records, []);
  assert.deepEqual(realm.notifications, []);
});

test("pure author assembly rejects substituted facts through only injected diagnostics", async () => {
  const realm = injectedRealm();
  const foreignPatch: ComponentContentPatchEnvelope = {
    contract_version: 1,
    component_id: "yichen.other",
    instance_id: "other-instance",
    patch_id: "foreign-patch",
    expected_revision: 1,
    patch: { kind: "append_text", text: "private body" },
  };
  const foreignCommand: ComponentInstanceCommand = {
    contract_version: 1,
    component_id: "yichen.other",
    instance_id: "other-instance",
    command_id: "foreign-command",
    expected_revision: 1,
    tool_id: "yichen.other.content.patch",
    command: { kind: "append_text", text: "private body" },
  };
  const runtime = createComponentAuthorRuntimePortCore(
    componentId,
    instanceId,
    {
      ...realm,
      backend: {
        ...backend(),
        status: async () => entry("yichen.other"),
        content: async () => ({
          snapshot: null,
          pending_patches: [foreignPatch],
        }),
        pullCommands: async () => ({
          commands: [foreignCommand],
          remaining: 0,
        }),
        acknowledgeCommand: async () => ({
          acknowledged_command_id: "substituted-command",
          remaining: 0,
        }),
      },
    },
  );
  await assert.rejects(runtime.getStatus(), /out-of-scope instance/u);
  await assert.rejects(runtime.getContent(), /out-of-scope content patches/u);
  await assert.rejects(runtime.pullCommands(), /out-of-scope commands/u);
  await assert.rejects(
    runtime.acknowledgeCommand("original-command"),
    /out-of-scope command/u,
  );
  assert.deepEqual(
    realm.records.map((input) => input.code),
    [
      "component.status_read_failed",
      "component.content_read_failed",
      "component.command_pull_failed",
      "component.command_ack_failed",
    ],
  );
  assert.ok(
    realm.records.every(
      (input) =>
        input.componentId === componentId && input.instanceId === instanceId,
    ),
  );
  assert.deepEqual(realm.notifications, []);
  assert.doesNotMatch(
    JSON.stringify(realm.records),
    /private|foreign-patch|foreign-command/u,
  );
});

test("pure author assembly preserves status CAS recovery and finite author diagnostics", async () => {
  const realm = injectedRealm();
  const conflict = { code: "component.instance_status_revision_conflict" };
  let failure: unknown = conflict;
  let rejectedPatches = 0;
  const runtime = createComponentAuthorRuntimePortCore(
    componentId,
    instanceId,
    {
      ...realm,
      backend: {
        ...backend(),
        publishStatus: async () => Promise.reject(failure),
        rejectContentPatch: async () => {
          rejectedPatches += 1;
          return { snapshot: null, pending_patches: [] };
        },
      },
    },
  );
  await assert.rejects(
    runtime.publishStatus(4, status()),
    (error) => error === conflict,
  );
  assert.deepEqual(realm.notifications, []);
  failure = {
    code: "component.instance_status_store_unavailable",
    privatePath: "C:\\private",
  };
  await assert.rejects(
    runtime.publishStatus(4, status()),
    (error) => error === failure,
  );
  assert.deepEqual(realm.notifications, [
    {
      code: "component.status_publish_failed",
      componentId,
      instanceId,
      traceId: "1".repeat(32),
    },
  ]);
  await runtime.reportDiagnostic("yichen.journal.document_import_failed");
  for (const cause of [
    "yichen.other.document_import_failed",
    "yichen.journal.C:\\private",
    `yichen.journal.${"a".repeat(128)}`,
  ]) {
    await assert.rejects(
      runtime.reportDiagnostic(cause),
      /author_diagnostic_cause_invalid/u,
    );
    await assert.rejects(
      runtime.rejectContentPatch("original-patch", 1, cause),
      /content_patch_rejection_cause_invalid/u,
    );
  }
  assert.equal(rejectedPatches, 0);
  assert.deepEqual(realm.authorRecords, [
    {
      code: "component.author_operation_failed",
      componentId,
      instanceId,
      causeCode: "yichen.journal.document_import_failed",
    },
  ]);
  assert.doesNotMatch(
    JSON.stringify([
      ...realm.records,
      ...realm.notifications,
      ...realm.authorRecords,
    ]),
    /privatePath|C:\\/u,
  );
});

test("pure author assembly never replaces unsupported capabilities with Desktop authority", async () => {
  const realm = injectedRealm();
  let unsupportedWrites = 0;
  const runtime = createComponentAuthorRuntimePortCore(
    componentId,
    instanceId,
    {
      ...realm,
      backend: {
        ...backend(),
        writeFile: async () => {
          unsupportedWrites += 1;
          throw new Error("component.isolated_method_unsupported");
        },
        subscribeContentPatches: async () => {
          throw new Error("component.isolated_subscription_unsupported");
        },
      },
    },
  );
  await assert.rejects(
    runtime.writeFile({
      target_reference_id: "original-ref",
      bytes: [1],
      expected_extension: "txt",
    }),
    /isolated_method_unsupported/u,
  );
  await assert.rejects(
    runtime.subscribeContentPatches(() => undefined),
    /isolated_subscription_unsupported/u,
  );
  assert.equal(unsupportedWrites, 1);
  assert.equal(realm.notifications.length, 1);
  assert.deepEqual(realm.records, [
    {
      code: "component.content_read_failed",
      componentId,
      instanceId,
      causeCode: "component.content_patch_subscription_failed",
      traceId: "1".repeat(32),
    },
  ]);
});
