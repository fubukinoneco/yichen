import type {
  PrivateToolBinding,
  PrivateToolCall,
  PrivateToolHandler,
  PrivateToolHandlerContext,
  PrivateToolHostResult,
  PrivateToolJson,
} from "../../platform/private-tool-host-runtime.js";

type JsonObject = { readonly [key: string]: PrivateToolJson };

export type PrivateToolDomainError = Readonly<{
  code: string;
  message: string;
  retryable: boolean;
  details: JsonObject;
  cause_ref: string | null;
}>;

/** Domain facts only. Native owns execution, effect, authority and measurement. */
export type PrivateToolDomainOutcome = Readonly<{
  status: "succeeded" | "failed" | "cancelled" | "outcome_unknown";
  disposition: string;
  retryable: boolean;
  retry_after_unix_ms: number | null;
  result: PrivateToolJson;
  error: PrivateToolDomainError | null;
}>;

export type PrivateToolDomainHandler = Readonly<{
  execute: (
    context: PrivateToolHandlerContext,
  ) => PrivateToolDomainOutcome | Promise<PrivateToolDomainOutcome>;
  /** Read original domain evidence only; never repeat the original mutation. */
  reconcile?: (
    context: PrivateToolHandlerContext &
      Readonly<{ last_result: PrivateToolHostResult | null }>,
  ) =>
    | PrivateToolDomainOutcome
    | null
    | Promise<PrivateToolDomainOutcome | null>;
}>;

export type PrivateToolMeasuredHostFields = Readonly<{
  attempt_ref: string;
  result_ref: string;
  status: PrivateToolHostResult["status"];
  executed: boolean | null;
  effect: boolean | null;
  effect_ref: string | null;
  outcome_known: boolean;
  receipt_ref: string;
  responsibility_receipt_ref: string | null;
  measurement_responsibility_receipt_ref: string | null;
  cumulative_usage: JsonObject;
  measurement_provenance: readonly JsonObject[];
  completed_at_unix_ms: number;
}>;

export type PrivateToolMeasurementReceipt = Readonly<{
  schema_version: "1.0";
  call: PrivateToolCall;
  domain: PrivateToolDomainOutcome;
  host: PrivateToolMeasuredHostFields;
}>;

/** Supplied by the authenticated desktop composition, never by a domain tool. */
export type PrivateToolMeasurementPorts = Readonly<{
  begin: (call: PrivateToolCall) => Promise<unknown>;
  complete: (
    call: PrivateToolCall,
    domain: PrivateToolDomainOutcome,
  ) => Promise<unknown>;
  reconcile: (call: PrivateToolCall) => Promise<unknown>;
}>;

