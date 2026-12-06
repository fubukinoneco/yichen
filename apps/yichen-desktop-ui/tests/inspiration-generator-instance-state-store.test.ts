import assert from "node:assert/strict";
import test from "node:test";
import { InspirationGeneratorController } from "../../../components/system/yichen.inspiration_generator/frontend/controller.js";
import type {
  ComponentHostPorts,
  WorkbenchTaskPort,
} from "../../../components/system/yichen.inspiration_generator/frontend/host-ports.js";
import { InspirationInstanceStateStore } from "../../../components/system/yichen.inspiration_generator/frontend/instance-state-store.js";
import { BUILT_IN_TEMPLATES } from "../../../components/system/yichen.inspiration_generator/frontend/template-model.js";
import type {
  ComponentAuthorRuntimePort,
  ComponentProjectionHandoffContext,
} from "../src/components/component-authoring-api.js";

const BUILT_IN_TEMPLATE = BUILT_IN_TEMPLATES[0];
if (!BUILT_IN_TEMPLATE)
  throw new Error("inspiration generator built-in template missing");

function createWorkbench(): WorkbenchTaskPort {
  return {
    async taskSubmit() {
      throw new Error("unused");
    },
    async taskGet() {
      throw new Error("unused");
    },
    async taskCancel() {
      throw new Error("unused");
    },
    async terminalReportPull() {
      throw new Error("unused");
    },
    async terminalReportAck() {
      throw new Error("unused");
    },
  };
}

function createHost(workbench: WorkbenchTaskPort): ComponentHostPorts {
  let requestId = 0;
  return {
    workbench,
    ImagePreview() {
      return null;
    },
    createRequestId() {
      requestId += 1;
      return `request_${requestId}`;
    },
    exporter: {
      async createXlsx() {
        return new Uint8Array();
      },
      async saveAs() {
        return { status: "cancelled" };
      },
    },
    async selectPromptImages() {
      return [];
    },
    async wait() {},
    notify() {},
  };
}

function codedError(code: string): Error {
  return Object.assign(new Error(code), { code });
}

function createRuntime(
  initialDocument: {
    revision: number;
    document: Record<string, unknown>;
  } | null = null,
) {
  let contentRevision = initialDocument?.revision ?? 0;
  let runtimeRevision = 0;
  let document = initialDocument?.document ?? null;
  let status: Record<string, unknown> | null = null;
  let handoff:
    | ((context: ComponentProjectionHandoffContext) => void | Promise<void>)
    | null = null;
  let contentPublishFailuresRemaining = 0;
  let contentPublishAttempts = 0;
  let contentReadAttempts = 0;
  let statusPublishAttempts = 0;
  let statusReadAttempts = 0;
  let statusPublishError: Error | null = null;
  const diagnostics: string[] = [];
  const runtime = {
    componentId: "yichen.inspiration_generator",
    instanceId: "instance_1",
    async reportDiagnostic(cause: string) {
      diagnostics.push(cause);
    },
    async writeFile() {},
    registerProjectionHandoff(
      handler: (
        context: ComponentProjectionHandoffContext,
      ) => void | Promise<void>,
    ) {
      handoff = handler;
      return () => {
        handoff = null;
      };
    },
    acquireInstanceResource() {
      throw new Error("unused");
    },
    async getStatus() {
      statusReadAttempts += 1;
      return { instance: { revision: runtimeRevision }, status };
    },
    async publishStatus(expected: number, next: Record<string, unknown>) {
      statusPublishAttempts += 1;
      if (statusPublishError !== null) throw statusPublishError;
      assert.equal(expected, runtimeRevision);
      runtimeRevision += 1;
      status = { ...next, revision: runtimeRevision };
      return { instance: { revision: runtimeRevision }, status };
    },
    async getContent() {
      contentReadAttempts += 1;
      return {
        snapshot: document
          ? {
              contract_version: 1,
              component_id: "yichen.inspiration_generator",
              instance_id: "instance_1",
              revision: contentRevision,
              document,
            }
          : null,
        pending_patches: [],
      };
    },
    async publishContent(expected: number, next: Record<string, unknown>) {
      contentPublishAttempts += 1;
      if (contentPublishFailuresRemaining > 0) {
        contentPublishFailuresRemaining -= 1;
        contentRevision += 1;
        document = { ...next, title: "并发写入" };
        throw codedError("component.content_revision_conflict");
      }
      assert.equal(expected, contentRevision);
      contentRevision += 1;
      document = next;
      return {
        snapshot: {
          contract_version: 1,
          component_id: "yichen.inspiration_generator",
          instance_id: "instance_1",
          revision: contentRevision,
          document,
        },
        pending_patches: [],
      };
    },
    async rejectContentPatch() {
      throw new Error("unused");
    },
    async subscribeContentPatches() {
      return () => undefined;
    },
    async pullCommands() {
      return { commands: [] };
    },
    async acknowledgeCommand() {
      throw new Error("unused");
    },
    async subscribeCommandHints() {
      return () => undefined;
    },
  } as unknown as ComponentAuthorRuntimePort;
  return {
    runtime,
    get document() {
      return document;
    },
    get status() {
      return status;
    },
    get handoff() {
      return handoff;
    },
    get contentPublishAttempts() {
      return contentPublishAttempts;
    },
    get contentReadAttempts() {
      return contentReadAttempts;
    },
    get statusPublishAttempts() {
      return statusPublishAttempts;
    },
    get statusReadAttempts() {
      return statusReadAttempts;
    },
    get diagnostics() {
      return diagnostics;
    },
    failNextPublish(count = 1) {
      contentPublishFailuresRemaining = count;
    },
    failStatusWith(error: Error | null) {
      statusPublishError = error;
    },
  };
}

