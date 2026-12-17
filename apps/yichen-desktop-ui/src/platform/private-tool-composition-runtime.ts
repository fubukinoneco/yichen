import type { UserDataDocumentOperationPort } from "../tools/component-user-data/document-store.js";
import {
  bindPrivateToolDocumentScope,
  type PrivateToolDocumentResolver,
  privateToolDocumentScope,
} from "../tools/standard-tools/private-tool-document-host.js";
import type {
  ComponentLlmWorkbenchScope,
  ComponentWorkbenchTaskSubmitRequest,
  ComponentWorkbenchTaskSubmitResponse,
} from "./component-llm-workbench-runtime.js";
import {
  createPrivateToolHostRuntime,
  type PrivateToolBinding,
  type PrivateToolCall,
  type PrivateToolCallerScope,
  type PrivateToolDeclaration,
  type PrivateToolHandler,
  type PrivateToolHostPorts,
  type PrivateToolHostResult,
  type PrivateToolJson,
  type PrivateToolLoanHandle,
  type PrivateToolLoanSnapshot,
  type PrivateToolNativeLoanStatus,
  type PrivateToolResultReceipt,
  parsePrivateToolLoanStatus,
} from "./private-tool-host-runtime.js";
import {
  type ComponentWorkbenchCapturedOwnerResource,
  isPrivateToolCapturedOwnerResources,
} from "./private-tool-owner-resources.js";
import type { PrivateToolOwner } from "./private-tool-owner-runtime.js";
import type {
  PrivateToolModuleReadonlyWorkerAsset,
  PrivateToolWorkerAsset,
  PrivateToolWorkerDocumentSnapshot,
  PrivateToolWorkerResource,
  PrivateToolWorkerReadonlyInputResource,
} from "./private-tool-worker-contract.js";
import {
  createPrivateToolWorkerHandler,
  type PrivateToolWorkerExecutionPorts,
} from "./private-tool-worker-runtime.js";

/** Mirrors ToolPackageTool; the original native/Python builder validates it. */
export type ComponentWorkbenchPrivateToolDraft = Readonly<{
  name: string;
  version: string;
  description: string;
  argument_schema?: Readonly<{ [key: string]: PrivateToolJson }>;
  handler_ref: string;
  host_operation: string;
  max_calls_per_step: number;
  timeout_ms: number;
  max_result_bytes: number;
  required_capabilities?: readonly string[];
  exposure_scope?: string | null;
  exposure_planning_hint?: string | null;
  activation_instruction?: string | null;
  completes_run_on_success?: boolean;
  completes_run_on_success_when?: Readonly<{
    result_json_pointer: string;
    equals: null | boolean | number | string;
  }> | null;
}>;

export type ComponentWorkbenchBudgetDimension =
  | "wall_time_ms"
  | "active_time_ms"
  | "tool_cost_units"
  | "search_queries"
  | "page_reads"
  | "site_rate_units"
  | "model_retries"
  | "tool_retries"
  | "protocol_corrections"
  | "main_lease_ms"
  | "child_lease_ms"
  | "artifact_bytes"
  | "model_projection_bytes"
  | "ui_projection_bytes"
  | "step_working_set_bytes"
  | "database_write_bytes";

export type ComponentWorkbenchPrivateToolDeclarationDraft = Readonly<{
  schema_version: "1.0";
  packages: readonly Readonly<{
    package_id: string;
    package_version: number;
    tools: readonly ComponentWorkbenchPrivateToolDraft[];
    reservations: readonly Readonly<{
      handler_ref: string;
      reservation: Readonly<
        Partial<Record<ComponentWorkbenchBudgetDimension, number>>
      >;
    }>[];
  }>[];
}>;

export type ComponentWorkbenchPrivateToolHandler = Readonly<{
  package_id: string;
  package_version: number;
  handler_ref: string;
  host_operation: string;
  execute: PrivateToolHandler["execute"];
  reconcile?: PrivateToolHandler["reconcile"];
}>;

export type ComponentWorkbenchPrivateToolsPrepareRequest = Readonly<{
  caller_idempotency_key: string;
  task_type_id?: string | null;
  declaration: ComponentWorkbenchPrivateToolDeclarationDraft;
  /** Packaged code, resolved by the authenticated native asset catalog. */
  module_ref?: string;
  resources?: readonly ComponentWorkbenchPrivateResource[];
  owner_resources?: readonly ComponentWorkbenchPrivateResource[];
  owner_handoff?: Readonly<{
    target_ref: string;
    target: Readonly<{ [key: string]: PrivateToolJson }>;
  }>;
  document_resources?: readonly ComponentWorkbenchPrivateDocumentResource[];
  /** Legacy injected test hosts only; native production rejects execution closures. */
  handlers?: readonly ComponentWorkbenchPrivateToolHandler[];
}>;

