import assert from "node:assert/strict";
import test from "node:test";
import { fileURLToPath } from "node:url";
import { build } from "esbuild";

const shimPath = fileURLToPath(
  new URL("../frontend/src/component-author-diagnostics.ts", import.meta.url),
);
const notificationsPath = fileURLToPath(
  new URL(
    "../../yichen-desktop-ui/src/notifications/notification-center.ts",
    import.meta.url,
  ),
);
const built = await build({
  stdin: {
    contents: `export * from ${JSON.stringify(shimPath)};
      export { captureNotificationHistory, clearNotificationHistory } from ${JSON.stringify(notificationsPath)};`,
    sourcefile: "component-author-diagnostics-test-entry.mjs",
    resolveDir: fileURLToPath(new URL(".", import.meta.url)),
    loader: "js",
  },
  bundle: true,
  write: false,
  format: "esm",
  platform: "node",
  target: "es2022",
  metafile: true,
});
const scope = Object.freeze({
  componentId: "yichen.owned",
  instanceId: "owned-instance",
});
let realmSequence = 0;

// A fresh module is a fresh child realm, not a production binding reset API.
async function createRealm() {
  const source = `${built.outputFiles[0].text}\n// synthetic realm ${realmSequence++}`;
  return import(
    `data:text/javascript;base64,${Buffer.from(source).toString("base64")}`
  );
}

function input(code, extra = {}) {
  return { ...scope, code, ...extra };
}

test("child diagnostics imports only the pure local notification center and fails closed before binding", async () => {
  const realm = await createRealm();
  const inputs = Object.keys(built.metafile.inputs)
    .map((path) => path.replaceAll("\\", "/"))
    .filter((path) => path.endsWith(".ts"))
    .sort();
  assert.equal(inputs.length, 2);
  assert.ok(inputs[0].endsWith("/notifications/notification-center.ts"));
  assert.ok(
    inputs[1].endsWith("/frontend/src/component-author-diagnostics.ts"),
  );
  assert.deepEqual(Object.keys(realm).sort(), [
    "bindComponentAuthorDiagnostics",
    "captureNotificationHistory",
    "clearNotificationHistory",
    "diagnosticTraceId",
    "notifyYichenDiagnostic",
    "recordYichenDiagnostic",
    "recordYichenDiagnosticWithoutNotification",
  ]);
  await assert.rejects(
    realm.recordYichenDiagnostic(input("component.status_read_failed")),
    /diagnostics_unbound/,
  );
  assert.throws(
    () => realm.notifyYichenDiagnostic(input("component.status_read_failed")),
    /diagnostics_unbound/,
  );
  const calls = [];
  for (const invalidScope of [
    null,
    {},
    { ...scope, componentId: "other/path" },
    { ...scope, componentId: "a." + "b".repeat(127) },
    { ...scope, instanceId: "../../owner" },
    { ...scope, instanceId: "i".repeat(129) },
  ]) {
    assert.throws(
      () =>
        realm.bindComponentAuthorDiagnostics(invalidScope, async (...args) =>
          calls.push(args),
        ),
      /binding_invalid/,
    );
  }
  assert.throws(
    () => realm.bindComponentAuthorDiagnostics(scope, undefined),
    /binding_invalid/,
  );
  assert.equal(calls.length, 0);
  assert.equal(realm.captureNotificationHistory().length, 0);
  assert.equal(
    realm.diagnosticTraceId({ traceId: "AB".repeat(16) }),
    "ab".repeat(16),
  );
  assert.equal(realm.diagnosticTraceId({ traceId: "../../secret" }), undefined);
  assert.equal(realm.diagnosticTraceId(null), undefined);
  assert.equal(
    realm.diagnosticTraceId({
      get traceId() {
        throw new Error("secret");
      },
    }),
    undefined,
  );
});