test("initialization publishes one bounded status and never reads or writes content", async () => {
  const workbench = createWorkbench();
  const host = createHost(workbench);
  const fakeRuntime = createRuntime();
  const store = new InspirationInstanceStateStore(
    fakeRuntime.runtime,
    host,
    BUILT_IN_TEMPLATE,
  );
  const controller = new InspirationGeneratorController({
    template: BUILT_IN_TEMPLATE,
    workbench,
    createRequestId: host.createRequestId,
    onChange: (snapshot) => store.updateControllerSnapshot(snapshot),
  });
  store.attachController(controller);

  await store.initialize();
  await store.flush();

  assert.equal(fakeRuntime.contentReadAttempts, 0);
  assert.equal(fakeRuntime.contentPublishAttempts, 0);
  assert.equal(fakeRuntime.statusPublishAttempts, 1);
  const safeFields =
    (
      fakeRuntime.status as {
        safe_fields?: Array<{
          key: string;
          value: { type: string; value: unknown };
        }>;
      } | null
    )?.safe_fields ?? [];
  assert.equal(
    safeFields.find((field) => field.key.endsWith(".active_round_id"))?.value
      .value,
    "none",
  );
  assert.equal(
    safeFields.find((field) => field.key.endsWith(".delivery_execution_ref"))
      ?.value.value,
    "none",
  );
  assert.equal(
    safeFields.find((field) =>
      field.key.endsWith(".delivery_validation_outcome"),
    )?.value.value,
    "not_started",
  );
  assert.equal(
    safeFields.find((field) => field.key.endsWith(".delivery_ack_committed"))
      ?.value.value,
    false,
  );
  assert.equal(
    safeFields
      .filter((field) => field.value.type === "string")
      .every(
        (field) =>
          typeof field.value.value === "string" && field.value.value.length > 0,
      ),
    true,
  );
  await store.dispose();
});

test("non-revision publication failures are attempted once per projection", async () => {
  const workbench = createWorkbench();
  const host = createHost(workbench);
  const fakeRuntime = createRuntime();
  fakeRuntime.failStatusWith(
    codedError("component.instance_status_schema_mismatch"),
  );
  const store = new InspirationInstanceStateStore(
    fakeRuntime.runtime,
    host,
    BUILT_IN_TEMPLATE,
  );
  const controller = new InspirationGeneratorController({
    template: BUILT_IN_TEMPLATE,
    workbench,
    createRequestId: host.createRequestId,
    onChange: (snapshot) => store.updateControllerSnapshot(snapshot),
  });
  store.attachController(controller);

  await store.initialize();
  await store.flush();
  await store.flush();

  assert.equal(fakeRuntime.contentReadAttempts, 0);
  assert.equal(fakeRuntime.contentPublishAttempts, 0);
  assert.equal(fakeRuntime.statusPublishAttempts, 1);
  assert.deepEqual(fakeRuntime.diagnostics, [
    "yichen.inspiration_generator.status_publish_failed",
  ]);
  fakeRuntime.failStatusWith(null);
  await store.dispose();
});

