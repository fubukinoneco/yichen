import { useEffect, useState } from "react";
import type {
  ComponentAuthorRendererProps,
  ComponentInstanceResourceLease,
} from "../../../../apps/yichen-desktop-ui/src/components/component-authoring-api.js";
import { createComponentHostPorts } from "./component-runtime-adapter.js";
import { InspirationGeneratorController } from "./controller.js";
import { DurableInspirationSession, type SharedInspirationDraft } from "./durable-session.js";
import { InspirationGeneratorView } from "./inspiration-generator-view.js";
import type { ComponentSnapshot } from "./model.js";
import { InspirationInstanceStateStore } from "./instance-state-store.js";
import { DEFAULT_INSPIRATION_TEMPLATE } from "./template-model.js";

type InspirationInstanceService = Readonly<{
  host: ReturnType<typeof createComponentHostPorts>;
  controller: InspirationGeneratorController;
  stateStore: InspirationInstanceStateStore;
  initialize(): Promise<void>;
}>;

export function createInitializationSingleflight(
  initialize: () => Promise<void>,
): () => Promise<void> {
  let initialization: Promise<void> | null = null;
  return () => {
    if (initialization === null) {
      const attempt = initialize();
      initialization = attempt.catch((error) => {
        initialization = null;
        throw error;
      });
    }
    return initialization;
  };
}

function acquireService(
  runtime: ComponentAuthorRendererProps["runtime"],
  inspirationSession: NonNullable<ComponentAuthorRendererProps["inspirationSession"]>,
): ComponentInstanceResourceLease<InspirationInstanceService> {
  const acquire =
    runtime.acquireInstanceService ?? runtime.acquireInstanceResource;
  return acquire("yichen.inspiration_generator.service.v1", () => {
    const host = createComponentHostPorts(runtime);
    const durable = new DurableInspirationSession(host.workbench, inspirationSession<SharedInspirationDraft, ComponentSnapshot>());
    let running: Promise<void> | null = null;
    let executor: ComponentInstanceResourceLease<InspirationInstanceService> | null = null;
    const run = (operation: () => Promise<void>, projectionAdmission?: () => Promise<string>): Promise<void> => {
      if (running !== null) return Promise.reject(new Error("本实例正在接收任务结果。"));
      executor = acquireService(runtime, inspirationSession);
      durable.setProjectionAdmission(projectionAdmission);
      const work = Promise.resolve().then(operation).finally(async () => {
        try {
          await durable.settleLocalOperation(controller, host.wait);
          await durable.saveSettled(controller.getSnapshot());
        } catch {
          host.notify("原任务结果尚未确认。可刷新原任务状态。", "warning");
        } finally {
          running = null;
          durable.setProjectionAdmission(undefined);
          const retained = executor;
          executor = null;
          retained?.release();
        }
      });
      running = work;
      return work;
    };
    const refreshOriginal = () => running ?? run(async () => {});
    const stateStore = new InspirationInstanceStateStore(runtime, host, DEFAULT_INSPIRATION_TEMPLATE, durable, run, refreshOriginal);
    const controller = new InspirationGeneratorController({
      template: DEFAULT_INSPIRATION_TEMPLATE,
      workbench: durable.workbench,
      createRequestId: host.createRequestId,
      wait: host.wait,
      onDeliveryWarning: (message) => host.notify(message, "warning"),
      onChange: (snapshot) => stateStore.updateControllerSnapshot(snapshot),
      durable: { beforeSubmit: durable.prepare, beforeAck: durable.consume, cancelOriginal: () => durable.cancelOriginalTask() },
    });
    stateStore.attachController(controller);
    const initialize = createInitializationSingleflight(async () => {
      await stateStore.initialize();
      const current = durable.snapshot();
      if (current.pending || current.last_ack?.confirmed === false) {
        void refreshOriginal().catch(() => undefined);
      }
    });
    return {
      value: Object.freeze({
        host,
        controller,
        stateStore,
        initialize,
      }),
      dispose: async () => {
        try {
          await stateStore.dispose();
        } finally {
          await durable.release().catch(() => undefined);
        }
      },
      releasePolicy: "deferred",
    };
  });
}

export function InspirationGeneratorRenderer({
  runtime,
  auxiliaryProjection,
  inspirationSession,
}: ComponentAuthorRendererProps) {
  const [service, setService] = useState<InspirationInstanceService | null>(null);
  const [phase, setPhase] = useState<"loading" | "ready" | "failed">("loading");
  useEffect(() => {
    let active = true;
    setPhase("loading");
    let lease: ComponentInstanceResourceLease<InspirationInstanceService> | null = null;
    void Promise.resolve().then(() => {
      if (!active) return;
      if (!inspirationSession) throw new Error("inspiration_session_unavailable");
      lease = acquireService(runtime, inspirationSession);
      setService(lease.value);
      return lease.value.initialize();
    }).then(
      () => {
        if (active) setPhase("ready");
      },
      () => {
        if (active) setPhase("failed");
      },
    );
    return () => {
      active = false;
      lease?.release();
    };
  }, [runtime, inspirationSession]);
  if (phase !== "ready" || service === null) {
    return (
      <div className="ig-shell">
        <main className="ig-main">
          <div
            className="ig-empty-state"
            role={phase === "failed" ? "alert" : "status"}
          >
            <h1>
              {phase === "failed" ? "组件实例初始化失败" : "正在初始化灵感组件"}
            </h1>
            <p>{phase === "failed" ? "请关闭后重新打开组件。" : ""}</p>
          </div>
        </main>
      </div>
    );
  }
  return (
    <InspirationGeneratorView
      host={service.host}
      controller={service.controller}
      statePort={service.stateStore}
      requireProjectionCurrent={auxiliaryProjection?.requireCurrent}
    />
  );
}