test("one-shot binding captures the owner and callback without a rebinding or ledger lookup export", async () => {
  const realm = await createRealm();
  const mutableScope = { ...scope };
  const originalCalls = [];
  const replacementCalls = [];
  const writer = async (...args) => originalCalls.push(args);
  const diagnostics = realm.bindComponentAuthorDiagnostics(
    mutableScope,
    writer,
  );
  assert.ok(Object.isFrozen(diagnostics));
  assert.deepEqual(Object.keys(diagnostics).sort(), [
    "diagnosticTraceId",
    "notifyYichenDiagnostic",
    "recordYichenDiagnostic",
    "recordYichenDiagnosticWithoutNotification",
  ]);
  for (const [name, callback] of Object.entries(diagnostics)) {
    assert.equal(callback, realm[name]);
  }
  mutableScope.componentId = "other.component";
  mutableScope.instanceId = "other-instance";
  assert.throws(
    () => realm.bindComponentAuthorDiagnostics(scope, writer),
    /already_bound/,
  );
  assert.throws(
    () =>
      realm.bindComponentAuthorDiagnostics(mutableScope, async (...args) =>
        replacementCalls.push(args),
      ),
    /already_bound/,
  );
  await diagnostics.recordYichenDiagnosticWithoutNotification(
    input("component.status_read_failed"),
  );
  assert.deepEqual(originalCalls, [["yichen.owned.status_read_failed"]]);
  await assert.rejects(
    diagnostics.recordYichenDiagnosticWithoutNotification({
      ...mutableScope,
      code: "component.status_read_failed",
    }),
    /scope_invalid/,
  );
  assert.equal(replacementCalls.length, 0);
  assert.equal(realm.captureNotificationHistory().length, 0);

  const accessorRealm = await createRealm();
  const capturedCalls = [];
  let ownerReads = 0;
  let causeReads = 0;
  accessorRealm.bindComponentAuthorDiagnostics(
    {
      get componentId() {
        ownerReads += 1;
        return ownerReads === 1 ? scope.componentId : "other.component";
      },
      instanceId: scope.instanceId,
    },
    async (...args) => capturedCalls.push(args),
  );
  await accessorRealm.recordYichenDiagnosticWithoutNotification({
    ...scope,
    code: "component.author_operation_failed",
    get causeCode() {
      causeReads += 1;
      return causeReads === 1
        ? "yichen.owned.failed"
        : "other.component.failed";
    },
  });
  assert.equal(ownerReads, 1);
  assert.equal(causeReads, 1);
  assert.deepEqual(capturedCalls, [["yichen.owned.failed"]]);
});

test("the eleven original codes and nine fixed pairs send only a bounded captured-component cause", async () => {
  const realm = await createRealm();
  const calls = [];
  realm.bindComponentAuthorDiagnostics(scope, async (...args) =>
    calls.push(args),
  );
  const codes = [
    "component.author_operation_failed",
    "component.status_read_failed",
    "component.status_publish_failed",
    "component.content_read_failed",
    "component.content_publish_failed",
    "component.command_pull_failed",
    "component.command_ack_failed",
    "component.handoff_failed",
    "component.handoff_timeout",
    "component.resource_capacity_exceeded",
    "component.resource_dispose_failed",
  ];
  const pairs = [
    ["component.handoff_failed", "component.handoff_registration_failed"],
    [
      "component.content_read_failed",
      "component.content_patch_subscription_failed",
    ],
    [
      "component.command_pull_failed",
      "component.command_hint_subscription_failed",
    ],
    [
      "component.resource_capacity_exceeded",
      "component.resource_holder_capacity_reached",
    ],
    [
      "component.resource_capacity_exceeded",
      "component.resource_global_capacity_reached",
    ],
    [
      "component.resource_capacity_exceeded",
      "component.resource_instance_capacity_reached",
    ],
    [
      "component.resource_dispose_failed",
      "component.resource_dispose_rejected",
    ],
    ["component.resource_dispose_failed", "component.resource_dispose_threw"],
    ["component.resource_dispose_failed", "component.resource_dispose_timeout"],
  ];
  for (const code of codes) {
    await realm.recordYichenDiagnosticWithoutNotification(
      input(code, { traceId: "AB".repeat(16) }),
    );
  }
  for (const [code, causeCode] of pairs) {
    await realm.recordYichenDiagnosticWithoutNotification(
      input(code, { causeCode }),
    );
  }
  const authorCause =
    `${scope.componentId}.` + "a".repeat(128 - scope.componentId.length - 1);
  await realm.recordYichenDiagnosticWithoutNotification(
    input("component.author_operation_failed", { causeCode: authorCause }),
  );
  assert.deepEqual(calls, [
    ...codes.map((code) => [
      `${scope.componentId}.${code.slice("component.".length)}`,
    ]),
    ...pairs.map(([, causeCode]) => [
      `${scope.componentId}.${causeCode.slice("component.".length)}`,
    ]),
    [authorCause],
  ]);
  assert.equal(calls.length, 21);
  assert.ok(calls.every(([cause]) => cause.length <= 128));
  assert.equal(realm.captureNotificationHistory().length, 0);
});

