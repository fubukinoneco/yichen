import type {
  ResourceUseInstancePolicy as ContractResourceUseInstancePolicy,
  ResourceUsePhase as ContractResourceUsePhase,
  ResourceUseRoute as ContractResourceUseRoute,
  ResourceUseTarget as ContractResourceUseTarget,
  ResourceUseSnapshot,
  ResourceUseModuleOpenTicket,
  ResourceUseModuleOpenResult,
} from "../../../../../.tmp/yichen-contracts/index.js";
import { invokeDesktopCommand } from "../../platform/ipc-client.js";
import type { ComponentCatalogOpenResult } from "../component-catalog-model.js";
import { ResourceUseModuleReferenceLedger } from "./resource-use-module-references.js";
import { confirmResourceUseModuleOpen, desktopResourceUseRuntime, isResourceUseAcceptanceUnknown, sameModuleOpenResult,
  type ResourceUseModuleAcceptance, type ResourceUseRuntimePort } from "../../platform/resource-use.js";
export { desktopResourceUseRuntime, type ResourceUseRuntimePort } from "../../platform/resource-use.js";

export type ResourceUseTarget = ContractResourceUseTarget;
export type ResourceUseRoute = ContractResourceUseRoute;
export type ResourceUsePhase = ContractResourceUsePhase;
export type ResourceUseInstancePolicy = ContractResourceUseInstancePolicy;
export type ResourceUsePlan = ResourceUseSnapshot;
export type ResourceUseCommitResult = ResourceUseSnapshot;

export type ResourceUseModuleOpenPort = (
  ticket: ResourceUseModuleOpenTicket,
  target?: ResourceUseTarget,
  acceptance?: ResourceUseModuleAcceptance,
) => Promise<ResourceUseModuleOpenResult>;

const moduleReferences = new ResourceUseModuleReferenceLedger((request) => invokeDesktopCommand(
  "resource_manager_use_module_references_release",
  "resource.manager_use_module_references_release",
  request,
));
let moduleReferenceHandlerDisposer: (() => void) | undefined;

export function releaseResourceUseModuleReferences(references: readonly string[]): Promise<boolean> {
  return moduleReferences.release(references);
}

export const desktopResourceUseModuleOpen: ResourceUseModuleOpenPort = async (ticket, target, acceptance) => {
  if (ticket.module_id === "system.multimedia" && ticket.source.kind === "media") {
    if (target === undefined) return { status: "failed", error_code: "resource.use_target_required" };
    const { openMultimediaResourceTicket } = await import("../../platform/multimedia-runtime.js");
    return openMultimediaResourceTicket(ticket, target, acceptance);
  }
  if (ticket.module_id !== "system.notebook" || ticket.source.kind !== "original_file") {
    return { status: "failed", error_code: "resource.use_module_unavailable" };
  }
  const { openNotebookSource, addNotebookSourceReferenceReleaser } = await import("../../modules/notebook/host-ports.js");
  moduleReferenceHandlerDisposer ??= addNotebookSourceReferenceReleaser(releaseResourceUseModuleReferences);
  moduleReferences.accept(ticket);
  let opened: Awaited<ReturnType<typeof openNotebookSource>>;
  try {
    opened = await openNotebookSource({
      ...ticket.source,
      source_key: ticket.source_id,
      instancePolicy: ticket.instance_policy,
      ...(ticket.requested_instance_id === null ? {} : { instanceId: ticket.requested_instance_id }),
    });
  } catch (error) {
    moduleReferences.forget(ticket);
    throw error;
  }
  moduleReferences.opened(ticket, opened.sessionId);
  return {
    status: "opened",
    instance_id: opened.instanceId,
    session_id: opened.sessionId,
    capabilities: [...opened.capabilities],
    reference_ownership: opened.referenceOwnership === "unused" ? "unused" : "transferred",
  };
};

export type ResourceUseComponentOpenPort = (
  componentId: string,
  instanceId?: string | null,
  createNew?: boolean,
  viewportStyleId?: string | null,
  resourceUseId?: string | null,
) => Promise<ComponentCatalogOpenResult | Readonly<{ status: string }>>;

