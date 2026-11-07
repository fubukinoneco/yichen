import type {
  ComponentLlmWorkbenchHandle,
  ComponentWorkbenchAcceptanceContract,
  ComponentWorkbenchArtifactProjection,
  ComponentWorkbenchAssetBinding,
  ComponentWorkbenchDisplaySnapshot,
  ComponentWorkbenchJsonObject,
  ComponentWorkbenchJsonValue,
  ComponentWorkbenchPortError,
  ComponentWorkbenchProvenanceProjection,
  ComponentWorkbenchTaskCancelDisposition,
  ComponentWorkbenchTaskCancelRequest,
  ComponentWorkbenchTaskCancelResponse,
  ComponentWorkbenchTaskGetRequest,
  ComponentWorkbenchTaskGetResponse,
  ComponentWorkbenchTaskLifecycleState,
  ComponentWorkbenchTaskListFilters,
  ComponentWorkbenchTaskListResponse,
  ComponentWorkbenchTaskLookupDisposition,
  ComponentWorkbenchTaskPhase,
  ComponentWorkbenchTaskSubmitDisposition,
  ComponentWorkbenchTaskSubmitRequest,
  ComponentWorkbenchTaskSubmitResponse,
  ComponentWorkbenchTaskSummary,
  ComponentWorkbenchTerminalDisposition,
  ComponentWorkbenchTerminalErrorProjection,
  ComponentWorkbenchTerminalReport,
  ComponentWorkbenchTerminalReportAckDisposition,
  ComponentWorkbenchTerminalReportAckRequest,
  ComponentWorkbenchTerminalReportAckResponse,
  ComponentWorkbenchTerminalReportArtifact,
  ComponentWorkbenchTerminalReportError,
  ComponentWorkbenchTerminalReportPullRequest,
  ComponentWorkbenchTerminalReportPullResponse,
} from "../../platform/component-llm-workbench-runtime.js";
import type { ComponentWorkbenchPrivateTools } from "../../platform/private-tool-composition-runtime.js";
import {
  requireStandardLlmWorkbenchTool as requireHostLlmWorkbenchTool,
  type StandardLlmWorkbenchTool,
} from "../../tools/standard-tools/llm-workbench.js";
import { bindPrivateToolDocumentScope } from "../../tools/standard-tools/private-tool-document-host.js";
import type { ComponentAuthorRuntimePort } from "../component-authoring-api.js";
import {
  assertComponentStandardToolFeature,
  requireComponentStandardToolAuthorization,
} from "../component-standard-tool-authority.js";
import { resolveComponentUserDataDocumentOperation } from "./component-user-data.js";

export type ComponentLlmWorkbenchTool = ComponentLlmWorkbenchHandle;

const authorizedTools = new WeakMap<
  ComponentAuthorRuntimePort,
  ComponentLlmWorkbenchTool
>();

export function requireStandardLlmWorkbenchTool(
  runtime: ComponentAuthorRuntimePort,
): ComponentLlmWorkbenchTool {
  const existing = authorizedTools.get(runtime);
  if (existing !== undefined) return existing;
  const host: StandardLlmWorkbenchTool = requireHostLlmWorkbenchTool();
  const authorization = requireComponentStandardToolAuthorization(
    runtime,
    host.packageId,
    host.featureSlices,
  );
  const scope = Object.freeze({
    componentId: runtime.componentId,
    instanceId: runtime.instanceId,
    ...(runtime.sourcePersonId === undefined
      ? {}
      : { sourcePersonId: runtime.sourcePersonId }),
  });
  const scoped = host.forScope(scope);
  const privateTools = scoped.privateTools;
  if (privateTools !== undefined) {
    bindPrivateToolDocumentScope(scope, async (resources) => {
      const resolved = [];
      for (const resource of resources) {
        const owner = await resolveComponentUserDataDocumentOperation(
          runtime,
          resource.namespace,
        );
        resolved.push(
          Object.freeze({
            resource_ref: resource.resource_ref,
            relative_path: owner.relativePath,
            operations: resource.operations,
            operate: (
              port: Parameters<typeof owner.operation>[0],
              request: Readonly<{
                operation: "load" | "save";
                expected_revision?: number;
                bytes?: Uint8Array;
              }>,
            ) =>
              owner.operation(port, async (operation) => {
                if (request.operation === "load") return operation.load();
                if (
                  request.expected_revision === undefined ||
                  request.bytes === undefined
                )
                  throw new Error(
                    "component.user_data.document_input_required",
                  );
                return operation.save(request.expected_revision, request.bytes);
              }),
          }),
        );
      }
      return resolved;
    });
  }
  const tool: ComponentLlmWorkbenchTool = Object.freeze({
    ...(privateTools === undefined
      ? {}
      : {
          privateTools: Object.freeze({
            prepare: (
              request: Parameters<ComponentWorkbenchPrivateTools["prepare"]>[0],
            ) => {
              assertComponentStandardToolFeature(
                authorization,
                "llm.task.submit",
              );
              return privateTools.prepare(request);
            },
            recoverPrepare: (key: string) => {
              assertComponentStandardToolFeature(
                authorization,
                "llm.task.submit",
              );
              return privateTools.recoverPrepare(key);
            },
            releaseUnused: (key: string) => {
              assertComponentStandardToolFeature(
                authorization,
                "llm.task.submit",
              );
              return privateTools.releaseUnused(key);
            },
          }),
        }),
    ...(scoped.subscribeReadiness === undefined
      ? {}
      : {
          subscribeReadiness: (
            listener: Parameters<
              NonNullable<ComponentLlmWorkbenchTool["subscribeReadiness"]>
            >[0],
          ) => {
            assertComponentStandardToolFeature(authorization, "llm.task.list");
            return scoped.subscribeReadiness!(listener);
          },
        }),
    taskSubmit: (request) => {
      assertComponentStandardToolFeature(authorization, "llm.task.submit");
      return scoped.taskSubmit(request);
    },
    taskGet: (request) => {
      assertComponentStandardToolFeature(authorization, "llm.task.get");
      return scoped.taskGet(request);
    },
    taskList: (filters) => {
      assertComponentStandardToolFeature(authorization, "llm.task.list");
      return scoped.taskList(filters);
    },
    taskCancel: (request) => {
      assertComponentStandardToolFeature(authorization, "llm.task.cancel");
      return scoped.taskCancel(request);
    },
    terminalReportPull: (request) => {
      assertComponentStandardToolFeature(
        authorization,
        "llm.task.terminal_report.pull",
      );
      return scoped.terminalReportPull(request);
    },
    terminalReportAck: (request) => {
      assertComponentStandardToolFeature(
        authorization,
        "llm.task.terminal_report.ack",
      );
      return scoped.terminalReportAck(request);
    },
  });
  authorizedTools.set(runtime, tool);
  return tool;
}

