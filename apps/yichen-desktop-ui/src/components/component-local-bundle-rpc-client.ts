import type { createComponentAuthorRpc } from "./component-author-rpc.js";
import type { ComponentNativeToolPort } from "../../../yichen-remote-client/frontend/src/component-tool-native-provider.js";
import type { ComponentLlmWorkbenchHandle } from "../platform/component-llm-workbench-runtime.js";
import type { ComponentWorkbenchPrivateTask, ComponentWorkbenchPrivateTools, PrivateToolInterruptionCode } from "../platform/private-tool-composition-runtime.js";
import type { PrivateToolLoanSnapshot } from "../platform/private-tool-host-runtime.js";
import type { PrivateToolOwner } from "../platform/private-tool-owner-runtime.js";
import {
  localComponentBundleError,
  type LocalComponentDocumentBridge,
} from "./component-local-bundle-contract.js";
import { readLocalComponentCapturedOwnerResources, type LocalComponentCapturedOwnerResource } from "./component-local-bundle-owner.js";

export type LocalComponentPrivateHandleDescriptor = Readonly<{
  handle_ref: string;
  loan_id: string;
  snapshot: PrivateToolLoanSnapshot;
  has_owner: boolean;
  owner_resources?: readonly LocalComponentCapturedOwnerResource[];
}>;

export type LocalComponentOwnerFactory = (
  handleRef: string,
  rpc: ReturnType<typeof createComponentAuthorRpc>,
  resources: readonly LocalComponentCapturedOwnerResource[],
) => PrivateToolOwner;