test("instance state tracks dirty in memory while publishing status only", async () => {
  const workbench = createWorkbench();
  const host = createHost(workbench);
  const firstRuntime = createRuntime();
  const firstStore = new InspirationInstanceStateStore(
    firstRuntime.runtime,
    host,
    BUILT_IN_TEMPLATE,
  );
  const firstController = new InspirationGeneratorController({
    template: BUILT_IN_TEMPLATE,
    workbench,
    createRequestId: host.createRequestId,
    onChange: (snapshot) => firstStore.updateControllerSnapshot(snapshot),
  });
  firstStore.attachController(firstController);
  await firstStore.initialize();

  const view = firstStore.getViewState();
  view.draft.name = "恢复测试模板";
  firstStore.updateViewState(view);
  const dirtyRevision = firstStore.getContentRevision();
  await firstStore.flush();
  assert.equal(
    (firstRuntime.status as { dirty?: boolean } | null)?.dirty,
    true,
  );
  assert.equal(firstRuntime.contentReadAttempts, 0);
  assert.equal(firstRuntime.contentPublishAttempts, 0);
  assert.equal(firstRuntime.document, null);
  assert.equal(
    (
      firstRuntime.status as { safe_fields?: Array<{ key: string }> } | null
    )?.safe_fields?.some((field) => field.key.endsWith(".template_name")),
    false,
  );

  firstStore.markExported(dirtyRevision);
  await firstStore.flush();
  assert.equal(
    (firstRuntime.status as { dirty?: boolean } | null)?.dirty,
    false,
  );
  await firstStore.dispose();
});

test("initialization starts empty even when the runtime has an old content document", async () => {
  const workbench = createWorkbench();
  const host = createHost(workbench);
  const fakeRuntime = createRuntime({
    revision: 17,
    document: {
      title: "旧任务结果",
      format_id: "application/vnd.yichen.inspiration-session+json;version=1",
      text: JSON.stringify({ session: { generation_session_id: "old" } }),
      rich_document: null,
    },
  });
  const store = new InspirationInstanceStateStore(
    fakeRuntime.runtime,
    host,
    BUILT_IN_TEMPLATE,
  );
  const controller = new InspirationGeneratorController({
    template: BUILT_IN_TEMPLATE,
    workbench,
    createRequestId: host.createRequestId,
    onChange: (snapshot) => store.updateControllerSnapshot(snapshot),
  });
  store.attachController(controller);

  await store.initialize();
  assert.equal(store.getViewState().draft.name, BUILT_IN_TEMPLATE.name);
  assert.equal(controller.getSnapshot().session, null);
  assert.equal(fakeRuntime.contentReadAttempts, 0);
  assert.equal(fakeRuntime.contentPublishAttempts, 0);
  await store.dispose();
});

test("repeated initialization reuses the same service instead of resetting it again", async () => {
  const workbench = createWorkbench();
  const host = createHost(workbench);
  const fakeRuntime = createRuntime();
  const store = new InspirationInstanceStateStore(
    fakeRuntime.runtime,
    host,
    BUILT_IN_TEMPLATE,
  );
  const controller = new InspirationGeneratorController({
    template: BUILT_IN_TEMPLATE,
    workbench,
    createRequestId: host.createRequestId,
    onChange: (snapshot) => store.updateControllerSnapshot(snapshot),
  });
  let resetCalls = 0;
  test.mock.method(controller, "reset", () => {
    resetCalls += 1;
  });
  store.attachController(controller);

  await store.initialize();
  await store.initialize();

  assert.equal(resetCalls, 1);
  assert.equal(fakeRuntime.statusReadAttempts, 1);
  assert.equal(fakeRuntime.contentReadAttempts, 0);
  await store.dispose();
});

test("draft titles are bounded before content and status publication", async () => {
  const workbench = createWorkbench();
  const host = createHost(workbench);
  const fakeRuntime = createRuntime();
  const store = new InspirationInstanceStateStore(
    fakeRuntime.runtime,
    host,
    BUILT_IN_TEMPLATE,
  );
  const controller = new InspirationGeneratorController({
    template: BUILT_IN_TEMPLATE,
    workbench,
    createRequestId: host.createRequestId,
    onChange: (snapshot) => store.updateControllerSnapshot(snapshot),
  });
  store.attachController(controller);
  await store.initialize();

  const view = store.getViewState();
  view.draft.name = `\u0000${"长".repeat(200)}`;
  store.updateViewState(view);
  await store.flush();

  const statusTitle =
    (fakeRuntime.status as { title?: string } | null)?.title ?? "";
  assert.ok(statusTitle.length > 0 && statusTitle.length <= 120);
  assert.equal(statusTitle.includes("\u0000"), false);
  assert.equal(fakeRuntime.document, null);
  assert.equal(fakeRuntime.contentReadAttempts, 0);
  assert.equal(fakeRuntime.contentPublishAttempts, 0);
  await store.dispose();
});
