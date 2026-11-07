import type { ComponentWorkbenchPrivateTask, ComponentWorkbenchPrivateTools, ComponentWorkbenchPrivateToolsPrepareRequest } from "../platform/private-tool-composition-runtime.js";
import type { PrivateToolOwner } from "../platform/private-tool-owner-runtime.js";
import type { LocalComponentPrivateHandleDescriptor } from "./component-local-bundle-rpc-client.js";
import { localComponentBundleError } from "./component-local-bundle-contract.js";
import { readLocalComponentCapturedOwnerResources, type LocalComponentCapturedOwnerResource } from "./component-local-bundle-owner.js";
import { createLocalComponentOwnerRawBroker } from "./component-local-bundle-owner-broker.js";

type Preparation = {
  declaration: string;
  promise: Promise<LocalComponentPrivateHandleDescriptor>;
  handleRef?: string;
  submitted: boolean;
  interrupted: boolean;
};
type Held = {
  task: ComponentWorkbenchPrivateTask;
  resources: readonly LocalComponentCapturedOwnerResource[];
  preparation: Preparation;
  stopOwner?: () => void;
  stopInterruption?: () => void;
  interrupted: boolean;
  hasProjection: boolean;
  closed: boolean;
};
const MAX_PREPARATIONS = 128;
const fail = (code: string) => localComponentBundleError(`component.local_bundle.${code}`);
const record = (value: unknown): value is Record<string, unknown> => value !== null && typeof value === "object" && !Array.isArray(value);
function exact(value: unknown, required: readonly string[], optional: readonly string[] = []): asserts value is Record<string, unknown> {
  if (!record(value) || Object.keys(value).some(key => !required.includes(key) && !optional.includes(key))
    || required.some(key => !Object.hasOwn(value, key)))
    throw fail("private_request_invalid");
}

export type LocalComponentPrivateBrokerPorts = Readonly<{
  tools: ComponentWorkbenchPrivateTools;
  isCurrent: () => boolean;
  withRaw: Parameters<typeof createLocalComponentOwnerRawBroker>[0]["withRaw"];
  notify: (event: Readonly<{ kind: "private_owner_status"; handle_ref: string; status: unknown }>
    | Readonly<{ kind: "private_task_interrupted"; handle_ref: string; code: "llm.workbench.task_interrupted_by_restart" }>) => void;
}>;

