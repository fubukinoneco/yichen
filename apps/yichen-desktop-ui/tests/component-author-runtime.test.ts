import assert from "node:assert/strict";
import test from "node:test";

import type {
  ComponentContentPatchEnvelope,
  ComponentInstanceCommand,
  InstanceRuntimeEntry,
  ComponentContentDocument,
  InstanceStatusDraft,
} from "../../../.tmp/yichen-contracts/index.js";
import { createComponentAuthorRuntimePort } from "../src/components/component-author-runtime.js";
import { synchronizeComponentProjectionHandoff } from "../src/components/component-projection-handoff.js";
import {
  installYichenDiagnosticsTestBridge,
  type YichenDiagnosticRecord,
} from "../src/diagnostics/yichen-diagnostics.js";
import {
  captureNotificationHistory,
  clearNotificationHistory,
} from "../src/notifications/notification-center.js";
import { DesktopRuntimeError } from "../src/platform/ipc-client.js";

const componentId = "yichen.journal";
const instanceId = "instance-journal-01";

// Host authorization tests need only a valid generic document/status, not a retired editor.
function richContentFromPlainText(text: string) { return { text }; }
function journalContentDocument(title: string, content: { text: string }): ComponentContentDocument {
  return { title, format_id: "text/plain", text: content.text, rich_document: null };
}
function journalStatusDraft(input: { instanceId: string; title: string; text: string; dirty: boolean; documentFormat: string }): InstanceStatusDraft {
  return { title: input.title, summary: null, dirty: input.dirty, current_object_ref: null, selection_ref: null, safe_fields: [], available_commands: [] };
}

function runtimeEntry(ownerId = componentId): InstanceRuntimeEntry {
  return {
    instance: {
      contract_version: 1,
      owner_kind: "component",
      owner_id: ownerId,
      instance_id: instanceId,
      person_id: "person-01",
      workspace_id: "workspace-01",
      lifecycle: "active",
      revision: 4,
    },
    status: null,
  };
}

function patch(
  patchId: string,
  ownerComponentId = componentId,
  ownerInstanceId = instanceId,
): ComponentContentPatchEnvelope {
  return {
    contract_version: 1,
    patch_id: patchId,
    component_id: ownerComponentId,
    instance_id: ownerInstanceId,
    expected_revision: 2,
    patch: { kind: "append_text", text: "hello" },
  };
}

function command(
  commandId: string,
  ownerComponentId = componentId,
  ownerInstanceId = instanceId,
): ComponentInstanceCommand {
  return {
    contract_version: 1,
    command_id: commandId,
    component_id: ownerComponentId,
    tool_id: "yichen.journal.content.patch",
    instance_id: ownerInstanceId,
    expected_revision: 2,
    command: { kind: "append_text", text: "hello" },
  };
}