export type ComponentWorkbenchPrivateResource = Readonly<{
  resource_ref: string;
  kind: "file" | "directory";
  relative_path: string;
  operations: readonly ("read" | "list" | "atomic_replace" | "delete")[];
  delivery_read_paths?: readonly string[];
}>;
export type ComponentWorkbenchPrivateDocumentResource = Readonly<{
  resource_ref: string;
  namespace: string;
  operations: readonly ("read" | "list" | "atomic_replace")[];
}>;
export type PrivateToolDocumentHost = Readonly<{
  resource_ref: string;
  relative_path: string;
  operations: readonly ("read" | "list" | "atomic_replace")[];
  operate: (
    port: UserDataDocumentOperationPort,
    request: Readonly<{
      operation: "load" | "save";
      expected_revision?: number;
      bytes?: Uint8Array;
    }>,
  ) => Promise<PrivateToolWorkerDocumentSnapshot>;
}>;
const documentScopes = new WeakMap<ComponentWorkbenchPrivateTools, object>();

/** Framework facade hookup. No caller-supplied execution or document closure crosses prepare. */
export function bindComponentWorkbenchPrivateDocuments(
  tools: ComponentWorkbenchPrivateTools,
  resolver: PrivateToolDocumentResolver,
): void {
  const scope = documentScopes.get(tools);
  if (scope === undefined) throw fault("document_owner_required");
  bindPrivateToolDocumentScope(scope, resolver);
}

export type ComponentWorkbenchPrivateTaskSubmitRequest =
  ComponentWorkbenchTaskSubmitRequest &
    Readonly<{ task_type_id?: string | null }>;

export type ComponentWorkbenchPrivateToolsPrepareWire = Omit<
  ComponentWorkbenchPrivateToolsPrepareRequest,
  "handlers" | "document_resources"
>;

export type ComponentWorkbenchPrivateToolsRegistration = Readonly<{
  loan_id: string;
  caller: PrivateToolCallerScope;
  declaration: PrivateToolDeclaration;
  captured_owner_resources?: readonly ComponentWorkbenchCapturedOwnerResource[];
}>;

export type NativeModulePrivateToolLoanCapture = Readonly<{
  registration: Readonly<{
    loan_id: string;
    caller: PrivateToolCallerScope;
    declaration: PrivateToolDeclaration;
    captured_readonly_inputs: readonly PrivateToolWorkerReadonlyInputResource[];
  }>;
  worker_module: PrivateToolModuleReadonlyWorkerAsset;
}>;
export type NativeModulePrivateToolLoanReady = Readonly<{
  loan_id: string;
  declaration_sha256: string;
  ready: true;
}>;

export type PrivateToolInterruptionCode =
  "llm.workbench.task_interrupted_by_restart";

export type ComponentWorkbenchPrivateTask = Readonly<{
  loanId: string;
  /** Immutable native capture, never reconstructed from the requested declarations. */
  capturedOwnerResources?: readonly ComponentWorkbenchCapturedOwnerResource[];
  /** Independent delivery holder. Broker Released retires execution tools only. */
  owner?: PrivateToolOwner;
  /** A lost submit response remains the same submission; it is never replayed. */
  submit: (
    request: ComponentWorkbenchPrivateTaskSubmitRequest,
  ) => Promise<ComponentWorkbenchTaskSubmitResponse>;
  status: () => PrivateToolLoanSnapshot;
  refresh: () => Promise<PrivateToolLoanSnapshot>;
  /** Boundary proof against the original native loan, not a cached status or JS epoch. */
  verifySession: () => Promise<void>;
  /** A wakeup event can notify only after the original native status proves interruption. */
  subscribeInterruption: (
    listener: (code: PrivateToolInterruptionCode) => void,
  ) => () => void;
  reconcile: PrivateToolLoanHandle["reconcile"];
  settle: (
    call: PrivateToolCall,
    result: PrivateToolHostResult,
  ) => Promise<PrivateToolResultReceipt>;
  /** Native rejects this once admission may have begun. */
  releaseUnused: () => Promise<void>;
}>;

export type ComponentWorkbenchPrivateTools = Readonly<{
  prepare: (
    request: ComponentWorkbenchPrivateToolsPrepareRequest,
  ) => Promise<ComponentWorkbenchPrivateTask>;
  /** Read the original native prepare receipt; null remains unresolved. */
  recoverPrepare: (
    callerIdempotencyKey: string,
  ) => Promise<ComponentWorkbenchPrivateTask | null>;
  releaseUnused: (callerIdempotencyKey: string) => Promise<void>;
}>;

export type PrivateToolCompositionPorts = Readonly<{
  host: PrivateToolHostPorts;
  createPreparation: (
    scope: ComponentLlmWorkbenchScope,
    request: ComponentWorkbenchPrivateToolsPrepareWire,
  ) => Readonly<{
    run: () => Promise<ComponentWorkbenchPrivateToolsRegistration>;
    recover: () => Promise<ComponentWorkbenchPrivateToolsRegistration | null>;
  }>;
  submit: (
    scope: ComponentLlmWorkbenchScope,
    loanId: string,
    request: ComponentWorkbenchPrivateTaskSubmitRequest,
  ) => Promise<ComponentWorkbenchTaskSubmitResponse>;
  releaseUnused: (
    scope: ComponentLlmWorkbenchScope,
    loanId: string,
  ) => Promise<unknown>;
  worker?: Readonly<{
    module: (loanId: string) => Promise<PrivateToolWorkerAsset>;
    createHandler: (
      binding: PrivateToolBinding,
      asset: PrivateToolWorkerAsset,
      resources: readonly PrivateToolWorkerResource[],
      documents: readonly PrivateToolDocumentHost[],
      nativeResources: readonly ComponentWorkbenchPrivateResource[],
    ) => PrivateToolHandler;
  }>;
  owner?: (
    loanId: string,
    resources: readonly ComponentWorkbenchPrivateResource[],
  ) => PrivateToolOwner;
  /** Framework-only native capture. No author registration or execution closure. */
  moduleReadonly?: Readonly<{
    captureLoan: (
      loanId: string,
    ) => Promise<NativeModulePrivateToolLoanCapture>;
    execution: PrivateToolWorkerExecutionPorts;
  }>;
}>;