/** Only finite framework calls are exposed to the author-facing standard facades. */
export function createLocalComponentBundleRpcClient(
  rpc: ReturnType<typeof createComponentAuthorRpc>,
  owner: LocalComponentOwnerFactory,
) {
  const handles = new Map<string, ComponentWorkbenchPrivateTask>();
  const interruptions = new Map<string, PrivateToolInterruptionCode>();
  const listeners = new Map<string, Set<(code: PrivateToolInterruptionCode) => void>>();
  const interrupted = (handleRef: string, code: unknown) => {
    if (code !== "llm.workbench.task_interrupted_by_restart" || !handles.has(handleRef) || interruptions.has(handleRef)) return;
    interruptions.set(handleRef, code);
    for (const listener of listeners.get(handleRef) ?? []) {
      try { listener(code); } catch { /* Observer failures cannot change native facts. */ }
    }
  };
  const stopEvents = rpc.subscribeEvents?.(value => {
    if (value === null || typeof value !== "object") return;
    const event = value as Record<string, unknown>;
    if (event.kind === "private_task_interrupted" && typeof event.handle_ref === "string") interrupted(event.handle_ref, event.code);
  });
  const call = async <T>(handleRef: string, method: string, args: Record<string, unknown>): Promise<T> => {
    const prior = interruptions.get(handleRef);
    if (prior !== undefined) throw localComponentBundleError(prior);
    try { return await rpc.call<T>(method, args); }
    catch (error) {
      if (error !== null && typeof error === "object" && "code" in error) interrupted(handleRef, error.code);
      throw error;
    }
  };
  const acceptHandle = (value: LocalComponentPrivateHandleDescriptor): ComponentWorkbenchPrivateTask => {
    if (value === null || typeof value !== "object" || !/^[A-Za-z0-9_-]{1,96}$/u.test(value.handle_ref)
      || typeof value.loan_id !== "string" || value.snapshot?.loan_id !== value.loan_id || typeof value.has_owner !== "boolean")
      throw localComponentBundleError("component.local_bundle.private_response_invalid");
    const existing = handles.get(value.handle_ref);
    if (existing !== undefined) return existing;
    const resources = readLocalComponentCapturedOwnerResources(value.owner_resources ?? []);
    if (value.has_owner && value.owner_resources === undefined)
      throw localComponentBundleError("component.local_bundle.private_response_invalid");
    let snapshot = structuredClone(value.snapshot);
    const scope = Object.freeze({ handle_ref: value.handle_ref });
    const handle: ComponentWorkbenchPrivateTask = Object.freeze<ComponentWorkbenchPrivateTask>({
      loanId: value.loan_id,
      ...(value.owner_resources === undefined ? {} : { capturedOwnerResources: resources }),
      ...(value.has_owner ? { owner: owner(value.handle_ref, rpc, resources) } : {}),
      status: () => structuredClone(snapshot),
      submit: request => call(value.handle_ref, "privateSubmit", { ...scope, request }),
      refresh: async () => {
        snapshot = await call(value.handle_ref, "privateRefresh", { ...scope });
        return structuredClone(snapshot);
      },
      verifySession: () => call(value.handle_ref, "privateVerifySession", { ...scope }),
      subscribeInterruption: listener => {
        let registered = listeners.get(value.handle_ref);
        if (registered === undefined) { registered = new Set(); listeners.set(value.handle_ref, registered); }
        registered.add(listener);
        const code = interruptions.get(value.handle_ref);
        if (code !== undefined) {
          try { listener(code); } catch { /* Notification does not alter the original proof. */ }
        }
        return () => { registered.delete(listener); };
      },
      reconcile: identity => call(value.handle_ref, "privateReconcile", { ...scope, identity }),
      // Measurement and result authority never leave the trusted framework.
      settle: async () => { throw localComponentBundleError("component.local_bundle.framework_operation_required"); },
      releaseUnused: () => call(value.handle_ref, "privateReleaseUnused", { ...scope }),
    });
    handles.set(value.handle_ref, handle);
    return handle;
  };
  const privateTools: ComponentWorkbenchPrivateTools = Object.freeze({
    prepare: async request => acceptHandle(await rpc.call("privatePrepare", { request })),
    recoverPrepare: async key => {
      const result = await rpc.call<LocalComponentPrivateHandleDescriptor | null>("privateRecoverPrepare", { caller_idempotency_key: key });
      return result === null ? null : acceptHandle(result);
    },
    releaseUnused: key => rpc.call("privateReleasePreparation", { caller_idempotency_key: key }),
  });
  const documents: LocalComponentDocumentBridge = Object.freeze({
    path: namespace => rpc.call("documentPath", { namespace }),
    load: binding => rpc.call("documentLoad", { ...binding }),
    readResult: (resultRef, offset) => rpc.call("documentResultRead", { result_ref: resultRef, offset }),
    releaseResult: resultRef => rpc.call("documentResultRelease", { result_ref: resultRef }),
    beginSave: request => rpc.call("documentSaveBegin", { ...request }),
    appendSave: (stageRef, offset, bytes) => rpc.call("documentSaveChunk", { stage_ref: stageRef, offset, bytes }),
    commitSave: stageRef => rpc.call("documentSaveCommit", { stage_ref: stageRef }),
    releaseSave: stageRef => rpc.call("documentSaveRelease", { stage_ref: stageRef }),
    beginOperation: (namespace, ownerRef) => rpc.call("documentOperationBegin", { namespace, owner: ownerRef }),
    endOperation: operationRef => rpc.call("documentOperationEnd", { operation_ref: operationRef }),
    collect: binding => rpc.call("documentCollect", { ...binding }),
  });
  return Object.freeze({
    documents,
    dispose: () => { stopEvents?.(); listeners.clear(); handles.clear(); interruptions.clear(); },
    workbench: (native: ComponentNativeToolPort): ComponentLlmWorkbenchHandle => Object.freeze({
      privateTools,
      taskSubmit: request => native.taskSubmit!(request),
      taskGet: request => native.taskGet!(request),
      taskList: request => native.taskList!(request),
      taskCancel: request => native.taskCancel!(request),
      terminalReportPull: request => native.taskTerminalReportPull!(request),
      terminalReportAck: request => native.taskTerminalReportAck!(request),
    }),
  });
}