test("author runtime binds every operation to one component instance", async () => {
  const calls: unknown[][] = [];
  const patchListeners: Array<(value: ComponentContentPatchEnvelope) => void> =
    [];
  const commandListeners: Array<(value: ComponentInstanceCommand) => void> = [];
  const document = journalContentDocument(
    "日志",
    richContentFromPlainText("正文"),
  );
  const backend = {
    status: async (...args: [string]) => {
      calls.push(["status", ...args]);
      return runtimeEntry();
    },
    publishStatus: async (
      ...args: [string, number, ReturnType<typeof journalStatusDraft>]
    ) => {
      calls.push(["publishStatus", ...args]);
      return runtimeEntry();
    },
    content: async (...args: [string]) => {
      calls.push(["content", ...args]);
      return {
        snapshot: null,
        pending_patches: [patch("matching")],
      };
    },
    publishContent: async (
      ...args: [string, string, number, typeof document, ReadonlyArray<string>]
    ) => {
      calls.push(["publishContent", ...args]);
      return { snapshot: null, pending_patches: [] };
    },
    rejectContentPatch: async (
      ...args: [string, string, number, string, string]
    ) => {
      calls.push(["rejectContentPatch", ...args]);
      return { snapshot: null, pending_patches: [] };
    },
    subscribeContentPatches: async (
      listener: (value: ComponentContentPatchEnvelope) => void,
    ) => {
      patchListeners.push(listener);
      return () => {};
    },
    pullCommands: async (...args: [string, number]) => {
      calls.push(["pullCommands", ...args]);
      return {
        commands: [command("matching-command")],
        remaining: 1,
      };
    },
    acknowledgeCommand: async (...args: [string, string]) => {
      calls.push(["acknowledgeCommand", ...args]);
      return { acknowledged_command_id: args[1], remaining: 0 };
    },
    writeFile: async () => undefined,
    subscribeCommands: async (
      listener: (value: ComponentInstanceCommand) => void,
    ) => {
      commandListeners.push(listener);
      return () => {};
    },
  };
  const runtime = createComponentAuthorRuntimePort(
    componentId,
    instanceId,
    backend,
  );

  let handoffCalls = 0;
  const unregisterHandoff = runtime.registerProjectionHandoff(() => {
    handoffCalls += 1;
  });
  await synchronizeComponentProjectionHandoff(componentId, instanceId);
  assert.equal(handoffCalls, 1);
  unregisterHandoff();

  await runtime.getStatus();
  const content = await runtime.getContent();
  await runtime.publishStatus(
    4,
    journalStatusDraft({
      instanceId,
      title: "日志",
      text: "正文",
      dirty: true,
      documentFormat: "rich_text",
    }),
  );
  await runtime.publishContent(2, document, ["matching"]);
  await runtime.rejectContentPatch(
    "matching",
    2,
    "yichen.journal.content_patch_local_unsynchronized",
  );
  const pulled = await runtime.pullCommands(5);
  await runtime.acknowledgeCommand("matching-command");
  const delivered: string[] = [];
  await runtime.subscribeContentPatches((value) =>
    delivered.push(value.patch_id),
  );
  assert.equal(patchListeners.length, 1);
  patchListeners[0]?.(patch("foreign", "yichen.other", "instance-other"));
  patchListeners[0]?.(patch("matching"));
  let deliveredCommandHints = 0;
  await runtime.subscribeCommandHints(() => {
    deliveredCommandHints += 1;
  });
  assert.equal(commandListeners.length, 1);
  commandListeners[0]?.(
    command("foreign-command", "yichen.other", "instance-other"),
  );
  commandListeners[0]?.(command("matching-command"));

  assert.deepEqual(Object.keys(runtime).sort(), [
    "acknowledgeCommand",
    "acquireInstanceResource",
    "acquireInstanceService",
    "componentId",
    "getContent",
    "getStatus",
    "instanceId",
    "publishContent",
    "publishStatus",
    "pullCommands",
    "registerProjectionHandoff",
    "rejectContentPatch",
    "reportDiagnostic",
    "subscribeCommandHints",
    "subscribeContentPatches",
    "writeFile",
  ]);
  assert.deepEqual(
    content.pending_patches.map((value) => value.patch_id),
    ["matching"],
  );
  assert.deepEqual(delivered, ["matching"]);
  assert.deepEqual(
    pulled.commands.map((value) => value.command_id),
    ["matching-command"],
  );
  assert.equal(
    pulled.commands[0]?.expected_revision,
    2,
    "an admitted command may predate the live runtime revision",
  );
  assert.equal(deliveredCommandHints, 1);
  assert.deepEqual(calls[0], ["status", instanceId]);
  assert.deepEqual(calls[1], ["content", instanceId]);
  assert.deepEqual(calls[2]?.slice(0, 3), ["publishStatus", instanceId, 4]);
  assert.deepEqual(calls[3]?.slice(0, 4), [
    "publishContent",
    componentId,
    instanceId,
    2,
  ]);
  assert.deepEqual(calls[4], [
    "rejectContentPatch",
    componentId,
    instanceId,
    2,
    "matching",
    "yichen.journal.content_patch_local_unsynchronized",
  ]);
  assert.deepEqual(calls[5], ["pullCommands", instanceId, 5]);
  assert.deepEqual(calls[6], [
    "acknowledgeCommand",
    instanceId,
    "matching-command",
  ]);
});