export type ResourceUseResult =
  | Readonly<{
      status: "opened";
      pipelineId: string;
      route: "component" | "module" | "browser";
      capabilities: readonly string[];
      componentCommandId: string | null;
      moduleInstanceId?: string;
      moduleSessionId?: string;
    }>
  | Readonly<{
      status: "unsupported";
      pipelineId: string;
      route: "unsupported";
      capabilities: readonly string[];
      componentCommandId: null;
    }>;

function targetKey(target: ResourceUseTarget): string {
  return target.kind === "local"
    ? `local:${target.resource_id}:${target.item_id ?? ""}`
    : `external:${target.module_id}:${target.module_resource_id}`;
}

export class ResourceUseCoordinator {
  private readonly inFlight = new Map<string, Promise<ResourceUseResult>>();

  constructor(
    private readonly runtime: ResourceUseRuntimePort,
    private readonly openComponent: ResourceUseComponentOpenPort | undefined,
    private readonly openModule: ResourceUseModuleOpenPort | undefined = desktopResourceUseModuleOpen,
  ) {}

  use(
    target: ResourceUseTarget,
    options: Readonly<{
      instancePolicy?: ResourceUseInstancePolicy;
      requestedInstanceId?: string | null;
      expectedModuleId?: string;
    }> = {},
  ): Promise<ResourceUseResult> {
    const instancePolicy = options.instancePolicy ?? "reuse_or_create";
    const requestedInstanceId = options.requestedInstanceId ?? null;
    const expectedModuleId = options.expectedModuleId ?? null;
    const key = `${targetKey(target)}:${instancePolicy}:${requestedInstanceId ?? ""}:${expectedModuleId ?? ""}`;
    const existing = this.inFlight.get(key);
    if (existing !== undefined) return existing;
    const operation = this.execute(
      target,
      instancePolicy,
      requestedInstanceId,
      expectedModuleId,
    ).finally(() => {
      if (this.inFlight.get(key) === operation) this.inFlight.delete(key);
    });
    this.inFlight.set(key, operation);
    return operation;
  }

