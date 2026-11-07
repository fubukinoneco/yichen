import assert from "node:assert/strict";
import test from "node:test";
import { InspirationGeneratorController } from "../../../components/system/yichen.inspiration_generator/frontend/controller.js";
import type {
  ComponentHostPorts,
  WorkbenchTaskPort,
  WorkbenchTaskRequest,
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
    exporter: {
      async createXlsx() {
        return new Uint8Array();
      },
      async saveAs() {
        return { status: "cancelled" };
      },
    },
    createRequestId() {
      requestId += 1;
      return `request_${requestId}`;
    },
    async selectPromptImages() {
      return [];
    },
    async wait() {},
    notify() {},
  };
}

class PendingWorkbench implements WorkbenchTaskPort {
  readonly requests = new Map<string, WorkbenchTaskRequest>();
  readonly pollCalls: string[] = [];
  readonly cancelledExecutionRefs: string[] = [];
  private cancelled = false;
  private releasePoll: () => void = () => undefined;
  private readonly pollRelease = new Promise<void>((resolve) => {
    this.releasePoll = resolve;
  });

  finishRead(): void {
    this.releasePoll();
  }

  async taskSubmit(request: WorkbenchTaskRequest) {
    const executionRef = `task:${"1".padStart(64, "0")}`;
    this.requests.set(executionRef, request);
    return {
      schema_version: "2.0" as const,
      operation: "llm.task.submit.result" as const,
      caller_idempotency_key: request.caller_idempotency_key,
      task_port_ref: "port:component",
      disposition: "admitted" as const,
      admitted: true,
      retryable: false,
      retry_after_unix_ms: null,
      execution_ref: executionRef,
      lifecycle_state: "queued" as const,
      display: {
        display_locale: "zh-CN",
        display_name: "智能体",
        display_title: "灵感生成",
      },
      error: null,
    };
  }

  async taskGet(task: { execution_ref: string }) {
    this.pollCalls.push(task.execution_ref);
    await this.pollRelease;
    const request = this.requests.get(task.execution_ref);
    assert.ok(request);
    return {
      schema_version: "2.0" as const,
      operation: "llm.task.get.result" as const,
      execution_ref: task.execution_ref,
      disposition: this.cancelled ? ("final" as const) : ("active" as const),
      task: {
        execution_ref: task.execution_ref,
        task_port_ref: "port:component",
        lifecycle_state: this.cancelled
          ? ("terminal" as const)
          : ("active" as const),
        phase: this.cancelled ? null : ("executing" as const),
        terminal_disposition: this.cancelled ? ("cancelled" as const) : null,
        display: {
          display_locale: "zh-CN",
          display_name: "智能体",
          display_title: "灵感生成",
        },
        created_at_unix_ms: 1,
        updated_at_unix_ms: 2,
        finalized_at_unix_ms: this.cancelled ? 2 : null,
      },
      error: null,
    };
  }

  async taskCancel(task: {
    caller_idempotency_key: string;
    execution_ref: string;
    reason: string;
  }) {
    this.cancelledExecutionRefs.push(task.execution_ref);
    this.cancelled = true;
    this.releasePoll();
    return {
      schema_version: "2.0" as const,
      operation: "llm.task.cancel.result" as const,
      caller_idempotency_key: task.caller_idempotency_key,
      execution_ref: task.execution_ref,
      disposition: "cancelling" as const,
      lifecycle_state: "cancelling" as const,
      error: null,
    };
  }

  async terminalReportPull() {
    const executionRef = [...this.requests.keys()][0];
    assert.ok(executionRef);
    return {
      schema_version: "2.0" as const,
      operation: "llm.task.terminal-report.pull.result" as const,
      reports: [
        {
          schema_version: "terminal-report.v1" as const,
          report_ref: `terminal-report:${"2".padStart(64, "0")}`,
          execution_ref: executionRef,
          external_task_ref: null,
          task_port_ref: "port:component",
          result_summary: "任务已取消",
          terminal_disposition: "cancelled" as const,
          finalized_at_unix_ms: 2,
          acceptance_coverage_verified: false,
          required_evidence_committed: false,
          structured_self_review_committed: false,
          artifacts: [],
          artifact_count: 0,
          artifacts_truncated: false,
          errors: [],
          error_count: 0,
          errors_truncated: false,
          final_record_sha256: "a".repeat(64),
          report_sha256: "b".repeat(64),
        },
      ],
    };
  }

  async terminalReportAck(input: {
    caller_idempotency_key: string;
    report_ref: string;
    disposition: "accepted" | "dropped";
    reason?: string | null;
  }) {
    return {
      schema_version: "2.0" as const,
      operation: "llm.task.terminal-report.ack.result" as const,
      caller_idempotency_key: input.caller_idempotency_key,
      report_ref: input.report_ref,
      disposition: input.disposition,
      acknowledged: true,
      acknowledged_at_unix_ms: 3,
      error: null,
    };
  }
}