test("author runtime rejects backend data outside its binding", async () => {
  const validBackend = {
    status: async () => runtimeEntry(),
    publishStatus: async () => runtimeEntry(),
    content: async () => ({ snapshot: null, pending_patches: [] }),
    publishContent: async () => ({ snapshot: null, pending_patches: [] }),
    rejectContentPatch: async () => ({ snapshot: null, pending_patches: [] }),
    subscribeContentPatches: async () => () => {},
    pullCommands: async () => ({ commands: [], remaining: 0 }),
    acknowledgeCommand: async (_instanceId: string, commandId: string) => ({
      acknowledged_command_id: commandId,
      remaining: 0,
    }),
    writeFile: async () => undefined,
    subscribeCommands: async () => () => {},
  };
  const statusBackend = {
    ...validBackend,
    status: async () => runtimeEntry("yichen.other"),
  };
  const statusRuntime = createComponentAuthorRuntimePort(
    componentId,
    instanceId,
    statusBackend,
  );
  await assert.rejects(statusRuntime.getStatus(), /out-of-scope instance/u);

  const contentRuntime = createComponentAuthorRuntimePort(
    componentId,
    instanceId,
    {
      ...validBackend,
      content: async () => ({
        snapshot: null,
        pending_patches: [patch("foreign", "yichen.other")],
      }),
    },
  );
  await assert.rejects(
    contentRuntime.getContent(),
    /out-of-scope content patches/u,
  );

  const rejectRuntime = createComponentAuthorRuntimePort(
    componentId,
    instanceId,
    {
      ...validBackend,
      rejectContentPatch: async () => ({
        snapshot: null,
        pending_patches: [patch("foreign", "yichen.other")],
      }),
    },
  );
  await assert.rejects(
    rejectRuntime.rejectContentPatch(
      "matching",
      2,
      "yichen.journal.content_patch_local_unsynchronized",
    ),
    /out-of-scope content patches/u,
  );

  const commandRuntime = createComponentAuthorRuntimePort(
    componentId,
    instanceId,
    {
      ...validBackend,
      pullCommands: async () => ({
        commands: [command("foreign", "yichen.other")],
        remaining: 1,
      }),
    },
  );
  await assert.rejects(commandRuntime.pullCommands(), /out-of-scope commands/u);
});

test("author runtime rejects a substituted command acknowledgement", async () => {
  const backend = {
    status: async () => runtimeEntry(),
    publishStatus: async () => runtimeEntry(),
    content: async () => ({ snapshot: null, pending_patches: [] }),
    publishContent: async () => ({ snapshot: null, pending_patches: [] }),
    rejectContentPatch: async () => ({ snapshot: null, pending_patches: [] }),
    subscribeContentPatches: async () => () => {},
    pullCommands: async () => ({ commands: [], remaining: 0 }),
    acknowledgeCommand: async () => ({
      acknowledged_command_id: "substituted-command",
      remaining: 0,
    }),
    writeFile: async () => undefined,
    subscribeCommands: async () => () => {},
  };
  const runtime = createComponentAuthorRuntimePort(
    componentId,
    instanceId,
    backend,
  );

  await assert.rejects(
    runtime.acknowledgeCommand("expected-command"),
    /out-of-scope command/u,
  );
});

test("author runtime suppresses only recoverable status revision conflicts", async () => {
  clearNotificationHistory();
  let failure: DesktopRuntimeError = new DesktopRuntimeError(
    "component.instance_status_revision_conflict",
    "1".repeat(32),
  );
  const runtime = createComponentAuthorRuntimePort(componentId, instanceId, {
    ...successfulBackend(),
    publishStatus: async () => Promise.reject(failure),
  });
  const status = journalStatusDraft({
    instanceId,
    title: "Journal",
    text: "body",
    dirty: true,
    documentFormat: "rich_text",
  });
  try {
    await assert.rejects(runtime.publishStatus(4, status), (error: unknown) => {
      assert.equal(error, failure);
      assert.equal((error as Error).message, "Desktop runtime command failed");
      return true;
    });
    assert.deepEqual(captureNotificationHistory(), []);

    failure = new DesktopRuntimeError(
      "component.instance_status_store_unavailable",
      "2".repeat(32),
    );
    await assert.rejects(runtime.publishStatus(4, status), (error: unknown) => {
      assert.equal(error, failure);
      return true;
    });
    assert.equal(captureNotificationHistory().length, 1);
  } finally {
    clearNotificationHistory();
  }
});