const PREFIX = "llm.workbench.private_tool.";
const fault = (code: string) => new Error(PREFIX + code);
function copy<T>(value: T): T {
  const result = structuredClone(value);
  const freeze = (item: unknown) => {
    if (typeof item === "object" && item !== null) {
      for (const child of Object.values(item)) freeze(child);
      Object.freeze(item);
    }
  };
  freeze(result);
  return result;
}
function equal(left: unknown, right: unknown): boolean {
  if (left === right) return true;
  if (Array.isArray(left) || Array.isArray(right))
    return (
      Array.isArray(left) &&
      Array.isArray(right) &&
      left.length === right.length &&
      left.every((item, index) => equal(item, right[index]))
    );
  if (
    left === null ||
    right === null ||
    typeof left !== "object" ||
    typeof right !== "object"
  )
    return false;
  const a = left as Record<string, unknown>,
    b = right as Record<string, unknown>;
  return (
    Object.keys(a).length === Object.keys(b).length &&
    Object.keys(a).every(
      (key) => Object.hasOwn(b, key) && equal(a[key], b[key]),
    )
  );
}
function handlerKey(
  value: Readonly<{
    package_id: string;
    package_version: number;
    handler_ref: string;
    host_operation: string;
  }>,
): string {
  return JSON.stringify([
    value.package_id,
    value.package_version,
    value.handler_ref,
    value.host_operation,
  ]);
}

type Preparation = {
  scope: ComponentLlmWorkbenchScope;
  request: unknown;
  handlers: readonly ComponentWorkbenchPrivateToolHandler[];
  result: Promise<ComponentWorkbenchPrivateTask>;
  recover: () => Promise<ComponentWorkbenchPrivateTask | null>;
  settled: boolean;
  revalidating: Promise<ComponentWorkbenchPrivateTask> | null;
};
type AttachedLoan = {
  scope: ComponentLlmWorkbenchScope;
  registration: ComponentWorkbenchPrivateToolsRegistration;
  handle: PrivateToolLoanHandle | null;
  preparationKey: string;
  cleaning: Promise<void> | null;
  collectRequested: boolean;
  released: boolean;
  finalSnapshot: PrivateToolLoanSnapshot | null;
  releaseLocals: () => void;
  owner: PrivateToolOwner | null;
  unusedReleased: boolean;
  session: SessionObservation;
};

type SessionObservation = {
  registration: ComponentWorkbenchPrivateToolsRegistration;
  interruption: unknown | null;
  listeners: Set<(code: PrivateToolInterruptionCode) => void>;
};

