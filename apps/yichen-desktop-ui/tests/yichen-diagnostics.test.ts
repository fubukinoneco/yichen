import assert from "node:assert/strict";
import test from "node:test";

import {
  installYichenDiagnosticsTestBridge,
  recordYichenDiagnostic,
  type YichenDiagnosticRecord,
} from "../src/diagnostics/yichen-diagnostics.js";
import {
  captureNotificationHistory,
  clearNotificationHistory,
} from "../src/notifications/notification-center.js";
import {
  classifyResourceIndexSystemMessage,
  commandFailureNotificationLevel,
  shouldBridgeCommandFailure,
  systemNotificationSemanticFingerprint,
} from "../src/notifications/system-notification-bridge.js";
import { DesktopRuntimeError } from "../src/platform/ipc-client.js";

test("diagnostics bridge persists only stable safe fields", async () => {
  clearNotificationHistory();
  const writes: unknown[] = [];
  const restore = installYichenDiagnosticsTestBridge(async (request) => {
    writes.push(request);
    return record(1, request.code);
  });
  try {
    await recordYichenDiagnostic({
      code: "component.render_failed",
      componentId: "C:\\private\\token.txt",
      instanceId: "C:\\private\\instance.txt",
      causeCode: "C:\\private\\cause.txt",
    });
    assert.equal(writes.length, 1);
    const write = writes[0] as Readonly<Record<string, unknown>>;
    assert.equal(write.contract_version, 1);
    assert.equal(write.code, "component.render_failed");
    assert.match(String(write.correlation_id), /^[a-f0-9]{32}$/u);
    assert.deepEqual(Object.keys(write).sort(), [
      "cause_code",
      "code",
      "component_id",
      "contract_version",
      "correlation_id",
      "instance_id",
      "trace_id",
    ]);
    assert.equal(write.component_id, null);
    assert.equal(write.instance_id, null);
    assert.equal(write.cause_code, null);
    assert.equal(write.trace_id, null);
    const encoded = JSON.stringify(writes);
    for (const forbidden of [
      "private",
      "token",
      "message",
      "path",
      "secret",
      "content",
      "error",
    ]) {
      assert.doesNotMatch(encoded, new RegExp(forbidden, "iu"));
    }
  } finally {
    restore();
    clearNotificationHistory();
  }
});

test("actionable component notifications deduplicate while diagnostics stay complete", async () => {
  clearNotificationHistory();
  let now = 10_000;
  let sequence = 0;
  const writes: unknown[] = [];
  const restore = installYichenDiagnosticsTestBridge(
    async (request) => {
      writes.push(request);
      sequence += 1;
      return record(sequence, request.code, request.component_id);
    },
    () => now,
  );
  try {
    const input = {
      code: "component.status_publish_failed" as const,
      componentId: "yichen.journal",
    };
    await recordYichenDiagnostic(input);
    await recordYichenDiagnostic(input);
    assert.equal(writes.length, 2, "every occurrence remains diagnosable");
    assert.deepEqual(
      captureNotificationHistory().map((item) => item.message),
      ["组件状态保存失败，请重试当前操作。"],
    );

    now += 30_000;
    await recordYichenDiagnostic(input);
    assert.equal(writes.length, 3);
    assert.equal(captureNotificationHistory().length, 2);
  } finally {
    restore();
    clearNotificationHistory();
  }
});

test("diagnostic write failures degrade to one bounded user notification", async () => {
  clearNotificationHistory();
  const restore = installYichenDiagnosticsTestBridge(async () => {
    throw new Error("C:\\secret\\raw-error.txt");
  });
  try {
    await recordYichenDiagnostic({ code: "component.command_pull_failed" });
    await recordYichenDiagnostic({ code: "component.command_pull_failed" });
    assert.deepEqual(
      captureNotificationHistory().map((item) => item.message),
      ["组件诊断暂时无法保存；请重试操作，持续发生时重启易辰。"],
    );
    const history = JSON.stringify(captureNotificationHistory());
    assert.doesNotMatch(history, /secret|raw-error|\\/iu);
  } finally {
    restore();
    clearNotificationHistory();
  }
});

for (const authenticationError of [
  "identity.authentication_required",
  new DesktopRuntimeError(
    "identity.authentication_required",
    "abcdef0123456789abcdef0123456789",
  ),
]) {
  test(`a diagnostic completing after logout discards ${typeof authenticationError === "string" ? "a Tauri guard rejection" : "an envelope rejection"}`, async () => {
    clearNotificationHistory();
    const restore = installYichenDiagnosticsTestBridge(async () => {
      throw authenticationError;
    });
    try {
      await recordYichenDiagnostic({
        code: "component.projection_restore_deferred",
      });
      assert.deepEqual(captureNotificationHistory(), []);
    } finally {
      restore();
      clearNotificationHistory();
    }
  });
}

