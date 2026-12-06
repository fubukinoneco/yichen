/** Caller-owned handlers only. The desktop composition root supplies every native port. */
export const PRIVATE_TOOL_CALL_EVENT = "yichen://private-tool-call";

export type PrivateToolJson =
  | null
  | boolean
  | number
  | string
  | readonly PrivateToolJson[]
  | { readonly [key: string]: PrivateToolJson };
type JsonObject = { readonly [key: string]: PrivateToolJson };

export type PrivateToolCallerScope = Readonly<{
  owner_person_id: string;
  workspace_id: string;
  caller_kind: "component" | "module" | "workbench_user";
  caller_id: string;
  instance_id: string;
}>;

export type PrivateToolBinding = Readonly<{
  package_id: string;
  package_version: number;
  package_digest: string;
  handler_ref: string;
  host_operation: string;
  max_result_bytes: number;
}>;

export type PrivateToolDeclaration = Readonly<{
  task_port_ref: string;
  caller_idempotency_key: string;
  declaration_sha256: string;
  bindings: readonly PrivateToolBinding[];
}>;

export type PrivateToolRootBinding = Readonly<{
  parent_request_id: string;
  root_execution_id: string;
  public_execution_ref: string;
  external_task_ref: string | null;
}>;

export type PrivateToolTransportRequest = Readonly<{
  schema_version: "1.0";
  operation: "query" | "execute" | "reconcile";
  package_id: string;
  package_version: number;
  package_digest: string;
  handler_ref: string;
  host_operation: string;
  attempt_ref: string;
  idempotency_key: string;
  effect_receipt_ref: string | null;
  current_owner_epoch?: string | null;
  arguments: JsonObject;
  execution_id: string;
  generation: number;
  step_id: string;
  controller_request_sha256: string;
  timeout_ms: number;
  request_sha256: string;
}>;

export type PrivateToolCall = Readonly<{
  loan_id: string;
  request_id: string;
  authority_token: string;
  caller: PrivateToolCallerScope;
  declaration: PrivateToolDeclaration;
  root: PrivateToolRootBinding;
  request: PrivateToolTransportRequest;
}>;

/** The entire existing ToolPackageV2HostResult, not an instance-command ACK. */
export type PrivateToolHostResult = Readonly<{
  attempt_ref: string;
  result_ref: string;
  status: "succeeded" | "failed" | "cancelled" | "outcome_unknown";
  disposition: string;
  executed: boolean | null;
  effect: boolean | null;
  effect_ref?: string | null;
  outcome_known: boolean;
  receipt_ref?: string | null;
  responsibility_receipt_ref?: string | null;
  measurement_responsibility_receipt_ref?: string | null;
  retryable: boolean;
  retry_after_unix_ms?: number | null;
  result: PrivateToolJson;
  cumulative_usage: JsonObject;
  measurement_provenance: readonly JsonObject[];
  error: JsonObject | null;
  completed_at_unix_ms: number;
  canonical_artifact_commits?: readonly JsonObject[];
}>;

export type PrivateToolResultSubmission = Readonly<{
  loan_id: string;
  request_id: string;
  authority_token: string;
  execution_id: string;
  generation: number;
  attempt_ref: string;
  controller_request_sha256: string;
  request_sha256: string;
  result: PrivateToolHostResult;
}>;

export type PrivateToolResultReceipt = Readonly<{
  recorded: boolean;
  duplicate: boolean;
}>;
export type PrivateToolLoanPhase =
  | "borrowed"
  | "admission_pending"
  | "active"
  | "cancelled"
  | "releasing"
  | "release_failed"
  | "released";
export type PrivateToolAttemptIdentity = Omit<
  PrivateToolTransportRequest,
  | "schema_version"
  | "operation"
  | "arguments"
  | "effect_receipt_ref"
  | "timeout_ms"
  | "request_sha256"
  | "current_owner_epoch"
> &
  Readonly<{ current_owner_epoch: string | null }>;

export type PrivateToolNativeLoanStatus = Readonly<{
  loan_id: string;
  declaration_sha256: string;
  phase: PrivateToolLoanPhase;
  root: PrivateToolRootBinding | null;
  attempts: readonly Readonly<{
    identity: PrivateToolAttemptIdentity;
    request_id: string;
    request_sha256: string;
    phase: "pending" | "outcome_unknown" | "completed";
  }>[];
}>;