test("author runtime leaves IPC failures to the Rust ledger and emits one safe notification", async () => {
  clearNotificationHistory();
  const writes: unknown[] = [];
  const restore = installYichenDiagnosticsTestBridge(async (request) => {
    writes.push(request);
    return {
      contract_version: 1,
      sequence: writes.length,
      recorded_at_unix_ms: 1,
      code: request.code,
      severity: "error",
      subsystem: "component_runtime",
      operation:
        request.code === "component.status_read_failed"
          ? "status_read"
          : "command_pull",
      phase: "runtime",
      result: "failed",
      retryable: true,
      correlation_id: request.correlation_id,
      trace_id: request.trace_id,
      component_id: request.component_id,
      instance_id: request.instance_id,
      cause_code: request.cause_code,
    } satisfies YichenDiagnosticRecord;
  });
  const traceId = "A".repeat(32);
  const failedBackend = {
    status: async () => Promise.reject({ traceId, privatePath: "C:\\secret" }),
    publishStatus: async () => runtimeEntry(),
    content: async () => ({ snapshot: null, pending_patches: [] }),
    publishContent: async () => ({ snapshot: null, pending_patches: [] }),
    rejectContentPatch: async () => ({ snapshot: null, pending_patches: [] }),
    subscribeContentPatches: async () => () => {},
    pullCommands: async () => Promise.reject(new Error("private command")),
    acknowledgeCommand: async (_instanceId: string, commandId: string) => ({
      acknowledged_command_id: commandId,
      remaining: 0,
    }),
    writeFile: async () => undefined,
    subscribeCommands: async () => () => {},
  };
  try {
    const runtime = createComponentAuthorRuntimePort(
      componentId,
      instanceId,
      failedBackend,
    );
    await assert.rejects(runtime.getStatus());
    await assert.rejects(runtime.pullCommands());

    assert.equal(writes.length, 0, "the Rust command wrapper owns IPC records");
    assert.deepEqual(
      captureNotificationHistory().map((item) => item.message),
      ["组件命令读取失败，请稍后重试。", "组件状态读取失败，请稍后重试。"],
    );
    assert.doesNotMatch(
      JSON.stringify(captureNotificationHistory()),
      /private|secret|path/iu,
    );
  } finally {
    restore();
    clearNotificationHistory();
  }
});

test("frontend scope validation writes exactly one diagnostic", async () => {
  clearNotificationHistory();
  const writes: unknown[] = [];
  const restore = installYichenDiagnosticsTestBridge(async (request) => {
    writes.push(request);
    return {
      contract_version: 1,
      sequence: 1,
      recorded_at_unix_ms: 1,
      code: request.code,
      severity: "error",
      subsystem: "component_runtime",
      operation: "status_read",
      phase: "runtime",
      result: "failed",
      retryable: true,
      correlation_id: request.correlation_id,
      trace_id: request.trace_id,
      component_id: request.component_id,
      instance_id: request.instance_id,
      cause_code: request.cause_code,
    } satisfies YichenDiagnosticRecord;
  });
  try {
    const validBackend = {
      status: async () => runtimeEntry("yichen.other"),
      publishStatus: async () => runtimeEntry(),
      content: async () => ({ snapshot: null, pending_patches: [] }),
      publishContent: async () => ({ snapshot: null, pending_patches: [] }),
      rejectContentPatch: async () => ({ snapshot: null, pending_patches: [] }),
      subscribeContentPatches: async () => () => {},
      pullCommands: async () => ({ commands: [], remaining: 0 }),
      acknowledgeCommand: async (_instanceId: string, commandId: string) => ({
        acknowledged_command_id: commandId,
        remaining: 0,
      }),
      writeFile: async () => undefined,
      subscribeCommands: async () => () => {},
    };
    const runtime = createComponentAuthorRuntimePort(
      componentId,
      instanceId,
      validBackend,
    );
    await assert.rejects(runtime.getStatus(), /out-of-scope instance/u);
    assert.equal(writes.length, 1);
    assert.equal(
      (writes[0] as { code: string }).code,
      "component.status_read_failed",
    );
    assert.equal(captureNotificationHistory().length, 1);
  } finally {
    restore();
    clearNotificationHistory();
  }
});