/** One main-window composition owner; component views do not own this lifetime. */
export function createPrivateToolCompositionRuntime(
  ports: PrivateToolCompositionPorts,
) {
  const preparations = new Map<string, Preparation>();
  const loans = new Map<string, AttachedLoan>();
  const moduleLoans = new Map<string, PrivateToolLoanHandle>();
  const moduleAttachments = new Map<
    string,
    Promise<NativeModulePrivateToolLoanReady>
  >();
  const observedSessions = new Map<string, SessionObservation>();
  // Textual IDs cannot let a new facade claim an earlier facade's cached task.
  const scopeTokens = new WeakMap<ComponentLlmWorkbenchScope, number>();
  let nextScopeToken = 0;
  let closed = false;
  const diagnose = (code: string, loanId?: string) => {
    try {
      ports.host.onDiagnostic?.({
        code: PREFIX + code,
        ...(loanId ? { loan_id: loanId } : {}),
      });
    } catch {
      /* Diagnostics never change ownership. */
    }
  };
  const isInterruption = (error: unknown) =>
    error !== null &&
    typeof error === "object" &&
    "code" in error &&
    error.code === "llm.workbench.task_interrupted_by_restart";
  const observeInterruption = (session: SessionObservation, error: unknown) => {
    if (!isInterruption(error) || session.interruption !== null) return;
    session.interruption = error;
    for (const listener of session.listeners) {
      try {
        listener("llm.workbench.task_interrupted_by_restart");
      } catch {
        diagnose("interruption_listener_failed", session.registration.loan_id);
      }
    }
  };
  const nativeStatus = async (
    session: SessionObservation,
  ): Promise<PrivateToolNativeLoanStatus> => {
    if (session.interruption !== null) throw session.interruption;
    try {
      const status = parsePrivateToolLoanStatus(
        await ports.host.readLoanStatus(
          session.registration.caller,
          session.registration.loan_id,
        ),
      );
      if (
        status.loan_id !== session.registration.loan_id ||
        status.declaration_sha256 !==
          session.registration.declaration.declaration_sha256
      )
        throw fault("scope_mismatch");
      return status;
    } catch (error) {
      observeInterruption(session, error);
      throw error;
    }
  };
  const sessionCapabilities = (session: SessionObservation) => ({
    ...(session.registration.captured_owner_resources === undefined
      ? {}
      : {
          capturedOwnerResources: session.registration.captured_owner_resources,
        }),
    verifySession: async () => {
      await nativeStatus(session);
    },
    subscribeInterruption: (
      listener: (code: PrivateToolInterruptionCode) => void,
    ) => {
      session.listeners.add(listener);
      observedSessions.set(session.registration.loan_id, session);
      if (session.interruption !== null) {
        try {
          listener("llm.workbench.task_interrupted_by_restart");
        } catch {
          diagnose(
            "interruption_listener_failed",
            session.registration.loan_id,
          );
        }
      }
      return () => {
        session.listeners.delete(listener);
        if (
          session.listeners.size === 0 &&
          observedSessions.get(session.registration.loan_id) === session
        )
          observedSessions.delete(session.registration.loan_id);
      };
    },
  });
  const listenLoanChanges = ports.host.listenLoanChanges;
  const host = createPrivateToolHostRuntime({
    ...ports.host,
    ...(listenLoanChanges === undefined
      ? {}
      : {
          listenLoanChanges: async (
            listener: (loanId: string) => Promise<void>,
          ) =>
            listenLoanChanges(async (loanId) => {
              await listener(loanId);
              try {
                await collect(loanId);
              } catch (error) {
                const session =
                  loans.get(loanId)?.session ?? observedSessions.get(loanId);
                if (session !== undefined) observeInterruption(session, error);
                diagnose("release_unconfirmed", loanId);
              }
              if (!loans.has(loanId)) {
                const session = observedSessions.get(loanId);
                if (session !== undefined) {
                  try {
                    await nativeStatus(session);
                  } catch {
                    diagnose("status_unavailable", loanId);
                  }
                }
              }
            }),
        }),
    onLoanActivity: (loanId) => {
      try {
        ports.host.onLoanActivity?.(loanId);
      } finally {
        void collect(loanId).catch((error: unknown) => {
          const session =
            loans.get(loanId)?.session ?? observedSessions.get(loanId);
          if (session !== undefined) observeInterruption(session, error);
          diagnose("release_unconfirmed", loanId);
        });
      }
    },
  });
  async function refreshModuleLoan(
    loanId: string,
    handle: PrivateToolLoanHandle,
  ): Promise<PrivateToolLoanSnapshot> {
    const detach = async () => {
      await handle.detach();
      moduleLoans.delete(loanId);
      moduleAttachments.delete(loanId);
    };
    try {
      const status = await handle.refresh();
      if (status.native_phase === "released") await detach();
      return status;
    } catch (error) {
      if (isInterruption(error)) {
        try {
          // Native owns any remaining I/O; never ACK or relabel this as completed.
          await detach();
        } catch {
          // The original activity wakeup retries local disposal after a running handler ends.
          diagnose("release_unconfirmed", loanId);
        }
      }
      throw error;
    }
  }
  async function collect(loanId: string): Promise<void> {
    const moduleHandle = moduleLoans.get(loanId);
    if (moduleHandle !== undefined) {
      await refreshModuleLoan(loanId, moduleHandle);
      return;
    }
    const loan = loans.get(loanId);
    if (loan === undefined || loan.released) return;
    loan.collectRequested = true;
    if (loan.cleaning !== null) return loan.cleaning;
    const cleaning = (async () => {
      do {
        loan.collectRequested = false;
        if (loan.handle === null) {
          if (loan.finalSnapshot === null) {
            await releaseUnused(loan);
            return;
          }
        } else {
          const snapshot = await loan.handle.refresh();
          if (snapshot.native_phase !== "released") continue;
          try {
            await loan.handle.detach();
          } catch (error) {
            if (!loan.collectRequested) throw error;
            continue;
          }
          loan.finalSnapshot = snapshot;
          loan.handle = null;
          loan.releaseLocals();
        }
        if (
          loan.owner !== null &&
          !loan.unusedReleased &&
          (await loan.owner.status()).phase !== "fully_released"
        )
          continue;
        loan.released = true;
        loans.delete(loanId);
        preparations.delete(loan.preparationKey);
      } while (loan.collectRequested && !loan.released);
    })();
    loan.cleaning = cleaning;
    try {
      await cleaning;
    } catch (error) {
      observeInterruption(loan.session, error);
      throw error;
    } finally {
      loan.cleaning = null;
    }
  }
  const attachNativeModuleLoan = (
    loanId: string,
  ): Promise<NativeModulePrivateToolLoanReady> => {
    if (closed || ports.moduleReadonly === undefined)
      return Promise.reject(fault("module_host_unavailable"));
    if (
      !/^[A-Za-z0-9][A-Za-z0-9._:@-]{0,191}$/u.test(loanId) ||
      loans.has(loanId)
    )
      return Promise.reject(fault("scope_mismatch"));
    const existing = moduleAttachments.get(loanId);
    if (existing !== undefined)
      return existing.then(async (ready) => {
        const handle = moduleLoans.get(loanId);
        if (
          handle === undefined ||
          (await refreshModuleLoan(loanId, handle)).native_phase !== "borrowed"
        )
          throw fault("admission_unknown");
        return ready;
      });
    const modulePorts = ports.moduleReadonly;
    const attaching = (async (): Promise<NativeModulePrivateToolLoanReady> => {
      await host.ready;
      const capture = copy(await modulePorts.captureLoan(loanId));
      if (
        !equal(Object.keys(capture).sort(), [
          "registration",
          "worker_module",
        ]) ||
        !equal(Object.keys(capture.registration).sort(), [
          "caller",
          "captured_readonly_inputs",
          "declaration",
          "loan_id",
        ])
      )
        throw fault("scope_mismatch");
      const { registration, worker_module: asset } = capture;
      if (
        registration.loan_id !== loanId ||
        registration.caller.caller_kind !== "module" ||
        asset.owner_kind !== "module_readonly" ||
        asset.module_id !== registration.caller.caller_id ||
        "component_id" in asset ||
        !Array.isArray(registration.captured_readonly_inputs) ||
        !Array.isArray(registration.declaration.bindings) ||
        registration.declaration.bindings.length < 1 ||
        asset.exports.length !== registration.declaration.bindings.length
      )
        throw fault("scope_mismatch");
      const current = parsePrivateToolLoanStatus(
        await ports.host.readLoanStatus(registration.caller, loanId),
      );
      if (
        current.loan_id !== loanId ||
        current.declaration_sha256 !==
          registration.declaration.declaration_sha256 ||
        current.phase !== "borrowed" ||
        current.root !== null ||
        current.attempts.length !== 0
      )
        throw fault("admission_unknown");
      const handle = host.registerLoan({
        loan_id: loanId,
        caller: registration.caller,
        declaration: registration.declaration,
        handlers: registration.declaration.bindings.map((binding) =>
          createPrivateToolWorkerHandler(
            binding,
            asset,
            registration.captured_readonly_inputs,
            modulePorts.execution,
          ),
        ),
      });
      moduleLoans.set(loanId, handle);
      const status = await refreshModuleLoan(loanId, handle);
      if (status.native_phase !== "borrowed") throw fault("admission_unknown");
      return Object.freeze({
        loan_id: loanId,
        declaration_sha256: registration.declaration.declaration_sha256,
        ready: true,
      });
    })();
    moduleAttachments.set(loanId, attaching);
    void attaching.catch(() => {
      // A failed capture is not native revocation. Retain an installed handler until native release.
      if (!moduleLoans.has(loanId)) moduleAttachments.delete(loanId);
    });
    return attaching;
  };
  async function releaseUnused(loan: AttachedLoan): Promise<void> {
    if (loan.released) return;
    // A failed/unknown reply cannot be interpreted as successful revocation.
    const receipt = await ports.releaseUnused(
      loan.scope,
      loan.registration.loan_id,
    );
    if (!equal(receipt, { released: true, loan_id: loan.registration.loan_id }))
      throw fault("release_unconfirmed");
    loan.unusedReleased = true;
    if (loan.handle !== null) await collect(loan.registration.loan_id);
    else {
      loan.released = true;
      loan.releaseLocals();
      loans.delete(loan.registration.loan_id);
      preparations.delete(loan.preparationKey);
    }
  }
  const forScope = (
    scope: ComponentLlmWorkbenchScope,
  ): ComponentWorkbenchPrivateTools => {
    let scopeToken = scopeTokens.get(scope);
    if (scopeToken === undefined) {
      scopeToken = ++nextScopeToken;
      scopeTokens.set(scope, scopeToken);
    }
    const captured = copy(scope);
    const preparationKey = (idempotencyKey: string) =>
      JSON.stringify([
        scopeToken,
        captured.componentId,
        captured.instanceId,
        idempotencyKey,
      ]);
    const scoped: ComponentWorkbenchPrivateTools = Object.freeze({
      prepare: (request: ComponentWorkbenchPrivateToolsPrepareRequest) => {
        if (closed) return Promise.reject(fault("released"));
        // This is a local-only native mechanism, never a visitor fallback.
        if (captured.sourcePersonId !== undefined)
          return Promise.reject(fault("local_caller_required"));
        if (
          ports.worker !== undefined &&
          (typeof request.module_ref !== "string" ||
            Object.hasOwn(request, "handlers"))
        )
          return Promise.reject(fault("worker_module_required"));
        if (ports.worker === undefined && request.module_ref !== undefined)
          return Promise.reject(fault("worker_module_unavailable"));
        if (
          (request.owner_resources !== undefined) !==
          (request.owner_handoff !== undefined)
        )
          return Promise.reject(fault("scope_mismatch"));
        const wireBase = copy({
          caller_idempotency_key: request.caller_idempotency_key,
          ...(request.task_type_id === undefined
            ? {}
            : { task_type_id: request.task_type_id }),
          declaration: request.declaration,
          ...(request.module_ref === undefined
            ? {}
            : { module_ref: request.module_ref }),
          ...(request.resources === undefined
            ? {}
            : { resources: request.resources }),
          ...(request.owner_resources === undefined
            ? {}
            : { owner_resources: request.owner_resources }),
          ...(request.owner_handoff === undefined
            ? {}
            : { owner_handoff: request.owner_handoff }),
        });
        const documentRequests = copy(request.document_resources ?? []);
        const localRequest = copy({
          wire: wireBase,
          documents: documentRequests,
        });
        let wire: ComponentWorkbenchPrivateToolsPrepareWire = wireBase;
        let documents: readonly PrivateToolDocumentHost[] = [];
        const handlers = (request.handlers ?? []).map((handler) =>
          Object.freeze({ ...handler }),
        );
        const declared = wireBase.declaration.packages.flatMap((package_) =>
          package_.tools.map((tool) => ({
            package_id: package_.package_id,
            package_version: package_.package_version,
            handler_ref: tool.handler_ref,
            host_operation: tool.host_operation,
            max_result_bytes: tool.max_result_bytes,
          })),
        );
        // The native owner may use the same Task port, but its draft callback
        // is never declared, prepared or reconstructed by a renderer.
        if (declared.some((binding) => binding.host_operation === "llm.workbench.task_draft.v1"))
          return Promise.reject(fault("task_draft_grant_required"));
        const byKey = new Map<
          string,
          {
            execute: PrivateToolHandler["execute"];
            reconcile: PrivateToolHandler["reconcile"];
          }
        >(
          handlers.map((handler) => [
            handlerKey(handler),
            { execute: handler.execute, reconcile: handler.reconcile },
          ]),
        );
        if (
          byKey.size !== handlers.length ||
          (ports.worker === undefined && declared.length !== handlers.length) ||
          new Set(declared.map(handlerKey)).size !== declared.length ||
          (ports.worker === undefined &&
            declared.some((item) => !byKey.has(handlerKey(item)))) ||
          handlers.some(
            (item) =>
              typeof item.execute !== "function" ||
              (item.reconcile !== undefined &&
                typeof item.reconcile !== "function"),
          )
        )
          return Promise.reject(fault("scope_mismatch"));
        const key = preparationKey(wire.caller_idempotency_key);
        const existing = preparations.get(key);
        if (existing !== undefined) {
          if (
            !equal(existing.scope, captured) ||
            !equal(existing.request, localRequest) ||
            existing.handlers.length !== handlers.length ||
            handlers.some((handler) => {
              const previous = existing.handlers.find(
                (item) => handlerKey(item) === handlerKey(handler),
              );
              return (
                previous?.execute !== handler.execute ||
                previous.reconcile !== handler.reconcile
              );
            })
          )
            return Promise.reject(fault("preparation_conflict"));
          if (!existing.settled) return existing.result;
          if (existing.revalidating !== null) return existing.revalidating;
          const verified = existing.result.then(async (task) => {
            await task.refresh();
            return task;
          });
          existing.revalidating = verified;
          void verified
            .finally(() => {
              existing.revalidating = null;
            })
            .catch(() => undefined);
          return verified;
        }
        let preparedTask: ComponentWorkbenchPrivateTask | null = null;
        let recovering: Promise<ComponentWorkbenchPrivateTask | null> | null =
          null;
        let attempt: ReturnType<
          PrivateToolCompositionPorts["createPreparation"]
        > | null = null;
        const attach = async (
          registrationValue: ComponentWorkbenchPrivateToolsRegistration,
        ) => {
          if (preparedTask !== null) {
            if (preparedTask.loanId !== registrationValue.loan_id)
              throw fault("preparation_conflict");
            return preparedTask;
          }
          const registration = copy(registrationValue);
          const session: SessionObservation = {
            registration,
            interruption: null,
            listeners: new Set(),
          };
          const attached: AttachedLoan = {
            scope: captured,
            registration,
            handle: null,
            preparationKey: key,
            cleaning: null,
            collectRequested: false,
            released: false,
            finalSnapshot: null,
            owner: null,
            unusedReleased: false,
            session,
            releaseLocals: () => {
              byKey.clear();
              handlers.length = 0;
              documents = [];
            },
          };
          if (loans.has(registration.loan_id)) throw fault("loan_conflict");
          loans.set(registration.loan_id, attached);
          try {
            const keys = Object.keys(registration);
            if (
              !keys.every((key) =>
                [
                  "loan_id",
                  "caller",
                  "declaration",
                  "captured_owner_resources",
                ].includes(key),
              ) ||
              !["loan_id", "caller", "declaration"].every((key) =>
                Object.hasOwn(registration, key),
              ) ||
              (registration.captured_owner_resources !== undefined &&
                !isPrivateToolCapturedOwnerResources(
                  registration.captured_owner_resources,
                ))
            )
              throw fault("invalid_owner_resources");
            if (wire.owner_handoff !== undefined) {
              if (ports.owner === undefined)
                throw fault("owner_host_unavailable");
              if (!registration.captured_owner_resources?.length)
                throw fault("owner_resources_unavailable");
              const owner = ports.owner(
                registration.loan_id,
                registration.captured_owner_resources,
              );
              attached.owner = Object.freeze({
                ...owner,
                finish: async (
                  request: Parameters<PrivateToolOwner["finish"]>[0],
                ) => {
                  const receipt = await owner.finish(request);
                  await collect(registration.loan_id);
                  return receipt;
                },
              });
            }
            if (
              registration.caller.caller_kind !== "component" ||
              registration.caller.caller_id !== captured.componentId ||
              registration.caller.instance_id !== captured.instanceId ||
              registration.declaration.caller_idempotency_key !==
                wire.caller_idempotency_key ||
              registration.declaration.bindings.length !== declared.length ||
              registration.declaration.bindings.some((binding) => {
                const item = declared.find(
                  (candidate) => handlerKey(candidate) === handlerKey(binding),
                );
                return (
                  item === undefined ||
                  item.max_result_bytes !== binding.max_result_bytes
                );
              })
            )
              throw fault("scope_mismatch");
            if (ports.worker !== undefined) {
              const asset = await ports.worker.module(registration.loan_id);
              if (
                asset.component_id !== captured.componentId ||
                asset.module_ref !== wire.module_ref ||
                asset.exports.length !==
                  registration.declaration.bindings.length
              )
                throw fault("scope_mismatch");
              const documentRefs = new Set(
                documents.map((item) => item.resource_ref),
              );
              const resources: PrivateToolWorkerResource[] = (
                wire.resources ?? []
              ).map((item) => {
                if (item.operations.includes("delete"))
                  throw fault("scope_mismatch");
                return {
                  resource_ref: item.resource_ref,
                  kind: item.kind,
                  representation: documentRefs.has(item.resource_ref)
                    ? "document"
                    : "files",
                  operations: item.operations as readonly (
                    | "read"
                    | "list"
                    | "atomic_replace"
                  )[],
                };
              });
              for (const binding of registration.declaration.bindings) {
                const handler = ports.worker.createHandler(
                  binding,
                  asset,
                  resources,
                  documents,
                  wire.resources ?? [],
                );
                byKey.set(handlerKey(binding), {
                  execute: handler.execute,
                  reconcile: handler.reconcile,
                });
              }
            }
            attached.handle = host.registerLoan({
              ...registration,
              handlers: registration.declaration.bindings.map(
                (binding: PrivateToolBinding) => {
                  const handler = byKey.get(handlerKey(binding));
                  if (handler === undefined) throw fault("scope_mismatch");
                  return {
                    binding,
                    execute: handler.execute,
                    ...(handler.reconcile === undefined
                      ? {}
                      : { reconcile: handler.reconcile }),
                  };
                },
              ),
            });
          } catch (error) {
            try {
              await releaseUnused(attached);
            } catch {
              diagnose("release_unconfirmed", registration.loan_id);
            }
            throw error;
          }
          const handle = attached.handle;
          let submitted: ComponentWorkbenchPrivateTaskSubmitRequest | null =
            null;
          let response: Promise<ComponentWorkbenchTaskSubmitResponse> | null =
            null;
          preparedTask = Object.freeze({
            loanId: registration.loan_id,
            ...sessionCapabilities(session),
            ...(attached.owner === null ? {} : { owner: attached.owner }),
            submit: (request: ComponentWorkbenchPrivateTaskSubmitRequest) => {
              const immutable = copy(request);
              if (
                immutable.caller_idempotency_key !==
                  wire.caller_idempotency_key ||
                (immutable.task_type_id ?? null) !== (wire.task_type_id ?? null)
              )
                return Promise.reject(fault("scope_mismatch"));
              if (submitted !== null)
                return equal(submitted, immutable) && response !== null
                  ? response
                  : Promise.reject(fault("submission_conflict"));
              if (attached.released) return Promise.reject(fault("released"));
              if (handle.status().native_phase !== "borrowed")
                return Promise.reject(fault("admission_unknown"));
              submitted = immutable;
              response = Promise.resolve().then(() =>
                ports.submit(captured, registration.loan_id, immutable),
              );
              // Retain handlers even on throw: only native proof can settle admission.
              void response
                .finally(() => collect(registration.loan_id))
                .catch(() => undefined);
              return response;
            },
            status: () => attached.finalSnapshot ?? handle.status(),
            refresh: async () => {
              try {
                if (attached.finalSnapshot !== null) {
                  await collect(registration.loan_id);
                  return attached.finalSnapshot;
                }
                const snapshot = await handle.refresh();
                if (snapshot.native_phase === "released")
                  await collect(registration.loan_id);
                return attached.finalSnapshot ?? snapshot;
              } catch (error) {
                observeInterruption(session, error);
                throw error;
              }
            },
            reconcile: handle.reconcile,
            settle: handle.settle,
            releaseUnused: () => releaseUnused(attached),
          });
          const initial = await handle.refresh();
          if (initial.native_phase === "released")
            await collect(registration.loan_id);
          return preparedTask;
        };
        const result = (async () => {
          await host.ready;
          if (documentRequests.length > 0) {
            const resolver = privateToolDocumentScope(scope);
            if (resolver === undefined) throw fault("document_owner_required");
            documents = await resolver(documentRequests);
            const all = [
              ...(wireBase.resources ?? []),
              ...documents.map((item) => ({
                resource_ref: item.resource_ref,
                kind: "directory" as const,
                relative_path: item.relative_path,
                operations: item.operations,
              })),
            ];
            if (
              documents.length !== documentRequests.length ||
              new Set(all.map((item) => item.resource_ref)).size !== all.length
            )
              throw fault("scope_mismatch");
            const path = (value: string) =>
              value.toLowerCase().replaceAll("\\", "/").replace(/\/+$/u, "");
            for (const doc of documents) {
              const root = path(doc.relative_path);
              if (
                all.some(
                  (item) =>
                    item.resource_ref !== doc.resource_ref &&
                    (path(item.relative_path) === root ||
                      path(item.relative_path).startsWith(`${root}/`) ||
                      (item.kind === "directory" &&
                        (path(item.relative_path) === "" ||
                          root.startsWith(`${path(item.relative_path)}/`)))),
                )
              )
                throw fault("document_resource_conflict");
            }
            wire = copy({ ...wireBase, resources: all });
          }
          attempt = ports.createPreparation(captured, wire);
          return attach(await attempt.run());
        })();
        const recover = async () => {
          if (recovering !== null) return recovering;
          // Do not race a live prepare or issue a second preparation on failure.
          try {
            await result;
          } catch {
            /* Query only the original command's same-running-session native receipt. */
          }
          if (attempt === null) throw fault("not_ready");
          recovering = (async () => {
            try {
              const registration = await attempt.recover();
              if (registration === null) return null;
              const existing = loans.get(registration.loan_id);
              const current = await nativeStatus(
                existing?.session ?? {
                  registration,
                  interruption: null,
                  listeners: new Set(),
                },
              );
              if (current.phase === "released") {
                if (current.root !== null || current.attempts.length !== 0)
                  throw fault("invalid_prepare_receipt");
                if (existing !== undefined) await collect(registration.loan_id);
                else {
                  documents = [];
                  byKey.clear();
                  handlers.length = 0;
                  preparations.delete(key);
                }
                throw fault("released");
              }
              if (current.phase !== "borrowed")
                throw fault("admission_unknown");
              return attach(registration);
            } catch (error) {
              const existing = [...loans.values()].find(
                (loan) => loan.preparationKey === key,
              );
              if (existing !== undefined)
                observeInterruption(existing.session, error);
              throw error;
            }
          })();
          try {
            return await recovering;
          } finally {
            recovering = null;
          }
        };
        const preparation: Preparation = {
          scope: captured,
          request: localRequest,
          handlers,
          result,
          recover,
          settled: false,
          revalidating: null,
        };
        preparations.set(key, preparation);
        void result.then(
          () => {
            preparation.settled = true;
          },
          () => {
            preparation.settled = true;
          },
        );
        void result.catch(() => {
          if (attempt === null) {
            // No native prepare was issued: there is no borrowed capability to recover.
            preparations.delete(key);
            documents = [];
            byKey.clear();
            handlers.length = 0;
          }
        });
        return result;
      },
      recoverPrepare: (idempotencyKey: string) => {
        const preparation = preparations.get(preparationKey(idempotencyKey));
        if (preparation === undefined || !equal(preparation.scope, captured))
          return Promise.reject(fault("scope_mismatch"));
        return preparation.recover();
      },
      releaseUnused: (idempotencyKey: string) => {
        const key = preparationKey(idempotencyKey);
        const loan = [...loans.values()].find(
          (candidate) => candidate.preparationKey === key,
        );
        if (loan === undefined || !equal(loan.scope, captured))
          return Promise.reject(fault("scope_mismatch"));
        return releaseUnused(loan);
      },
    });
    documentScopes.set(scoped, scope);
    return scoped;
  };
  return Object.freeze({
    ready: host.ready,
    forScope,
    attachNativeModuleLoan,
    retainedLoanIds: () =>
      Object.freeze([...loans.keys(), ...moduleLoans.keys()]),
    refresh: async (loanId: string) => {
      const moduleHandle = moduleLoans.get(loanId);
      if (moduleHandle !== undefined) {
        return refreshModuleLoan(loanId, moduleHandle);
      }
      const loan = loans.get(loanId);
      if (loan === undefined) throw fault("scope_mismatch");
      if (loan.handle === null) {
        if (loan.finalSnapshot === null) throw fault("scope_mismatch");
        await collect(loanId);
        return loan.finalSnapshot;
      }
      const snapshot = await loan.handle.refresh();
      if (snapshot.native_phase === "released") await collect(loanId);
      return loan.finalSnapshot ?? snapshot;
    },
    dispose: async () => {
      if (
        loans.size !== 0 ||
        preparations.size !== 0 ||
        moduleLoans.size !== 0 ||
        moduleAttachments.size !== 0
      )
        throw fault("active_loans");
      closed = true;
      await host.dispose();
    },
  });
}
