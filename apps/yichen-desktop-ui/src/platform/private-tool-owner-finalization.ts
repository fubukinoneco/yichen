import type {
  ComponentWorkbenchTerminalReportAckRequest,
  ComponentWorkbenchTerminalReportAckResponse,
} from "./component-llm-workbench-runtime.js";
import type { PrivateToolOwnerConsumptionReceipt } from "./private-tool-owner-runtime.js";

/** Historical data only. None of these strings restores a loan or authorizes IO. */
export type PrivateToolOwnerFinalizationLocator = Readonly<{
  schema_version: "1.0";
  finalization_id: string;
  relative_path: string;
  identity: Readonly<{
    person_id: string;
    workspace_id: string;
    principal_id: string;
    device_id: string;
    component_id: string;
    instance_id: string;
    epoch_sha256: string;
  }>;
  task: Readonly<{
    loan_id: string;
    declaration_sha256: string;
    task_port_ref: string;
    caller_idempotency_key: string;
    external_task_ref: string | null;
    execution_ref: string;
  }>;
}>;
export type PrivateToolOwnerNativeAcknowledgementRequest = Readonly<
  Omit<ComponentWorkbenchTerminalReportAckRequest, "reason"> & {
    schema_version: "2.0";
    operation: "llm.task.terminal-report.ack";
    reason: string | null;
  }
>;
export type PrivateToolOwnerBusinessFinalization = Readonly<{
  format: "yichen-caller-handoff-finalization";
  version: 1;
  state: "delivery_finalized_release_pending";
  finalization_id: string;
  receipt_ref: string;
  receipt_sha256: string;
  runtime_evidence: "original_runtime";
  consumption_receipt: PrivateToolOwnerConsumptionReceipt;
  acknowledgement_request: PrivateToolOwnerNativeAcknowledgementRequest;
  acknowledgement_response: ComponentWorkbenchTerminalReportAckResponse;
  delivery: Readonly<{
    resource_ref: string;
    store_relative_path: string;
    revision: number;
    body_sha256: string;
    head_sha256: string;
    head_pair_sha256: readonly [string | null, string | null];
    size_bytes: number;
    binding_pointer: string;
    delivery_pointer: string;
  }>;
  runtime_release: "unattested";
}>;

const object = (value: unknown): value is Record<string, unknown> =>
  value !== null && typeof value === "object" && !Array.isArray(value);
const keys = (
  value: unknown,
  expected: readonly string[],
): value is Record<string, unknown> =>
  object(value) &&
  Object.keys(value).length === expected.length &&
  expected.every((key) => Object.hasOwn(value, key));
const text = (value: unknown): value is string =>
  typeof value === "string" && value.length > 0;
const digest = (value: unknown) =>
  typeof value === "string" && /^[0-9a-f]{64}$/u.test(value);
const natural = (value: unknown) =>
  Number.isSafeInteger(value) && (value as number) >= 0;
const pair = (value: unknown) =>
  Array.isArray(value) &&
  value.length === 2 &&
  value.every((item) => item === null || digest(item));

export function isPrivateToolOwnerFinalizationLocator(
  value: unknown,
  receipt: Pick<
    PrivateToolOwnerConsumptionReceipt,
    "loan_id" | "store_relative_path" | "binding"
  >,
): value is PrivateToolOwnerFinalizationLocator {
  if (
    !keys(value, [
      "schema_version",
      "finalization_id",
      "relative_path",
      "identity",
      "task",
    ]) ||
    value.schema_version !== "1.0" ||
    !digest(value.finalization_id) ||
    value.relative_path !==
      `${receipt.store_relative_path}/handoff-finalization/${value.finalization_id}.json`
  )
    return false;
  const identity = value.identity,
    task = value.task;
  return (
    keys(identity, [
      "person_id",
      "workspace_id",
      "principal_id",
      "device_id",
      "component_id",
      "instance_id",
      "epoch_sha256",
    ]) &&
    [
      identity.person_id,
      identity.workspace_id,
      identity.principal_id,
      identity.device_id,
      identity.component_id,
      identity.instance_id,
    ].every(text) &&
    digest(identity.epoch_sha256) &&
    keys(task, [
      "loan_id",
      "declaration_sha256",
      "task_port_ref",
      "caller_idempotency_key",
      "external_task_ref",
      "execution_ref",
    ]) &&
    task.loan_id === receipt.loan_id &&
    digest(task.declaration_sha256) &&
    task.task_port_ref === receipt.binding.task_port_ref &&
    text(task.caller_idempotency_key) &&
    (task.external_task_ref === null ||
      typeof task.external_task_ref === "string") &&
    task.execution_ref === receipt.binding.execution_ref
  );
}