test("author diagnostics are bound to the current component and instance", async () => {
  clearNotificationHistory();
  const writes: Parameters<
    Parameters<typeof installYichenDiagnosticsTestBridge>[0]
  >[0][] = [];
  const restore = installYichenDiagnosticsTestBridge(async (request) => {
    writes.push(request);
    return diagnosticRecord(request, writes.length, "author_operation");
  });
  try {
    const runtime = createComponentAuthorRuntimePort(
      componentId,
      instanceId,
      successfulBackend(),
    );
    await runtime.reportDiagnostic("yichen.journal.document_import_failed");
    await assert.rejects(
      runtime.reportDiagnostic("yichen.music_player.media_load_failed"),
      /component\.author_diagnostic_cause_invalid/u,
    );
    await assert.rejects(
      runtime.reportDiagnostic("yichen.journal.C:\\private\\entry.txt"),
      /component\.author_diagnostic_cause_invalid/u,
    );

    assert.equal(writes.length, 1);
    assert.deepEqual(writes[0], {
      contract_version: 1,
      code: "component.author_operation_failed",
      correlation_id: writes[0]?.correlation_id,
      trace_id: null,
      component_id: componentId,
      instance_id: instanceId,
      cause_code: "yichen.journal.document_import_failed",
    });
    assert.equal(
      captureNotificationHistory().length,
      0,
      "the author-owned notification remains the single user message",
    );
  } finally {
    restore();
    clearNotificationHistory();
  }
});

test("event subscription failures are durable, scoped, and notified once", async () => {
  clearNotificationHistory();
  const writes: Parameters<
    Parameters<typeof installYichenDiagnosticsTestBridge>[0]
  >[0][] = [];
  const restore = installYichenDiagnosticsTestBridge(async (request) => {
    writes.push(request);
    return diagnosticRecord(
      request,
      writes.length,
      request.code === "component.content_read_failed"
        ? "content_read"
        : "command_pull",
    );
  });
  try {
    const runtime = createComponentAuthorRuntimePort(componentId, instanceId, {
      ...successfulBackend(),
      subscribeContentPatches: async () =>
        Promise.reject(new Error("C:\\private\\content.txt")),
      writeFile: async () => undefined,
      subscribeCommands: async () =>
        Promise.reject(new Error("private command body")),
    });
    await assert.rejects(runtime.subscribeContentPatches(() => undefined));
    await assert.rejects(runtime.subscribeCommandHints(() => undefined));
    await Promise.resolve();

    assert.deepEqual(
      writes.map((request) => ({
        code: request.code,
        componentId: request.component_id,
        instanceId: request.instance_id,
        causeCode: request.cause_code,
      })),
      [
        {
          code: "component.content_read_failed",
          componentId,
          instanceId,
          causeCode: "component.content_patch_subscription_failed",
        },
        {
          code: "component.command_pull_failed",
          componentId,
          instanceId,
          causeCode: "component.command_hint_subscription_failed",
        },
      ],
    );
    assert.equal(captureNotificationHistory().length, 2);
    assert.doesNotMatch(JSON.stringify(writes), /private|content\.txt|body/iu);
  } finally {
    restore();
    clearNotificationHistory();
  }
});

function successfulBackend() {
  return {
    status: async () => runtimeEntry(),
    publishStatus: async () => runtimeEntry(),
    content: async () => ({ snapshot: null, pending_patches: [] }),
    publishContent: async () => ({ snapshot: null, pending_patches: [] }),
    rejectContentPatch: async () => ({ snapshot: null, pending_patches: [] }),
    subscribeContentPatches: async () => () => {},
    pullCommands: async () => ({ commands: [], remaining: 0 }),
    acknowledgeCommand: async (_instanceId: string, commandId: string) => ({
      acknowledged_command_id: commandId,
      remaining: 0,
    }),
    writeFile: async () => undefined,
    subscribeCommands: async () => () => {},
  };
}

function diagnosticRecord(
  request: Parameters<
    Parameters<typeof installYichenDiagnosticsTestBridge>[0]
  >[0],
  sequence: number,
  operation: YichenDiagnosticRecord["operation"],
): YichenDiagnosticRecord {
  return {
    contract_version: 1,
    sequence,
    recorded_at_unix_ms: 1,
    code: request.code,
    severity: "error",
    subsystem: "component_runtime",
    operation,
    phase: "runtime",
    result: "failed",
    retryable: true,
    correlation_id: request.correlation_id,
    trace_id: request.trace_id,
    component_id: request.component_id,
    instance_id: request.instance_id,
    cause_code: request.cause_code,
  };
}
