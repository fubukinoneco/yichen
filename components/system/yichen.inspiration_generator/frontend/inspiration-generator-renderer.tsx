import { useEffect, useRef, useState } from "react";
import type {
  ComponentAuthorRendererProps,
  ComponentInstanceResourceLease,
} from "../../../../apps/yichen-desktop-ui/src/components/component-authoring-api.js";
import { ComponentWorkbenchRecoveryView } from "../../../../apps/yichen-desktop-ui/src/components/component-standard-tools/llm-workbench-recovery.js";
import { createComponentHostPorts } from "./component-runtime-adapter.js";
import { InspirationGeneratorController } from "./controller.js";
import { InspirationGeneratorView } from "./inspiration-generator-view.js";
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
): ComponentInstanceResourceLease<InspirationInstanceService> {
  const acquire =
    runtime.acquireInstanceService ?? runtime.acquireInstanceResource;
  return acquire("yichen.inspiration_generator.service.v1", () => {
    const host = createComponentHostPorts(runtime);
    const stateStore = new InspirationInstanceStateStore(
      runtime,
      host,
      DEFAULT_INSPIRATION_TEMPLATE,
    );
    const controller = new InspirationGeneratorController({
      template: DEFAULT_INSPIRATION_TEMPLATE,
      workbench: host.workbench,
      createRequestId: host.createRequestId,
      wait: host.wait,
      onDeliveryWarning: (message) => host.notify(message, "warning"),
      onChange: (snapshot) => stateStore.updateControllerSnapshot(snapshot),
    });
    stateStore.attachController(controller);
    const initialize = createInitializationSingleflight(() =>
      stateStore.initialize(),
    );
    return {
      value: Object.freeze({
        host,
        controller,
        stateStore,
        initialize,
      }),
      dispose: () => stateStore.dispose(),
      releasePolicy: "deferred",
    };
  });
}

export function InspirationGeneratorRenderer({
  runtime,
}: ComponentAuthorRendererProps) {
  const leaseRef =
    useRef<ComponentInstanceResourceLease<InspirationInstanceService> | null>(
      null,
    );
  if (!leaseRef.current) leaseRef.current = acquireService(runtime);
  useEffect(() => () => leaseRef.current?.release(), []);
  const service = leaseRef.current.value;
  const [phase, setPhase] = useState<"loading" | "ready" | "failed">("loading");
  useEffect(() => {
    let active = true;
    void service.initialize().then(
      () => {
        if (active) setPhase("ready");
      },
      () => {
        if (active) setPhase("failed");
      },
    );
    return () => {
      active = false;
    };
  }, [service]);
  if (phase !== "ready") {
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
      taskRecovery={<ComponentWorkbenchRecoveryView runtime={runtime} />}
    />
  );
}