export type PrivateToolHostDiagnostic = Readonly<{
  code: string;
  loan_id?: string;
  execution_id?: string;
  attempt_ref?: string;
}>;

export type PrivateToolHostPorts = Readonly<{
  listenCalls: (
    listener: (payload: unknown) => Promise<void>,
  ) => Promise<() => void>;
  /** Must verify the complete cached native call and authenticated main-window authority. */
  claimCall: (call: PrivateToolCall) => Promise<unknown>;
  readLoanStatus: (
    scope: PrivateToolCallerScope,
    loanId: string,
  ) => Promise<unknown>;
  /** The scope selects a caller; native must rebuild authority rather than trust this JSON. */
  submitResult: (
    scope: PrivateToolCallerScope,
    submission: PrivateToolResultSubmission,
  ) => Promise<PrivateToolResultReceipt>;
  /** An optional wakeup only. Its payload is never accepted as lifecycle proof. */
  listenLoanChanges?: (
    listener: (loanId: string) => Promise<void>,
  ) => Promise<() => void>;
  /** Cleanup wakeup only; it cannot prove native release or grant authority. */
  onLoanActivity?: (loanId: string) => void;
  onDiagnostic?: (diagnostic: PrivateToolHostDiagnostic) => void;
}>;

export type PrivateToolHandlerContext = Readonly<{ call: PrivateToolCall }>;
export type PrivateToolHandler = Readonly<{
  binding: PrivateToolBinding;
  execute: (
    context: PrivateToolHandlerContext,
  ) => PrivateToolHostResult | Promise<PrivateToolHostResult>;
  /** Read/reconcile the caller's original attempt; this must not repeat its effect. */
  reconcile?: (
    context: PrivateToolHandlerContext &
      Readonly<{
        last_result: PrivateToolHostResult | null;
      }>,
  ) => PrivateToolHostResult | null | Promise<PrivateToolHostResult | null>;
}>;

export type PrivateToolLoanRegistration = Readonly<{
  loan_id: string;
  caller: PrivateToolCallerScope;
  declaration: PrivateToolDeclaration;
  handlers: readonly PrivateToolHandler[];
}>;

export type PrivateToolLoanSnapshot = Readonly<{
  loan_id: string;
  native_phase: PrivateToolLoanPhase | null;
  root: PrivateToolRootBinding | null;
  attempts: readonly Readonly<{
    identity: PrivateToolAttemptIdentity;
    request_id: string;
    request_sha256: string;
    phase: "running" | "outcome_unknown" | "completed";
    delivery: "none" | "pending" | "recorded" | "unknown";
    result: PrivateToolHostResult | null;
    error_code: string | null;
  }>[];
}>;

export type PrivateToolLoanHandle = Readonly<{
  loan_id: string;
  status: () => PrivateToolLoanSnapshot;
  refresh: () => Promise<PrivateToolLoanSnapshot>;
  reconcile: (
    identity: Readonly<{ execution_id: string; attempt_ref: string }>,
  ) => Promise<PrivateToolHostResult | null>;
  /** A late business/measurement receipt is bound to the original complete call. */
  settle: (
    call: PrivateToolCall,
    result: PrivateToolHostResult,
  ) => Promise<PrivateToolResultReceipt>;
  /** Detach is not business completion: native release or observed interruption must precede idle cleanup. */
  detach: () => Promise<void>;
}>;

const PREFIX = "llm.workbench.private_tool.";
function fault(code: string): Error {
  return new Error(PREFIX + code);
}
const ref = (value: unknown): value is string =>
  typeof value === "string" &&
  /^[A-Za-z0-9][A-Za-z0-9._:@-]{0,191}$/u.test(value);
const digest = (value: unknown): value is string =>
  typeof value === "string" && /^[0-9a-f]{64}$/u.test(value);
const positive = (value: unknown): value is number =>
  Number.isSafeInteger(value) && (value as number) > 0;
const natural = (value: unknown): value is number =>
  Number.isSafeInteger(value) && (value as number) >= 0;
const text = (value: unknown, max: number): value is string =>
  typeof value === "string" &&
  value.length > 0 &&
  Array.from(value).length <= max;
const scopeText = (value: unknown): value is string =>
  typeof value === "string" &&
  value.length > 0 &&
  new TextEncoder().encode(value).length <= 512 &&
  Array.from(value).every((character) => {
    const code = character.charCodeAt(0);
    return code > 31 && (code < 127 || code > 159);
  });