test("unknown code, wrong pair or scope and malformed or over-bound data dispatch nothing", async () => {
  const realm = await createRealm();
  const calls = [];
  realm.bindComponentAuthorDiagnostics(scope, async (...args) =>
    calls.push(args),
  );
  const invalid = [
    null,
    input("component.status_read_failed", { componentId: "other.component" }),
    input("component.status_read_failed", { instanceId: "other-instance" }),
    input("component.discovery_failed"),
    input("unknown.code"),
    input("component.status_read_failed", {
      causeCode: "component.resource_dispose_threw",
    }),
    input("component.resource_capacity_exceeded", {
      causeCode: "component.resource_dispose_threw",
    }),
    input("component.handoff_failed", {
      causeCode: "component.handoff_timeout",
    }),
    input("component.resource_dispose_failed", {
      causeCode: "yichen.owned.resource_dispose_threw",
    }),
    input("component.author_operation_failed", {
      causeCode: "other.component.failed",
    }),
    input("component.author_operation_failed", {
      causeCode: "yichen.owned_other.failed",
    }),
    input("component.author_operation_failed", {
      causeCode: "yichen.owned..failed",
    }),
    input("component.author_operation_failed", {
      causeCode: "yichen.owned.path/secret",
    }),
    input("component.author_operation_failed", {
      causeCode: "yichen.owned.failed\nsecret",
    }),
    input("component.author_operation_failed", {
      causeCode: `yichen.owned.${"a".repeat(128)}`,
    }),
    input("component.author_operation_failed", { causeCode: null }),
    input("component.status_read_failed", { traceId: "../../secret" }),
    input("component.status_read_failed", { traceId: "a".repeat(33) }),
    input("component.status_read_failed", { traceId: null }),
  ];
  for (const value of invalid) {
    await assert.rejects(
      realm.recordYichenDiagnostic(value),
      /component.author_diagnostic_/,
    );
    await assert.rejects(
      realm.recordYichenDiagnosticWithoutNotification(value),
      /component.author_diagnostic_/,
    );
    assert.throws(
      () => realm.notifyYichenDiagnostic(value),
      /component.author_diagnostic_/,
    );
  }
  assert.equal(calls.length, 0);
  assert.equal(realm.captureNotificationHistory().length, 0);

  const longRealm = await createRealm();
  const longScope = { ...scope, componentId: "a." + "b".repeat(126) };
  longRealm.bindComponentAuthorDiagnostics(longScope, async (...args) =>
    calls.push(args),
  );
  await assert.rejects(
    longRealm.recordYichenDiagnosticWithoutNotification({
      ...longScope,
      code: "component.status_read_failed",
    }),
    /cause_invalid/,
  );
  assert.equal(calls.length, 0);
});