export type {
  ComponentWorkbenchBudgetDimension,
  ComponentWorkbenchPrivateDocumentResource,
  ComponentWorkbenchPrivateResource,
  ComponentWorkbenchPrivateTask,
  ComponentWorkbenchPrivateTaskSubmitRequest,
  ComponentWorkbenchPrivateToolDeclarationDraft,
  ComponentWorkbenchPrivateToolDraft,
  ComponentWorkbenchPrivateToolHandler,
  ComponentWorkbenchPrivateTools,
  ComponentWorkbenchPrivateToolsPrepareRequest,
  PrivateToolInterruptionCode,
} from "../../platform/private-tool-composition-runtime.js";
export type {
  PrivateToolOwnerBusinessFinalization,
  PrivateToolOwnerFinalizationLocator,
  PrivateToolOwnerNativeAcknowledgementRequest,
} from "../../platform/private-tool-owner-finalization.js";
export type { ComponentWorkbenchCapturedOwnerResource } from "../../platform/private-tool-owner-resources.js";
export type {
  PrivateToolOwner,
  PrivateToolOwnerConsumptionBinding,
  PrivateToolOwnerConsumptionReceipt,
  PrivateToolOwnerDocumentReadback,
  PrivateToolOwnerFinishReceipt,
  PrivateToolOwnerFinishSnapshot,
  PrivateToolOwnerStatus,
} from "../../platform/private-tool-owner-runtime.js";
export type {
  PrivateToolWorkerContext,
  PrivateToolWorkerDocumentSnapshot,
  PrivateToolWorkerIdentity,
  PrivateToolWorkerResource,
  PrivateToolWorkerTool,
} from "../../platform/private-tool-worker-contract.js";
export type { PrivateToolDomainOutcome } from "../../tools/standard-tools/private-tool-result-adapter.js";
export type {
  ComponentLlmWorkbenchHandle,
  ComponentWorkbenchAcceptanceContract,
  ComponentWorkbenchArtifactProjection,
  ComponentWorkbenchAssetBinding,
  ComponentWorkbenchDisplaySnapshot,
  ComponentWorkbenchJsonObject,
  ComponentWorkbenchJsonValue,
  ComponentWorkbenchPortError,
  ComponentWorkbenchProvenanceProjection,
  ComponentWorkbenchTaskCancelDisposition,
  ComponentWorkbenchTaskCancelRequest,
  ComponentWorkbenchTaskCancelResponse,
  ComponentWorkbenchTaskGetRequest,
  ComponentWorkbenchTaskGetResponse,
  ComponentWorkbenchTaskLifecycleState,
  ComponentWorkbenchTaskListFilters,
  ComponentWorkbenchTaskListResponse,
  ComponentWorkbenchTaskLookupDisposition,
  ComponentWorkbenchTaskPhase,
  ComponentWorkbenchTaskSubmitDisposition,
  ComponentWorkbenchTaskSubmitRequest,
  ComponentWorkbenchTaskSubmitResponse,
  ComponentWorkbenchTaskSummary,
  ComponentWorkbenchTerminalDisposition,
  ComponentWorkbenchTerminalErrorProjection,
  ComponentWorkbenchTerminalReport,
  ComponentWorkbenchTerminalReportAckDisposition,
  ComponentWorkbenchTerminalReportAckRequest,
  ComponentWorkbenchTerminalReportAckResponse,
  ComponentWorkbenchTerminalReportArtifact,
  ComponentWorkbenchTerminalReportError,
  ComponentWorkbenchTerminalReportPullRequest,
  ComponentWorkbenchTerminalReportPullResponse,
};