type ReceiptValidator = (
  value: unknown,
  loanId: string,
) => value is PrivateToolOwnerConsumptionReceipt;

/** Wire validation only. Native owns the canonical hashes, durable write and actual release. */
export function isPrivateToolOwnerBusinessFinalization(
  value: unknown,
  receiptValidator: ReceiptValidator,
): value is PrivateToolOwnerBusinessFinalization {
  if (
    !keys(value, [
      "format",
      "version",
      "state",
      "finalization_id",
      "receipt_ref",
      "receipt_sha256",
      "runtime_evidence",
      "consumption_receipt",
      "acknowledgement_request",
      "acknowledgement_response",
      "delivery",
      "runtime_release",
    ]) ||
    value.format !== "yichen-caller-handoff-finalization" ||
    value.version !== 1 ||
    value.state !== "delivery_finalized_release_pending" ||
    value.runtime_evidence !== "original_runtime" ||
    value.runtime_release !== "unattested" ||
    !digest(value.finalization_id) ||
    !digest(value.receipt_sha256) ||
    value.receipt_ref !== `private-owner-delivery:${value.receipt_sha256}` ||
    !object(value.consumption_receipt) ||
    !text(value.consumption_receipt.loan_id) ||
    !receiptValidator(
      value.consumption_receipt,
      value.consumption_receipt.loan_id,
    )
  )
    return false;
  const receipt = value.consumption_receipt,
    request = value.acknowledgement_request,
    response = value.acknowledgement_response,
    delivery = value.delivery;
  return (
    value.finalization_id === receipt.finalization.finalization_id &&
    keys(request, [
      "schema_version",
      "operation",
      "caller_idempotency_key",
      "report_ref",
      "disposition",
      "reason",
    ]) &&
    request.schema_version === "2.0" &&
    request.operation === "llm.task.terminal-report.ack" &&
    text(request.caller_idempotency_key) &&
    request.report_ref === receipt.binding.report_ref &&
    request.disposition === receipt.binding.disposition &&
    (request.reason === null || typeof request.reason === "string") &&
    keys(response, [
      "schema_version",
      "operation",
      "caller_idempotency_key",
      "report_ref",
      "disposition",
      "acknowledged",
      "acknowledged_at_unix_ms",
      "error",
    ]) &&
    response.schema_version === "2.0" &&
    response.operation === "llm.task.terminal-report.ack.result" &&
    response.acknowledged === true &&
    natural(response.acknowledged_at_unix_ms) &&
    response.error === null &&
    response.caller_idempotency_key === request.caller_idempotency_key &&
    response.report_ref === request.report_ref &&
    response.disposition === request.disposition &&
    keys(delivery, [
      "resource_ref",
      "store_relative_path",
      "revision",
      "body_sha256",
      "head_sha256",
      "head_pair_sha256",
      "size_bytes",
      "binding_pointer",
      "delivery_pointer",
    ]) &&
    delivery.resource_ref === receipt.resource_ref &&
    delivery.store_relative_path === receipt.store_relative_path &&
    delivery.binding_pointer === receipt.binding_pointer &&
    natural(delivery.revision) &&
    digest(delivery.body_sha256) &&
    digest(delivery.head_sha256) &&
    pair(delivery.head_pair_sha256) &&
    natural(delivery.size_bytes) &&
    text(delivery.delivery_pointer)
  );
}