function object(value: unknown): Record<string, unknown> | null {
  return value !== null &&
    typeof value === "object" &&
    !Array.isArray(value) &&
    (Object.getPrototypeOf(value) === Object.prototype ||
      Object.getPrototypeOf(value) === null)
    ? (value as Record<string, unknown>)
    : null;
}
function keys(
  value: Record<string, unknown>,
  required: readonly string[],
  optional: readonly string[] = [],
): boolean {
  return (
    required.every((key) => Object.hasOwn(value, key)) &&
    Object.keys(value).every(
      (key) => required.includes(key) || optional.includes(key),
    )
  );
}
function json(
  value: unknown,
  seen = new Set<object>(),
): value is PrivateToolJson {
  if (value === null || typeof value === "string" || typeof value === "boolean")
    return true;
  if (typeof value === "number") return Number.isFinite(value);
  if (typeof value !== "object" || seen.has(value)) return false;
  seen.add(value);
  const valid = Array.isArray(value)
    ? Array.from(value).every((item) => json(item, seen))
    : object(value) !== null &&
      Object.values(value).every((item) => json(item, seen));
  seen.delete(value);
  return valid;
}
function frozen<T>(value: T): T {
  if (typeof value === "object" && value !== null) {
    for (const child of Object.values(value)) frozen(child);
    Object.freeze(value);
  }
  return value;
}
function copy<T>(value: T): T {
  return frozen(structuredClone(value));
}
function equal(left: unknown, right: unknown): boolean {
  if (left === right) return true;
  if (Array.isArray(left) || Array.isArray(right))
    return (
      Array.isArray(left) &&
      Array.isArray(right) &&
      left.length === right.length &&
      left.every((value, index) => equal(value, right[index]))
    );
  const a = object(left),
    b = object(right);
  return (
    a !== null &&
    b !== null &&
    Object.keys(a).length === Object.keys(b).length &&
    Object.keys(a).every(
      (key) => Object.hasOwn(b, key) && equal(a[key], b[key]),
    )
  );
}
function validCaller(value: unknown): value is PrivateToolCallerScope {
  const source = object(value);
  return (
    source !== null &&
    keys(source, [
      "owner_person_id",
      "workspace_id",
      "caller_kind",
      "caller_id",
      "instance_id",
    ]) &&
    ["owner_person_id", "workspace_id", "caller_id", "instance_id"].every(
      (key) => scopeText(source[key]),
    ) &&
    ["component", "module", "workbench_user"].includes(
      source.caller_kind as string,
    )
  );
}
function validRoot(value: unknown): value is PrivateToolRootBinding {
  const source = object(value);
  return (
    source !== null &&
    keys(source, [
      "parent_request_id",
      "root_execution_id",
      "public_execution_ref",
      "external_task_ref",
    ]) &&
    ["parent_request_id", "root_execution_id", "public_execution_ref"].every(
      (key) => scopeText(source[key]),
    ) &&
    (source.external_task_ref === null || scopeText(source.external_task_ref))
  );
}
function validBinding(value: unknown): value is PrivateToolBinding {
  const source = object(value);
  return (
    source !== null &&
    keys(source, [
      "package_id",
      "package_version",
      "package_digest",
      "handler_ref",
      "host_operation",
      "max_result_bytes",
    ]) &&
    ["package_id", "handler_ref", "host_operation"].every((key) =>
      ref(source[key]),
    ) &&
    positive(source.package_version) &&
    digest(source.package_digest) &&
    positive(source.max_result_bytes)
  );
}
function bindingKey(
  binding: Pick<
    PrivateToolBinding,
    | "package_id"
    | "package_version"
    | "package_digest"
    | "handler_ref"
    | "host_operation"
  >,
): string {
  return JSON.stringify([
    binding.package_id,
    binding.package_version,
    binding.package_digest,
    binding.handler_ref,
    binding.host_operation,
  ]);
}
function validDeclaration(value: unknown): value is PrivateToolDeclaration {
  const source = object(value);
  if (
    source === null ||
    !keys(source, [
      "task_port_ref",
      "caller_idempotency_key",
      "declaration_sha256",
      "bindings",
    ]) ||
    typeof source.task_port_ref !== "string" ||
    !/^[A-Za-z0-9][A-Za-z0-9._:@/-]{0,191}$/u.test(source.task_port_ref) ||
    typeof source.caller_idempotency_key !== "string" ||
    !/^[!-~]{1,200}$/u.test(source.caller_idempotency_key) ||
    !digest(source.declaration_sha256) ||
    !Array.isArray(source.bindings) ||
    source.bindings.length === 0 ||
    !source.bindings.every(validBinding)
  )
    return false;
  return (
    new Set(source.bindings.map(bindingKey)).size === source.bindings.length
  );
}
const identityKeys = [
  "package_id",
  "package_version",
  "package_digest",
  "handler_ref",
  "host_operation",
  "attempt_ref",
  "idempotency_key",
  "execution_id",
  "generation",
  "step_id",
  "controller_request_sha256",
] as const;
function validIdentity(source: Record<string, unknown>): boolean {
  return (
    [
      "package_id",
      "handler_ref",
      "host_operation",
      "attempt_ref",
      "execution_id",
      "step_id",
    ].every((key) => ref(source[key])) &&
    positive(source.package_version) &&
    positive(source.generation) &&
    text(source.idempotency_key, 200) &&
    digest(source.package_digest) &&
    digest(source.controller_request_sha256) &&
    (source.current_owner_epoch === null ||
      source.current_owner_epoch === undefined ||
      text(source.current_owner_epoch, 192))
  );
}
function validRequest(value: unknown): value is PrivateToolTransportRequest {
  const source = object(value);
  if (
    source === null ||
    !keys(
      source,
      [
        "schema_version",
        "operation",
        ...identityKeys,
        "effect_receipt_ref",
        "arguments",
        "timeout_ms",
        "request_sha256",
      ],
      ["current_owner_epoch"],
    ) ||
    source.schema_version !== "1.0" ||
    !["query", "execute", "reconcile"].includes(source.operation as string) ||
    !validIdentity(source) ||
    !positive(source.timeout_ms) ||
    source.timeout_ms > 3_600_000 ||
    !digest(source.request_sha256) ||
    object(source.arguments) === null ||
    !json(source.arguments) ||
    !(source.effect_receipt_ref === null || ref(source.effect_receipt_ref))
  )
    return false;
  const execute = source.operation === "execute";
  return (
    (source.current_owner_epoch == null
      ? execute === (source.effect_receipt_ref !== null)
      : source.effect_receipt_ref === null) &&
    (execute || Object.keys(source.arguments as object).length === 0)
  );
}
function parseCall(value: unknown): PrivateToolCall {
  const source = object(value);
  if (
    source === null ||
    !json(source) ||
    !keys(source, [
      "loan_id",
      "request_id",
      "authority_token",
      "caller",
      "declaration",
      "root",
      "request",
    ]) ||
    !ref(source.loan_id) ||
    !ref(source.request_id) ||
    !ref(source.authority_token) ||
    !validCaller(source.caller) ||
    !validDeclaration(source.declaration) ||
    !validRoot(source.root) ||
    !validRequest(source.request)
  )
    throw fault("invalid_request");
  return copy(source as unknown as PrivateToolCall);
}
function identity(
  request: PrivateToolTransportRequest,
): PrivateToolAttemptIdentity {
  return Object.fromEntries([
    ...identityKeys.map((key) => [key, request[key]]),
    ["current_owner_epoch", request.current_owner_epoch ?? null],
  ]) as PrivateToolAttemptIdentity;
}
export function parsePrivateToolLoanStatus(
  value: unknown,
): PrivateToolNativeLoanStatus {
  const source = object(value);
  if (
    source === null ||
    !json(source) ||
    !keys(source, [
      "loan_id",
      "declaration_sha256",
      "phase",
      "root",
      "attempts",
    ]) ||
    !ref(source.loan_id) ||
    !digest(source.declaration_sha256) ||
    ![
      "borrowed",
      "admission_pending",
      "active",
      "cancelled",
      "releasing",
      "release_failed",
      "released",
    ].includes(source.phase as string) ||
    !(source.root === null || validRoot(source.root)) ||
    !Array.isArray(source.attempts) ||
    !source.attempts.every((item) => {
      const attempt = object(item),
        scope = object(attempt?.identity);
      return (
        attempt !== null &&
        scope !== null &&
        keys(attempt, ["identity", "request_id", "request_sha256", "phase"]) &&
        keys(scope, [...identityKeys, "current_owner_epoch"]) &&
        validIdentity(scope) &&
        ref(attempt.request_id) &&
        digest(attempt.request_sha256) &&
        ["pending", "outcome_unknown", "completed"].includes(
          attempt.phase as string,
        )
      );
    })
  )
    throw fault("invalid_status");
  const attempts = source.attempts as PrivateToolNativeLoanStatus["attempts"];
  if (
    new Set(attempts.map((item) => attemptKey(item.identity))).size !==
    attempts.length
  )
    throw fault("invalid_status");
  return copy(source as unknown as PrivateToolNativeLoanStatus);
}
function parseResult(
  value: unknown,
  call: PrivateToolCall,
  maxBytes: number,
): PrivateToolHostResult {
  const source = object(value);
  const required = [
    "attempt_ref",
    "result_ref",
    "status",
    "disposition",
    "executed",
    "effect",
    "outcome_known",
    "retryable",
    "result",
    "cumulative_usage",
    "measurement_provenance",
    "error",
    "completed_at_unix_ms",
  ];
  const optional = [
    "effect_ref",
    "receipt_ref",
    "responsibility_receipt_ref",
    "measurement_responsibility_receipt_ref",
    "retry_after_unix_ms",
    "canonical_artifact_commits",
  ];
  if (
    source === null ||
    !json(source) ||
    !keys(source, required, optional) ||
    source.attempt_ref !== call.request.attempt_ref ||
    !text(source.result_ref, 192) ||
    !text(source.disposition, 192) ||
    !["succeeded", "failed", "cancelled", "outcome_unknown"].includes(
      source.status as string,
    ) ||
    !(source.executed === null || typeof source.executed === "boolean") ||
    !(source.effect === null || typeof source.effect === "boolean") ||
    typeof source.outcome_known !== "boolean" ||
    typeof source.retryable !== "boolean" ||
    !natural(source.completed_at_unix_ms) ||
    object(source.cumulative_usage) === null ||
    !Array.isArray(source.measurement_provenance) ||
    source.measurement_provenance.length < 1 ||
    source.measurement_provenance.length > 16 ||
    !source.measurement_provenance.every((item) => object(item) !== null) ||
    !(source.error === null || object(source.error) !== null) ||
    ![
      "effect_ref",
      "receipt_ref",
      "responsibility_receipt_ref",
      "measurement_responsibility_receipt_ref",
    ].every((key) => source[key] == null || text(source[key], 192)) ||
    !(
      source.retry_after_unix_ms == null || natural(source.retry_after_unix_ms)
    ) ||
    (source.canonical_artifact_commits !== undefined &&
      (!Array.isArray(source.canonical_artifact_commits) ||
        source.canonical_artifact_commits.length > 16 ||
        !source.canonical_artifact_commits.every(
          (item) => object(item) !== null,
        )))
  )
    throw fault("invalid_result");
  if (new TextEncoder().encode(JSON.stringify(source)).length > maxBytes)
    throw fault("result_too_large");
  // Canonical digests and business/measurement semantics remain with the existing native/Python contracts.
  return copy(source as unknown as PrivateToolHostResult);
}
const frameworkMeasurements = [
  "wall_time_ms",
  "active_time_ms",
  "tool_cost_units",
  "search_queries",
  "page_reads",
  "site_rate_units",
  "model_retries",
  "tool_retries",
  "protocol_corrections",
  "main_lease_ms",
  "child_lease_ms",
  "artifact_bytes",
  "model_projection_bytes",
  "ui_projection_bytes",
  "step_working_set_bytes",
  "database_write_bytes",
] as const;
function unresolved(result: PrivateToolHostResult): boolean {
  return (
    !result.outcome_known ||
    frameworkMeasurements.some(
      (key) => object(result.cumulative_usage[key])?.state !== "known",
    )
  );
}
function attemptKey(
  value: Readonly<{ execution_id: string; attempt_ref: string }>,
): string {
  return JSON.stringify([value.execution_id, value.attempt_ref]);
}