  private async execute(
    target: ResourceUseTarget,
    instancePolicy: ResourceUseInstancePolicy,
    requestedInstanceId: string | null,
    expectedModuleId: string | null,
  ): Promise<ResourceUseResult> {
    const plan = await this.runtime.prepare(
      target,
      `resource-use:${globalThis.crypto.randomUUID()}`,
      instancePolicy,
      requestedInstanceId,
    );
    if (plan.route === "unsupported") {
      return {
        status: "unsupported",
        pipelineId: plan.pipeline_id,
        route: "unsupported",
        capabilities: plan.capabilities,
        componentCommandId: null,
      };
    }
    let committed = false;
    let moduleTicket: ResourceUseModuleOpenTicket | null = null;
    let acceptanceUnknown = false;
    try {
      if (expectedModuleId !== null && (plan.route !== "module" || plan.module_id !== expectedModuleId)) {
        throw new Error("resource.use_target_changed");
      }
      if (plan.route === "module") {
        if (this.openModule === undefined || this.runtime.reportModuleOpen === undefined) {
          throw new Error("resource.use_module_projection_unavailable");
        }
        const dispatched = await this.runtime.commit(plan.use_id);
        moduleTicket = dispatched.module_open_ticket;
        if (dispatched.phase !== "opening" || moduleTicket === null) {
          throw new Error("resource.use_module_ticket_unavailable");
        }
        let accepted: { result: ResourceUseModuleOpenResult; snapshot: ResourceUseSnapshot } | null = null;
        let acceptancePending: Promise<ResourceUseSnapshot> | null = null;
        let proposed: ResourceUseModuleOpenResult | null = null;
        const ticket = moduleTicket;
        const acceptance: ResourceUseModuleAcceptance = { accept: result => {
          if (accepted) {
            if (!sameModuleOpenResult(accepted.result, result)) return Promise.reject(new Error("resource.use_module_result_changed"));
            return Promise.resolve(accepted.snapshot);
          }
          if (proposed && !sameModuleOpenResult(proposed, result)) return Promise.reject(new Error("resource.use_module_result_changed"));
          if (acceptancePending) return acceptancePending;
          proposed = result;
          acceptancePending = confirmResourceUseModuleOpen(this.runtime, ticket, result).then(snapshot => {
            accepted = { result, snapshot }; committed = true; return snapshot;
          }, error => { acceptanceUnknown ||= isResourceUseAcceptanceUnknown(error); throw error; });
          return acceptancePending;
        } };
        const opened = await this.openModule(moduleTicket, plan.target, acceptance);
        if (opened.status !== "opened") {
          throw new Error(opened.error_code);
        }
        const completed = await acceptance.accept(opened);
        if (completed.phase !== "completed" || completed.module_open_result?.status !== "opened") {
          throw new Error("resource.use_module_open_unconfirmed");
        }
        committed = true;
        if (opened.reference_ownership === "unused") moduleReferences.forget(moduleTicket);
        return {
          status: "opened",
          pipelineId: plan.pipeline_id,
          route: "module",
          capabilities: completed.module_open_result.capabilities,
          componentCommandId: null,
          moduleInstanceId: completed.module_open_result.instance_id,
          moduleSessionId: completed.module_open_result.session_id,
        };
      }
      if (plan.route === "component") {
        if (
          this.openComponent === undefined ||
          typeof plan.component_id !== "string" ||
          typeof plan.instance_id !== "string"
        ) {
          throw new Error("resource.use_projection_unavailable");
        }
        const opened = await this.openComponent(
          plan.component_id,
          plan.instance_id,
          false,
          null,
          plan.created_instance ? plan.use_id : null,
        );
        if (opened.status !== "opened") {
          throw new Error("resource.use_projection_failed");
        }
      }
      const result = await this.runtime.commit(plan.use_id);
      committed = true;
      return {
        status: "opened",
        pipelineId: plan.pipeline_id,
        route: plan.route,
        capabilities: plan.capabilities,
        componentCommandId: result.component_command_id ?? null,
      };
    } catch (cause) {
      if (!committed && !acceptanceUnknown && !isResourceUseAcceptanceUnknown(cause) && moduleTicket !== null && this.runtime.reportModuleOpen !== undefined) {
        const message = typeof cause === "object" && cause !== null && "code" in cause && typeof cause.code === "string"
          ? cause.code
          : cause instanceof Error ? cause.message : "";
        const errorCode = /^[A-Za-z0-9_.:-]{1,128}$/.test(message)
          ? message
          : "resource.use_module_open_failed";
        await Promise.allSettled([
          this.runtime.reportModuleOpen(plan.use_id, moduleTicket.ticket_id, { status: "failed", error_code: errorCode }),
        ]);
      }
      if (!committed && !acceptanceUnknown && !isResourceUseAcceptanceUnknown(cause))
        await Promise.allSettled([this.runtime.cancel(plan.use_id)]);
      throw cause;
    }
  }
}

const desktopCoordinatorByProjection = new WeakMap<
  ResourceUseComponentOpenPort,
  Map<ResourceUseModuleOpenPort | undefined, ResourceUseCoordinator>
>();
const desktopCoordinatorByModule = new WeakMap<ResourceUseModuleOpenPort, ResourceUseCoordinator>();
let desktopCoordinatorWithoutProjection: ResourceUseCoordinator | undefined;

export function createResourceUseCoordinator(
  openComponent: ResourceUseComponentOpenPort | undefined,
  runtime: ResourceUseRuntimePort = desktopResourceUseRuntime,
  openModule: ResourceUseModuleOpenPort | undefined = desktopResourceUseModuleOpen,
): ResourceUseCoordinator {
  if (runtime !== desktopResourceUseRuntime) {
    return new ResourceUseCoordinator(runtime, openComponent, openModule);
  }
  if (openComponent === undefined) {
    if (openModule !== undefined) {
      let coordinator = desktopCoordinatorByModule.get(openModule);
      if (coordinator === undefined) {
        coordinator = new ResourceUseCoordinator(runtime, undefined, openModule);
        desktopCoordinatorByModule.set(openModule, coordinator);
      }
      return coordinator;
    }
    desktopCoordinatorWithoutProjection ??= new ResourceUseCoordinator(
      runtime,
      undefined,
      undefined,
    );
    return desktopCoordinatorWithoutProjection;
  }
  let coordinators = desktopCoordinatorByProjection.get(openComponent);
  const existing = coordinators?.get(openModule);
  if (existing !== undefined) return existing;
  const coordinator = new ResourceUseCoordinator(runtime, openComponent, openModule);
  coordinators ??= new Map();
  coordinators.set(openModule, coordinator);
  desktopCoordinatorByProjection.set(openComponent, coordinators);
  return coordinator;
}