test("component command mirrors defer to diagnostics so one failure makes one toast", async () => {
  clearNotificationHistory();
  const restore = installYichenDiagnosticsTestBridge(async (request) =>
    record(1, request.code, request.component_id),
  );
  try {
    await recordYichenDiagnostic({
      code: "component.instance_control_failed",
      componentId: "yichen.journal",
    });
    assert.equal(shouldBridgeCommandFailure("component"), false);
    assert.equal(shouldBridgeCommandFailure("layout"), true);
    assert.deepEqual(
      captureNotificationHistory().map((item) => item.message),
      ["组件状态切换失败，请稍后重试。"],
    );
  } finally {
    restore();
    clearNotificationHistory();
  }
});

test("normal resource index polling waits never become system failures", () => {
  const first =
    "工作台任务尚未返回完整输出，系统会继续读取同一任务，无需重复点击；下次恢复 08/02 11:29:49";
  const later =
    "工作台任务尚未返回完整输出，系统会继续读取同一任务，无需重复点击；下次恢复 08/02 11:30:04";

  assert.equal(classifyResourceIndexSystemMessage(first), "normal_wait");
  assert.equal(
    classifyResourceIndexSystemMessage(
      "resource.index_external_evidence_still_processing",
    ),
    "normal_wait",
  );
  assert.equal(
    classifyResourceIndexSystemMessage(
      "外部信息任务超过本次调用总时限，系统将按本阶段重试预算继续处理",
    ),
    "normal_wait",
  );
  assert.equal(
    shouldBridgeCommandFailure("resource-index:batch-1", first),
    false,
  );
  assert.equal(
    systemNotificationSemanticFingerprint("资源索引", first),
    systemNotificationSemanticFingerprint("资源索引", later),
  );
});

test("resource index notification classification preserves action and failure", () => {
  assert.equal(
    classifyResourceIndexSystemMessage("等待确认资源项分类"),
    "action_required",
  );
  assert.equal(
    commandFailureNotificationLevel("等待确认资源项分类"),
    "warning",
  );
  assert.equal(
    classifyResourceIndexSystemMessage(
      "索引任务状态读取失败，将自动重试（resource.manager_storage_unavailable）",
    ),
    "failure",
  );
  assert.equal(
    commandFailureNotificationLevel(
      "索引任务状态读取失败，将自动重试（resource.manager_storage_unavailable）",
    ),
    "error",
  );
  assert.equal(
    shouldBridgeCommandFailure(
      "resource-index:batch-1",
      "索引任务状态读取失败，将自动重试（resource.manager_storage_unavailable）",
    ),
    true,
  );
});

test("identity cleanup has an actionable restart notification", async () => {
  clearNotificationHistory();
  const restore = installYichenDiagnosticsTestBridge(async (request) =>
    record(1, request.code, request.component_id),
  );
  try {
    await recordYichenDiagnostic({
      code: "component.identity_cleanup_failed",
      causeCode: "component.instance_runtime_clear_failed",
    });
    assert.equal(shouldBridgeCommandFailure("logout"), true);
    assert.deepEqual(
      captureNotificationHistory().map((item) => item.message),
      ["身份已退出，但组件会话清理失败；请重启易辰后再登录。"],
    );
  } finally {
    restore();
    clearNotificationHistory();
  }
});

test("the same trace deduplicates notifications across runtime scopes", async () => {
  clearNotificationHistory();
  const restore = installYichenDiagnosticsTestBridge(async (request) =>
    record(1, request.code, request.component_id),
  );
  try {
    const traceId = "abcdef0123456789abcdef0123456789";
    await recordYichenDiagnostic({
      code: "component.status_read_failed",
      traceId,
    });
    await recordYichenDiagnostic({
      code: "component.status_read_failed",
      componentId: "yichen.journal",
      instanceId: "instance-01",
      traceId: traceId.toUpperCase(),
    });
    assert.equal(captureNotificationHistory().length, 1);
  } finally {
    restore();
    clearNotificationHistory();
  }
});

function record(
  sequence: number,
  code: YichenDiagnosticRecord["code"],
  componentId: string | null = null,
): YichenDiagnosticRecord {
  const operation =
    code === "component.render_failed"
      ? "render"
      : code === "component.identity_cleanup_failed"
        ? "identity_cleanup"
        : code === "component.status_publish_failed"
          ? "status_publish"
          : code === "component.instance_control_failed"
            ? "instance_control"
            : "command_pull";
  return {
    contract_version: 1,
    sequence,
    recorded_at_unix_ms: 1,
    code,
    severity: "error",
    subsystem: "component_runtime",
    operation,
    phase:
      code === "component.identity_cleanup_failed" ? "shutdown" : "runtime",
    result: "failed",
    retryable: code !== "component.identity_cleanup_failed",
    correlation_id: sequence.toString(16).padStart(32, "0"),
    trace_id: null,
    component_id: componentId,
    instance_id: null,
    cause_code: null,
  };
}