const PREFIX = "llm.workbench.private_tool.";
const AUTHORITY = "host:private-tools.native-json.v1";
const frameworkDimensions = [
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
const providerDimensions = [
  "input_tokens",
  "output_tokens",
  "context_resident_tokens",
  "total_tokens",
  "model_cost_microunits",
] as const;
const domainKeys = [
  "status",
  "disposition",
  "retryable",
  "retry_after_unix_ms",
  "result",
  "error",
] as const;
const hostKeys = [
  "attempt_ref",
  "result_ref",
  "status",
  "executed",
  "effect",
  "effect_ref",
  "outcome_known",
  "receipt_ref",
  "responsibility_receipt_ref",
  "measurement_responsibility_receipt_ref",
  "cumulative_usage",
  "measurement_provenance",
  "completed_at_unix_ms",
] as const;

function fault(code: string): Error {
  return new Error(PREFIX + code);
}
function object(value: unknown): Record<string, unknown> | null {
  if (
    value === null ||
    typeof value !== "object" ||
    Array.isArray(value) ||
    ![Object.prototype, null].includes(Object.getPrototypeOf(value)) ||
    Object.getOwnPropertySymbols(value).length !== 0 ||
    Object.values(Object.getOwnPropertyDescriptors(value)).some(
      (descriptor) => !Object.hasOwn(descriptor, "value"),
    )
  )
    return null;
  return value as Record<string, unknown>;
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
function json(value: unknown, seen = new Set<object>()): boolean {
  if (value === null || typeof value === "string" || typeof value === "boolean")
    return true;
  if (typeof value === "number") return Number.isFinite(value);
  if (typeof value !== "object" || seen.has(value)) return false;
  seen.add(value);
  const valid = Array.isArray(value)
    ? Array.from(value).every((child) => json(child, seen))
    : object(value) !== null &&
      Object.values(value).every((child) => json(child, seen));
  seen.delete(value);
  return valid;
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
  const a = object(left);
  const b = object(right);
  return (
    a !== null &&
    b !== null &&
    Object.keys(a).length === Object.keys(b).length &&
    Object.keys(a).every(
      (key) => Object.hasOwn(b, key) && equal(a[key], b[key]),
    )
  );
}
function freeze<T>(value: T): T {
  if (value !== null && typeof value === "object") {
    for (const child of Object.values(value)) freeze(child);
    Object.freeze(value);
  }
  return value;
}
function copy<T>(value: T): T {
  return freeze(structuredClone(value));
}
function text(value: unknown, max = 192): value is string {
  return (
    typeof value === "string" &&
    value.length > 0 &&
    Array.from(value).length <= max
  );
}
function natural(value: unknown): value is number {
  return Number.isSafeInteger(value) && (value as number) >= 0;
}
function digest(value: unknown): boolean {
  return typeof value === "string" && /^[0-9a-f]{64}$/u.test(value);
}
function nullableRef(value: unknown): boolean {
  return value === null || text(value);
}
function parseDomain(value: unknown): PrivateToolDomainOutcome {
  const domain = object(value);
  const error = object(domain?.error);
  if (
    domain === null ||
    !json(domain) ||
    !keys(domain, domainKeys) ||
    !["succeeded", "failed", "cancelled", "outcome_unknown"].includes(
      domain.status as string,
    ) ||
    !text(domain.disposition) ||
    typeof domain.retryable !== "boolean" ||
    !(
      domain.retry_after_unix_ms === null || natural(domain.retry_after_unix_ms)
    ) ||
    (domain.status === "succeeded" &&
      ![
        "applied",
        "replayed",
        "validation_failed",
        "revision_conflict",
      ].includes(domain.disposition)) ||
    Object.hasOwn(
      object(domain.result) ?? {},
      "workbench_canonical_artifacts",
    ) ||
    !(
      domain.error === null ||
      (error !== null &&
        keys(error, ["code", "message", "retryable", "details", "cause_ref"]) &&
        text(error.code) &&
        text(error.message, 8192) &&
        typeof error.retryable === "boolean" &&
        object(error.details) !== null &&
        nullableRef(error.cause_ref))
    )
  )
    throw fault("invalid_domain_result");
  return copy(domain as PrivateToolDomainOutcome);
}
function measurement(value: unknown, provider: boolean): boolean {
  const source = object(value);
  return (
    source !== null &&
    keys(source, ["state"], ["value"]) &&
    (source.state === "known"
      ? natural(source.value)
      : (source.state === "unknown" ||
          (provider && source.state === "unreported")) &&
        (source.value === null || source.value === undefined))
  );
}
function parseReceipt(
  value: unknown,
  call: PrivateToolCall,
  expectedDomain?: PrivateToolDomainOutcome,
): PrivateToolMeasurementReceipt {
  const receipt = object(value);
  const host = object(receipt?.host);
  const usage = object(host?.cumulative_usage);
  if (
    receipt === null ||
    !json(receipt) ||
    !keys(receipt, ["schema_version", "call", "domain", "host"]) ||
    receipt.schema_version !== "1.0" ||
    !equal(receipt.call, call)
  )
    throw fault("measurement_scope_mismatch");
  const domain = parseDomain(receipt.domain);
  if (expectedDomain !== undefined && !equal(expectedDomain, domain))
    throw fault("measurement_domain_mismatch");
  if (
    host === null ||
    !keys(host, hostKeys) ||
    host.attempt_ref !== call.request.attempt_ref ||
    !text(host.result_ref) ||
    !text(host.receipt_ref) ||
    !natural(host.completed_at_unix_ms) ||
    !nullableRef(host.effect_ref) ||
    !nullableRef(host.responsibility_receipt_ref) ||
    !nullableRef(host.measurement_responsibility_receipt_ref) ||
    typeof host.outcome_known !== "boolean" ||
    usage === null ||
    !keys(usage, frameworkDimensions, providerDimensions) ||
    !frameworkDimensions.every((key) => measurement(usage[key], false)) ||
    !providerDimensions.every(
      (key) => usage[key] === undefined || measurement(usage[key], true),
    ) ||
    !Array.isArray(host.measurement_provenance) ||
    host.measurement_provenance.length < 1 ||
    host.measurement_provenance.length > 16 ||
    !host.measurement_provenance.every((value) => {
      const source = object(value);
      return (
        source !== null &&
        keys(source, [
          "schema_version",
          "authority_ref",
          "source_kind",
          "source_receipt_ref",
          "source_receipt_sha256",
          "attempt_ref",
          "generation",
          "method_ref",
          "measured_at_unix_ms",
          "cumulative",
          "provenance_sha256",
        ]) &&
        source.schema_version === "1.0" &&
        source.authority_ref === AUTHORITY &&
        source.source_kind === "package_host_receipt" &&
        source.source_receipt_ref === host.receipt_ref &&
        digest(source.source_receipt_sha256) &&
        source.attempt_ref === call.request.attempt_ref &&
        source.generation === call.request.generation &&
        (source.method_ref === "private-tools.native-user-data.logical.v1" ||
          source.method_ref === "private-tools.native-observed-io.partial.v1" ||
          (source.method_ref === "private-tools.native-readonly-input.logical.v1" &&
            call.caller.caller_kind === "module" &&
            host.effect !== true &&
            object(usage.database_write_bytes)?.state === "known" &&
            object(usage.database_write_bytes)?.value === 0)) &&
        source.measured_at_unix_ms === host.completed_at_unix_ms &&
        source.cumulative === true &&
        digest(source.provenance_sha256)
      );
    })
  )
    throw fault("invalid_measurement_receipt");
  const unknownMeasurement = frameworkDimensions.some(
    (key) => object(usage[key])?.state === "unknown",
  );
  if (
    unknownMeasurement !==
    (host.measurement_responsibility_receipt_ref !== null)
  )
    throw fault("measurement_responsibility_mismatch");
  if (host.outcome_known) {
    if (
      host.status !== domain.status ||
      host.status === "outcome_unknown" ||
      host.executed !== true ||
      typeof host.effect !== "boolean" ||
      (host.effect ? host.effect_ref === null : host.effect_ref !== null) ||
      host.responsibility_receipt_ref !== null ||
      (["validation_failed", "revision_conflict"].includes(
        domain.disposition,
      ) &&
        host.effect)
    )
      throw fault("measurement_effect_mismatch");
  } else if (
    host.status !== "outcome_unknown" ||
    host.executed !== null ||
    host.effect !== null ||
    host.effect_ref !== null ||
    host.responsibility_receipt_ref !== host.receipt_ref ||
    host.measurement_responsibility_receipt_ref !== host.receipt_ref
  )
    throw fault("measurement_responsibility_mismatch");
  // The original Python contracts verify canonical provenance digests. This
  // adapter neither invents a serializer nor turns a digest into authority.
  return copy(receipt as unknown as PrivateToolMeasurementReceipt);
}

function requireBinding(
  call: PrivateToolCall,
  binding: PrivateToolBinding,
): void {
  if (
    !json(call) ||
    call.request.operation !== "execute" ||
    ![
      "package_id",
      "package_version",
      "package_digest",
      "handler_ref",
      "host_operation",
    ].every((key) =>
      equal(
        call.request[key as keyof typeof call.request],
        binding[key as keyof PrivateToolBinding],
      ),
    ) ||
    !call.declaration.bindings.some((declared) => equal(declared, binding))
  )
    throw fault("measurement_scope_mismatch");
}

/** Merge only the original domain result and its native full-call receipt. */
export function assemblePrivateToolHostResult(
  call: PrivateToolCall,
  domain: PrivateToolDomainOutcome,
  receipt: unknown,
): PrivateToolHostResult {
  const measured = parseReceipt(receipt, call, parseDomain(domain));
  return copy({ ...measured.domain, ...measured.host });
}

function receiptResult(
  receipt: unknown,
  call: PrivateToolCall,
): PrivateToolHostResult {
  const measured = parseReceipt(receipt, call);
  return copy({ ...measured.domain, ...measured.host });
}
function unresolved(result: PrivateToolHostResult): boolean {
  return (
    !result.outcome_known ||
    frameworkDimensions.some(
      (key) => object(result.cumulative_usage[key])?.state !== "known",
    )
  );
}

/** Existing host runtime still owns registration, delivery ACKs and dedup. */
export function createMeasuredPrivateToolHandler(
  binding: PrivateToolBinding,
  domain: PrivateToolDomainHandler,
  ports: PrivateToolMeasurementPorts,
): PrivateToolHandler {
  return Object.freeze({
    binding: copy(binding),
    execute: async ({ call }: PrivateToolHandlerContext) => {
      requireBinding(call, binding);
      const begun = object(await ports.begin(call));
      if (begun?.state === "completed" && keys(begun, ["state", "receipt"]))
        return receiptResult(begun.receipt, call);
      if (begun?.state === "pending" && keys(begun, ["state"]))
        throw fault("measurement_in_progress");
      if (begun?.state !== "started" || !keys(begun, ["state"]))
        throw fault("invalid_measurement_receipt");
      const outcome = parseDomain(await domain.execute({ call }));
      return assemblePrivateToolHostResult(
        call,
        outcome,
        await ports.complete(call, outcome),
      );
    },
    reconcile: async (context) => {
      const { call } = context;
      requireBinding(call, binding);
      const receipt = await ports.reconcile(call);
      const result = receipt === null ? null : receiptResult(receipt, call);
      if (result !== null && !unresolved(result)) return result;
      if (domain.reconcile === undefined) return result;
      const outcome = await domain.reconcile({
        call,
        last_result: result ?? context.last_result,
      });
      if (outcome === null) return result;
      const parsed = parseDomain(outcome);
      return assemblePrivateToolHostResult(
        call,
        parsed,
        await ports.complete(call, parsed),
      );
    },
  });
}