type Attempt = {
  call: PrivateToolCall;
  handler: PrivateToolHandler;
  result: PrivateToolHostResult | null;
  phase: "running" | "outcome_unknown" | "completed";
  delivery: "none" | "pending" | "recorded" | "unknown";
  error: string | null;
  running: boolean;
  reconciling: Promise<PrivateToolHostResult | null> | null;
  deliveryQueue: Promise<unknown>;
};
type Loan = {
  registration: Omit<PrivateToolLoanRegistration, "handlers">;
  handlers: Map<string, PrivateToolHandler>;
  native: PrivateToolNativeLoanStatus | null;
  root: PrivateToolRootBinding | null;
  stopped: boolean;
  detached: boolean;
  interruption: unknown | null;
  attempts: Map<string, Attempt>;
};

// Native claims are read-only; a remounted JS host must not acquire a second handler owner.
const attachedLoans = new Set<string>();

export function createPrivateToolHostRuntime(
  ports: PrivateToolHostPorts,
): Readonly<{
  ready: Promise<void>;
  registerLoan: (
    registration: PrivateToolLoanRegistration,
  ) => PrivateToolLoanHandle;
  dispose: () => Promise<void>;
}> {
  let started = false,
    closed = false;
  const loans = new Map<string, Loan>(),
    stops: (() => void)[] = [];
  const diagnose = (code: string, call?: PrivateToolCall) => {
    try {
      ports.onDiagnostic?.({
        code: PREFIX + code,
        ...(call
          ? {
              loan_id: call.loan_id,
              execution_id: call.request.execution_id,
              attempt_ref: call.request.attempt_ref,
            }
          : {}),
      });
    } catch {
      /* A diagnostic consumer cannot change execution or receipt ownership. */
    }
  };
  const activity = (loan: Loan) => {
    try {
      ports.onLoanActivity?.(loan.registration.loan_id);
    } catch {
      diagnose("activity_consumer_failed");
    }
  };
  const assertAttached = (loan: Loan) => {
    if (loan.detached || closed) throw fault("released");
    if (loan.interruption !== null) throw loan.interruption;
  };
  const capture = (loan: Loan): PrivateToolLoanSnapshot =>
    copy({
      loan_id: loan.registration.loan_id,
      native_phase: loan.native?.phase ?? null,
      root: loan.root,
      attempts: [...loan.attempts.values()].map((attempt) => ({
        identity: identity(attempt.call.request),
        request_id: attempt.call.request_id,
        request_sha256: attempt.call.request.request_sha256,
        phase: attempt.phase,
        delivery: attempt.delivery,
        result: attempt.result,
        error_code: attempt.error,
      })),
    });
  const refresh = async (loan: Loan) => {
    assertAttached(loan);
    let rawStatus: unknown;
    try {
      rawStatus = await ports.readLoanStatus(
        loan.registration.caller,
        loan.registration.loan_id,
      );
    } catch (error) {
      if (
        error !== null &&
        typeof error === "object" &&
        "code" in error &&
        error.code === "llm.workbench.task_interrupted_by_restart"
      ) {
        // Only the native status port can establish this, never a tool result or wakeup.
        loan.interruption = error;
        loan.stopped = true;
      }
      throw error;
    }
    assertAttached(loan);
    const status = parsePrivateToolLoanStatus(rawStatus);
    if (
      status.loan_id !== loan.registration.loan_id ||
      status.declaration_sha256 !==
        loan.registration.declaration.declaration_sha256 ||
      (loan.root !== null && !equal(loan.root, status.root))
    )
      throw fault("scope_mismatch");
    if (status.root !== null) loan.root = status.root;
    if (!["borrowed", "admission_pending", "active"].includes(status.phase))
      loan.stopped = true;
    // A delayed status response must never reopen a cancelled or released loan.
    if (loan.native?.phase !== "released") loan.native = status;
    return status;
  };
  const requireCall = async (loan: Loan, call: PrivateToolCall) => {
    if (
      loan.registration.loan_id !== call.loan_id ||
      !equal(loan.registration.caller, call.caller) ||
      !equal(loan.registration.declaration, call.declaration)
    )
      throw fault("scope_mismatch");
    const proof = await ports.claimCall(call);
    if (!equal(proof, { authorized: true })) throw fault("authority_invalid");
    const status = await refresh(loan);
    const pending = status.attempts.find(
      (attempt) => attemptKey(attempt.identity) === attemptKey(call.request),
    );
    if (
      loan.native?.phase === "released" ||
      !["active", "cancelled"].includes(status.phase) ||
      !equal(status.root, call.root) ||
      pending === undefined ||
      !equal(pending.identity, identity(call.request)) ||
      pending.request_id !== call.request_id ||
      pending.request_sha256 !== call.request.request_sha256
    )
      throw fault("scope_mismatch");
    return status;
  };
  const deliver = (
    loan: Loan,
    attempt: Attempt,
    result: PrivateToolHostResult,
  ): Promise<PrivateToolResultReceipt> => {
    const operation = attempt.deliveryQueue.then(async () => {
      assertAttached(loan);
      attempt.delivery = "pending";
      try {
        const call = attempt.call,
          request = call.request;
        const receipt = await ports.submitResult(loan.registration.caller, {
          loan_id: call.loan_id,
          request_id: call.request_id,
          authority_token: call.authority_token,
          execution_id: request.execution_id,
          generation: request.generation,
          attempt_ref: request.attempt_ref,
          controller_request_sha256: request.controller_request_sha256,
          request_sha256: request.request_sha256,
          result,
        });
        if (
          !equal(receipt, { recorded: true, duplicate: receipt?.duplicate }) ||
          typeof receipt?.duplicate !== "boolean"
        )
          throw fault("invalid_receipt");
        if (equal(attempt.result, result)) attempt.delivery = "recorded";
        attempt.error = null;
        return copy(receipt);
      } catch (error) {
        attempt.delivery = "unknown";
        attempt.error = `${PREFIX}receipt_unknown`;
        throw error;
      }
    });
    attempt.deliveryQueue = operation.catch(() => undefined);
    return operation;
  };
  const settle = async (
    loan: Loan,
    call: PrivateToolCall,
    value: PrivateToolHostResult,
  ) => {
    assertAttached(loan);
    const attempt = loan.attempts.get(attemptKey(call.request));
    if (attempt === undefined || !equal(attempt.call, call))
      throw fault("scope_mismatch");
    const result = parseResult(
      value,
      attempt.call,
      attempt.handler.binding.max_result_bytes,
    );
    if (
      attempt.result !== null &&
      attempt.delivery === "recorded" &&
      !unresolved(attempt.result) &&
      !equal(attempt.result, result)
    )
      throw fault("attempt_conflict");
    attempt.result = result;
    attempt.phase = unresolved(result) ? "outcome_unknown" : "completed";
    try {
      return await deliver(loan, attempt, result);
    } finally {
      activity(loan);
    }
  };
  const receive = async (payload: unknown) => {
    let call: PrivateToolCall | undefined;
    try {
      if (closed) return;
      call = parseCall(payload);
      const loan = loans.get(call.loan_id);
      if (loan === undefined) throw fault("unregistered_loan");
      if (call.request.operation !== "execute")
        throw fault("invalid_operation");
      const key = attemptKey(call.request);
      const existing = loan.attempts.get(key);
      if (existing !== undefined && !equal(existing.call, call))
        throw fault("attempt_conflict");
      const status = await requireCall(loan, call);
      const previous = loan.attempts.get(key);
      if (previous !== undefined) {
        if (!equal(previous.call, call)) throw fault("attempt_conflict");
        if (previous.result !== null && previous.delivery === "unknown")
          await deliver(loan, previous, previous.result);
        return;
      }
      const handler = loan.handlers.get(bindingKey(call.request));
      if (handler === undefined) throw fault("scope_mismatch");
      const executable =
        status.phase === "active" &&
        !loan.stopped &&
        status.attempts.some(
          (attempt) =>
            attemptKey(attempt.identity) === key && attempt.phase === "pending",
        );
      const attempt: Attempt = {
        call,
        handler,
        result: null,
        phase: executable ? "running" : "outcome_unknown",
        delivery: "none",
        error: null,
        running: executable,
        reconciling: null,
        deliveryQueue: Promise.resolve(),
      };
      loan.attempts.set(key, attempt);
      if (!executable) {
        diagnose("outcome_unknown", call);
        return;
      }
      try {
        await settle(loan, call, await handler.execute({ call }));
      } catch (error) {
        if (attempt.result === null) {
          attempt.phase = "outcome_unknown";
          attempt.error = `${PREFIX}handler_outcome_unknown`;
        }
        throw error;
      } finally {
        attempt.running = false;
        activity(loan);
      }
    } catch (error) {
      const code =
        error instanceof Error && error.message.startsWith(PREFIX)
          ? error.message.slice(PREFIX.length)
          : "handler_outcome_unknown";
      diagnose(code, call);
    }
  };
  const wake = async (loanId: string) => {
    const loan = loans.get(loanId);
    if (loan === undefined || closed) return;
    try {
      await refresh(loan);
    } catch {
      diagnose("status_unavailable");
    }
  };
  const listen = [Promise.resolve().then(() => ports.listenCalls(receive))];
  const listenChanges = ports.listenLoanChanges;
  if (listenChanges)
    listen.push(Promise.resolve().then(() => listenChanges(wake)));
  const ready = Promise.allSettled(listen).then((results) => {
    const failure = results.find((result) => result.status === "rejected");
    for (const result of results)
      if (result.status === "fulfilled") {
        if (closed || failure) {
          try {
            result.value();
          } catch {
            diagnose("unlisten_failed");
          }
        } else stops.push(result.value);
      }
    if (failure?.status === "rejected") throw failure.reason;
    started = true;
  });
  const registerLoan = (
    registration: PrivateToolLoanRegistration,
  ): PrivateToolLoanHandle => {
    if (closed) throw fault("released");
    if (!started) throw fault("not_ready");
    if (
      !ref(registration.loan_id) ||
      !validCaller(registration.caller) ||
      !validDeclaration(registration.declaration) ||
      !Array.isArray(registration.handlers) ||
      registration.handlers.length !==
        registration.declaration.bindings.length ||
      registration.handlers.some(
        (handler) =>
          !validBinding(handler.binding) ||
          typeof handler.execute !== "function" ||
          (handler.reconcile !== undefined &&
            typeof handler.reconcile !== "function"),
      )
    )
      throw fault("invalid_request");
    if (attachedLoans.has(registration.loan_id)) throw fault("loan_conflict");
    const handlers = new Map(
      registration.handlers.map((handler) => [
        bindingKey(handler.binding),
        {
          ...handler,
          binding: copy(handler.binding),
        },
      ]),
    );
    if (
      handlers.size !== registration.declaration.bindings.length ||
      registration.declaration.bindings.some(
        (binding) =>
          !equal(handlers.get(bindingKey(binding))?.binding, binding),
      )
    )
      throw fault("scope_mismatch");
    const loan: Loan = {
      registration: copy({
        loan_id: registration.loan_id,
        caller: registration.caller,
        declaration: registration.declaration,
      }),
      handlers,
      native: null,
      root: null,
      stopped: false,
      detached: false,
      interruption: null,
      attempts: new Map(),
    };
    attachedLoans.add(registration.loan_id);
    loans.set(registration.loan_id, loan);
    return Object.freeze({
      loan_id: registration.loan_id,
      status: () => capture(loan),
      refresh: async () => {
        await refresh(loan);
        return capture(loan);
      },
      settle: async (call: PrivateToolCall, result: PrivateToolHostResult) => {
        const parsed = parseCall(call);
        await requireCall(loan, parsed);
        return settle(loan, parsed, result);
      },
      reconcile: async (
        scope: Readonly<{ execution_id: string; attempt_ref: string }>,
      ) => {
        assertAttached(loan);
        const attempt = loan.attempts.get(attemptKey(scope));
        if (attempt === undefined) throw fault("attempt_absent");
        if (attempt.running) throw fault("attempt_in_progress");
        if (attempt.reconciling !== null) return attempt.reconciling;
        const operation = (async () => {
          await requireCall(loan, attempt.call);
          if (attempt.result !== null && !unresolved(attempt.result)) {
            if (attempt.delivery === "unknown")
              await deliver(loan, attempt, attempt.result);
            return attempt.result;
          }
          if (!attempt.handler.reconcile) return attempt.result;
          const result = await attempt.handler.reconcile({
            call: attempt.call,
            last_result: attempt.result,
          });
          if (result !== null) await settle(loan, attempt.call, result);
          return attempt.result;
        })();
        attempt.reconciling = operation;
        try {
          return await operation;
        } finally {
          attempt.reconciling = null;
          activity(loan);
        }
      },
      detach: async () => {
        if (loan.detached) return;
        if (loan.interruption === null) {
          try {
            await refresh(loan);
          } catch (error) {
            if (loan.interruption === null) throw error;
          }
        }
        if (
          (loan.interruption === null && loan.native?.phase !== "released") ||
          [...loan.attempts.values()].some(
            (attempt) =>
              attempt.running ||
              attempt.reconciling !== null ||
              attempt.delivery === "pending",
          )
        )
          throw fault("release_unconfirmed");
        loan.detached = true;
        loan.handlers.clear();
        loan.attempts.clear();
        loans.delete(loan.registration.loan_id);
        attachedLoans.delete(loan.registration.loan_id);
      },
    });
  };
  return Object.freeze({
    ready,
    registerLoan,
    dispose: async () => {
      if (loans.size !== 0) throw fault("active_loans");
      closed = true;
      await ready.catch(() => undefined);
      for (const stop of stops.splice(0)) {
        try {
          stop();
        } catch {
          diagnose("unlisten_failed");
        }
      }
    },
  });
}