function createRuntime(events: string[]) {
  let contentRevision = 0;
  let runtimeRevision = 0;
  let handoff:
    | ((context: ComponentProjectionHandoffContext) => void | Promise<void>)
    | null = null;
  const runtime = {
    componentId: "yichen.inspiration_generator",
    instanceId: "instance_handoff",
    async reportDiagnostic() {},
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
      return { instance: { revision: runtimeRevision }, status: null };
    },
    async publishStatus() {
      events.push("status");
      runtimeRevision += 1;
      return { instance: { revision: runtimeRevision }, status: null };
    },
    async getContent() {
      return { snapshot: null, pending_patches: [] };
    },
    async publishContent() {
      events.push("content");
      contentRevision += 1;
      return {
        snapshot: {
          contract_version: 1,
          component_id: "yichen.inspiration_generator",
          instance_id: "instance_handoff",
          revision: contentRevision,
          document: {
            title: "handoff",
            format_id:
              "application/vnd.yichen.inspiration-session+json;version=1",
            text: "{}",
            rich_document: null,
          },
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
    get handoff() {
      return handoff;
    },
  };
}

test("ordinary handoff keeps the service, while instance destruction only detaches before status flush", async () => {
  const events: string[] = [];
  const workbench = createWorkbench();
  const host = createHost(workbench);
  const fakeRuntime = createRuntime(events);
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
  assert.ok(fakeRuntime.handoff);

  let stopCount = 0;
  let detachCount = 0;
  controller.stop = async () => {
    stopCount += 1;
  };
  controller.detach = () => {
    detachCount += 1;
    events.push("detach");
  };

  const firstView = store.getViewState();
  firstView.draft.name = "continue transfer";
  store.updateViewState(firstView);
  events.length = 0;
  await fakeRuntime.handoff?.({
    executionDisposition: "continue",
    resourceDisposition: "transfer",
    reason: "style_change",
  });
  assert.equal(stopCount, 0);
  assert.equal(detachCount, 0);
  assert.deepEqual(events, ["status"]);

  const secondView = store.getViewState();
  secondView.draft.name = "suspend release";
  store.updateViewState(secondView);
  events.length = 0;
  await fakeRuntime.handoff?.({
    executionDisposition: "suspend",
    resourceDisposition: "release",
    reason: "instance_destroy",
  });
  assert.deepEqual(events, ["detach", "status"]);
  assert.equal(stopCount, 0);
  assert.equal(detachCount, 1);

  await store.dispose();
  assert.equal(fakeRuntime.handoff, null);
  assert.equal(stopCount, 0);
});

for (const close of ["instance_destroy", "dispose"] as const) {
  test(`projection close retains the service, while ${close} detaches accepted work without cancelling`, async () => {
    const events: string[] = [];
    const workbench = new PendingWorkbench();
    const host = createHost(workbench);
    const fakeRuntime = createRuntime(events);
    const store = new InspirationInstanceStateStore(
      fakeRuntime.runtime,
      host,
      BUILT_IN_TEMPLATE,
    );
    const controller = new InspirationGeneratorController({
      template: BUILT_IN_TEMPLATE,
      workbench,
      createRequestId: host.createRequestId,
      wait: host.wait,
      onChange: (snapshot) => store.updateControllerSnapshot(snapshot),
    });
    store.attachController(controller);
    await store.initialize();
    assert.ok(fakeRuntime.handoff);

    const generation = controller.generate(1);
    for (
      let pass = 0;
      pass < 50 && workbench.pollCalls.length === 0;
      pass += 1
    ) {
      await Promise.resolve();
    }
    assert.equal(workbench.pollCalls.length, 1);

    await fakeRuntime.handoff?.({
      executionDisposition: "suspend",
      resourceDisposition: "retain_instance",
      reason: "projection_close",
    });
    assert.deepEqual(workbench.cancelledExecutionRefs, []);
    assert.equal(controller.getSnapshot().session?.phase, "generating");

    if (close === "instance_destroy") {
      await fakeRuntime.handoff?.({
        executionDisposition: "suspend",
        resourceDisposition: "release",
        reason: "instance_destroy",
      });
    }
    await store.dispose();
    assert.equal(fakeRuntime.handoff, null);
    assert.deepEqual(workbench.cancelledExecutionRefs, []);
    assert.equal(controller.getSnapshot().session?.phase, "generating");
    assert.equal(workbench.requests.size, 1);

    workbench.finishRead();
    await generation;
    assert.deepEqual(workbench.cancelledExecutionRefs, []);
    assert.equal(workbench.pollCalls.length, 1);
  });
}