test("notifications remain child-local and non-notifying records stay silent on success or failure", async () => {
  const realm = await createRealm();
  const calls = [];
  let failure;
  realm.bindComponentAuthorDiagnostics(scope, async (...args) => {
    calls.push(args);
    if (failure !== undefined) throw failure;
  });
  const read = input("component.status_read_failed", {
    traceId: "AB".repeat(16),
  });
  await realm.recordYichenDiagnosticWithoutNotification(read);
  assert.equal(realm.captureNotificationHistory().length, 0);
  realm.notifyYichenDiagnostic(read);
  assert.equal(calls.length, 1);
  await realm.recordYichenDiagnostic({ ...read, traceId: "ab".repeat(16) });
  let notifications = realm.captureNotificationHistory();
  assert.equal(notifications.length, 1);
  assert.equal(notifications[0].source, "组件系统");
  assert.equal(notifications[0].message, "组件状态读取失败，请稍后重试。");
  assert.equal(notifications[0].level, "error");
  assert.equal(notifications[0].durationMs, 4_000);
  await realm.recordYichenDiagnostic(
    input("component.resource_capacity_exceeded", { traceId: "cc".repeat(16) }),
  );
  notifications = realm.captureNotificationHistory();
  assert.equal(notifications.length, 2);
  assert.equal(notifications[0].level, "warning");

  failure = new Error("secret I:\\private token=secret");
  await realm.recordYichenDiagnosticWithoutNotification(
    input("component.content_read_failed", { traceId: "dd".repeat(16) }),
  );
  assert.equal(realm.captureNotificationHistory().length, 2);
  await realm.recordYichenDiagnostic(
    input("component.content_read_failed", { traceId: "dd".repeat(16) }),
  );
  await realm.recordYichenDiagnostic(
    input("component.content_publish_failed", { traceId: "ee".repeat(16) }),
  );
  notifications = realm.captureNotificationHistory();
  assert.equal(notifications.length, 3);
  assert.equal(notifications[0].source, "易辰诊断");
  assert.equal(notifications[0].level, "warning");
  failure = "identity.authentication_required";
  await realm.recordYichenDiagnostic(
    input("component.handoff_failed", { traceId: "ff".repeat(16) }),
  );
  failure = { code: "identity.authentication_required" };
  await realm.recordYichenDiagnostic(
    input("component.handoff_timeout", { traceId: "11".repeat(16) }),
  );
  assert.equal(realm.captureNotificationHistory().length, 3);
  failure = undefined;
  await realm.recordYichenDiagnostic(
    input("component.content_publish_failed", {
      traceId: "ee".repeat(16),
      message: "secret",
    }),
  );
  notifications = realm.captureNotificationHistory();
  assert.equal(notifications.length, 4);
  assert.equal(notifications[0].message, "组件内容保存失败，请重试当前操作。");
  assert.doesNotMatch(
    JSON.stringify(notifications),
    /secret|I:\\private|token=/,
  );
  assert.ok(
    calls.every((args) => args.length === 1 && typeof args[0] === "string"),
  );
});

test("realm-local notification deduplication retains the original cooldowns and bounded 128-key retention", async (context) => {
  const realm = await createRealm();
  let now = 1_000;
  let failure;
  context.mock.method(Date, "now", () => now);
  realm.bindComponentAuthorDiagnostics(scope, async () => {
    if (failure !== undefined) throw failure;
  });
  const read = input("component.status_read_failed");
  realm.notifyYichenDiagnostic(read);
  now += 29_999;
  realm.notifyYichenDiagnostic(read);
  assert.equal(realm.captureNotificationHistory().length, 1);
  now += 1;
  realm.notifyYichenDiagnostic(read);
  assert.equal(realm.captureNotificationHistory().length, 2);

  failure = new Error("synthetic writer failure");
  await realm.recordYichenDiagnostic(input("component.content_read_failed"));
  now += 299_999;
  await realm.recordYichenDiagnostic(input("component.content_read_failed"));
  assert.equal(realm.captureNotificationHistory().length, 3);
  now += 1;
  await realm.recordYichenDiagnostic(input("component.content_read_failed"));
  assert.equal(realm.captureNotificationHistory().length, 4);

  failure = undefined;
  const before = realm.captureNotificationHistory().length;
  for (let index = 0; index < 129; index += 1) {
    realm.notifyYichenDiagnostic(
      input("component.status_read_failed", {
        traceId: index.toString(16).padStart(32, "0"),
      }),
    );
  }
  assert.equal(realm.captureNotificationHistory().length, before + 129);
  realm.notifyYichenDiagnostic(
    input("component.status_read_failed", { traceId: "0".repeat(32) }),
  );
  assert.equal(realm.captureNotificationHistory().length, before + 130);
});