/** Holds the original framework objects. JSON can select only this broker's refs. */
export function createLocalComponentPrivateBroker(ports: LocalComponentPrivateBrokerPorts) {
  const preparations = new Map<string, Preparation>();
  const held = new Map<string, Held>();
  let retired = false;
  const current = async () => {
    if (retired || !ports.isCurrent()) throw fail("port_retired");
  };
  const isInterruption = (error: unknown) => error !== null && typeof error === "object"
    && "code" in error && error.code === "llm.workbench.task_interrupted_by_restart";
  const interruption = () => localComponentBundleError("llm.workbench.task_interrupted_by_restart");
  const markInterrupted = (ref: string, value: Held) => {
    if (value.interrupted) return;
    value.interrupted = true; value.closed = true; value.preparation.interrupted = true;
    value.stopOwner?.(); value.stopInterruption?.();
    if (!retired && ports.isCurrent()) {
      raw.interrupt(ref);
      ports.notify({ kind: "private_task_interrupted", handle_ref: ref, code: "llm.workbench.task_interrupted_by_restart" });
    }
  };
  const verify = async (ref: string, value: Held) => {
    await current();
    if (value.interrupted) throw interruption();
    try { await value.task.verifySession(); }
    catch (error) { if (isInterruption(error)) markInterrupted(ref, value); throw error; }
    await current();
    if (value.interrupted) throw interruption();
  };
  const get = async (args: Record<string, unknown>): Promise<Held> => {
    await current();
    if (typeof args.handle_ref !== "string") throw fail("private_request_invalid");
    const value = held.get(args.handle_ref);
    if (value === undefined) throw fail("private_handle_retired");
    if (value.interrupted) throw interruption();
    return value;
  };
  const raw = createLocalComponentOwnerRawBroker({
    isCurrent: () => !retired && ports.isCurrent(),
    withRaw: ports.withRaw,
    get: async ref => {
      const value = await get({ handle_ref: ref });
      if (value.task.owner === undefined) throw fail("private_owner_unavailable");
      return { owner: value.task.owner, resources: value.resources };
    },
    verify: async ref => { await verify(ref, await get({ handle_ref: ref })); },
  });
  const describe = async (task: ComponentWorkbenchPrivateTask, preparation: Preparation): Promise<LocalComponentPrivateHandleDescriptor> => {
    await current();
    await task.verifySession();
    await current();
    if (preparation.interrupted) throw interruption();
    let ref = preparation.handleRef;
    if (ref === undefined) {
      const projection = task.capturedOwnerResources;
      if (task.owner !== undefined && projection === undefined) throw fail("private_capture_unavailable");
      const resources = readLocalComponentCapturedOwnerResources(projection ?? []);
      ref = crypto.randomUUID(); preparation.handleRef = ref;
      const value: Held = { task, resources, preparation, closed: false, interrupted: false, hasProjection: projection !== undefined };
      held.set(ref, value);
      const handleRef = ref;
      value.stopInterruption = task.subscribeInterruption(code => {
        if (code === "llm.workbench.task_interrupted_by_restart") markInterrupted(handleRef, value);
      });
      if (value.interrupted) value.stopInterruption();
    } else if (held.get(ref)?.task !== task) throw fail("private_handle_conflict");
    const value = held.get(ref)!;
    if (value.interrupted) throw interruption();
    if (value.stopOwner === undefined) {
      if (task.owner !== undefined) {
        const handleRef = ref;
        value.stopOwner = await task.owner.subscribe(status => {
          if (status.phase === "fully_released") value.closed = true;
          if (!retired && ports.isCurrent()) ports.notify({ kind: "private_owner_status", handle_ref: handleRef, status });
        });
        if (retired || !ports.isCurrent()) value.stopOwner();
      }
    }
    const snapshot = task.status();
    await verify(ref, value);
    return Object.freeze({ handle_ref: ref, loan_id: task.loanId, snapshot, has_owner: task.owner !== undefined,
      ...(value.hasProjection ? { owner_resources: value.resources } : {}) });
  };
  const owner = async (args: Record<string, unknown>): Promise<PrivateToolOwner> => {
    const value = (await get(args)).task.owner;
    if (value === undefined) throw fail("private_owner_unavailable");
    return value;
  };
  const dispatch = async (method: string, args: unknown): Promise<unknown> => {
    await current();
    if (raw.handles(method)) return raw.dispatch(method, args);
    switch (method) {
      case "privatePrepare": {
        exact(args, ["request"]);
        const request = args.request;
        exact(request, ["caller_idempotency_key", "declaration", "module_ref"], ["task_type_id", "resources", "owner_resources", "owner_handoff", "document_resources"]);
        if (!record(request) || Object.hasOwn(request, "handlers") || typeof request.module_ref !== "string"
          || typeof request.caller_idempotency_key !== "string" || !request.caller_idempotency_key.length)
          throw fail("installed_worker_required");
        const key = request.caller_idempotency_key;
        const declaration = JSON.stringify(request);
        const existing = preparations.get(key);
        if (existing !== undefined) {
          if (existing.declaration !== declaration) throw fail("private_prepare_conflict");
          if (existing.submitted) throw fail("private_prepare_query_not_allowed");
          if (existing.interrupted) throw interruption();
          const descriptor = await existing.promise;
          await verify(descriptor.handle_ref, await get({ handle_ref: descriptor.handle_ref }));
          return descriptor;
        }
        if (preparations.size >= MAX_PREPARATIONS) {
          for (const [ref, value] of held) if (value.closed) {
            value.stopOwner?.(); value.stopInterruption?.(); held.delete(ref);
            for (const [oldKey, prepared] of preparations) if (prepared === value.preparation) preparations.delete(oldKey);
          }
          for (const [oldKey, prepared] of preparations) if (prepared.interrupted) preparations.delete(oldKey);
          if (preparations.size >= MAX_PREPARATIONS) throw fail("private_prepare_busy");
        }
        const prepared: Preparation = { declaration, submitted: false, interrupted: false, promise: Promise.resolve(undefined as never) };
        preparations.set(key, prepared);
        prepared.promise = Promise.resolve().then(() => ports.tools.prepare(request as ComponentWorkbenchPrivateToolsPrepareRequest))
          .then(task => describe(task, prepared));
        void prepared.promise.catch(error => { if (isInterruption(error)) prepared.interrupted = true; });
        return prepared.promise;
      }
      case "privateRecoverPrepare": {
        exact(args, ["caller_idempotency_key"]);
        if (typeof args.caller_idempotency_key !== "string") throw fail("private_request_invalid");
        const prepared = preparations.get(args.caller_idempotency_key);
        // U51 permits only this original, not-yet-submitted preparation receipt.
        if (prepared === undefined || prepared.submitted) throw fail("private_prepare_query_not_allowed");
        if (prepared.interrupted) throw interruption();
        const recovered = await ports.tools.recoverPrepare(args.caller_idempotency_key);
        await current();
        if (prepared.submitted) throw fail("private_prepare_query_not_allowed");
        return recovered === null ? null : describe(recovered, prepared);
      }
      case "privateReleasePreparation": {
        exact(args, ["caller_idempotency_key"]);
        if (typeof args.caller_idempotency_key !== "string" || !preparations.has(args.caller_idempotency_key))
          throw fail("private_request_invalid");
        await ports.tools.releaseUnused(args.caller_idempotency_key);
        return null;
      }
      case "privateSubmit": {
        exact(args, ["handle_ref", "request"]);
        const value = await get(args);
        exact(args.request, ["caller_idempotency_key", "goal", "acceptance_contract"],
          ["external_task_ref", "context", "asset_bindings", "business_input", "task_type_id"]);
        value.preparation.submitted = true;
        return value.task.submit(args.request as Parameters<ComponentWorkbenchPrivateTask["submit"]>[0]);
      }
      case "privateRefresh": {
        exact(args, ["handle_ref"]);
        const value = await get(args);
        const snapshot = await value.task.refresh();
        if (snapshot.native_phase === "released" && value.task.owner === undefined) value.closed = true;
        return snapshot;
      }
      case "privateVerifySession": {
        exact(args, ["handle_ref"]);
        await verify(args.handle_ref as string, await get(args));
        return null;
      }
      case "privateReconcile": {
        exact(args, ["handle_ref", "identity"]);
        exact(args.identity, ["execution_id", "attempt_ref"]);
        if (typeof args.identity.execution_id !== "string" || typeof args.identity.attempt_ref !== "string")
          throw fail("private_request_invalid");
        return (await get(args)).task.reconcile({ execution_id: args.identity.execution_id, attempt_ref: args.identity.attempt_ref });
      }
      case "privateReleaseUnused": {
        exact(args, ["handle_ref"]);
        const value = await get(args);
        await value.task.releaseUnused();
        value.closed = true;
        return null;
      }
      case "privateOwnerStatus": {
        exact(args, ["handle_ref"]);
        return (await owner(args)).status();
      }
      case "privateOwnerTaskGet": {
        exact(args, ["handle_ref"]);
        return (await owner(args)).taskGet();
      }
      case "privateOwnerReportPull": {
        exact(args, ["handle_ref"]);
        return (await owner(args)).terminalReportPull();
      }
      case "privateOwnerReportAck": {
        exact(args, ["handle_ref", "request"]);
        exact(args.request, ["caller_idempotency_key", "report_ref", "disposition"], ["reason"]);
        return (await owner(args)).terminalReportAck(args.request as Parameters<PrivateToolOwner["terminalReportAck"]>[0]);
      }
      case "privateOwnerConsume": {
        exact(args, ["handle_ref", "request"]);
        exact(args.request, ["resource_ref", "store_relative_path", "revision", "body_sha256", "binding_pointer"]);
        return (await owner(args)).consume(args.request as Parameters<PrivateToolOwner["consume"]>[0]);
      }
      case "privateOwnerFinish": {
        exact(args, ["handle_ref", "request"]);
        exact(args.request, ["resource_ref", "store_relative_path", "revision", "body_sha256", "delivery_pointer"]);
        const value = await get(args);
        if (value.task.owner === undefined) throw fail("private_owner_unavailable");
        const receipt = await value.task.owner.finish(args.request as Parameters<PrivateToolOwner["finish"]>[0]);
        if (receipt.fully_released) value.closed = true;
        return receipt;
      }
      default: throw fail("private_method_unsupported");
    }
  };
  return Object.freeze({
    dispatch: async (method: string, args: unknown): Promise<unknown> => {
      try { return await dispatch(method, args); }
      catch (error) {
        if (isInterruption(error) && record(args) && typeof args.handle_ref === "string") {
          const value = held.get(args.handle_ref);
          if (value !== undefined) markInterrupted(args.handle_ref, value);
        }
        throw error;
      }
    },
    ownerForDocumentOperation: async (handleRef: string): Promise<PrivateToolOwner> => {
      const value = await get({ handle_ref: handleRef });
      await verify(handleRef, value);
      if (value.task.owner === undefined) throw fail("private_owner_unavailable");
      return value.task.owner;
    },
    verifyOwner: async (handleRef: string): Promise<void> => verify(handleRef, await get({ handle_ref: handleRef })),
    retire: async () => {
      retired = true;
      for (const value of held.values()) { value.stopOwner?.(); value.stopInterruption?.(); }
      await raw.retire();
      // No old Task/ACK replay, cancellation claim, file removal or new prepare.
      preparations.clear(); held.clear();
    },
  });
}
