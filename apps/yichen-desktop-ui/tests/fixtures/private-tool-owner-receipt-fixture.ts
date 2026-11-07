import type { ComponentWorkbenchTerminalReportAckResponse } from "../../src/platform/component-llm-workbench-runtime.js";
import type {
  PrivateToolOwnerBusinessFinalization,
  PrivateToolOwnerNativeAcknowledgementRequest,
} from "../../src/platform/private-tool-owner-finalization.js";
import type {
  PrivateToolOwnerConsumptionReceipt,
  PrivateToolOwnerFinishReceipt,
} from "../../src/platform/private-tool-owner-runtime.js";

/** Native-port wire fixture only; it does not mint a production receipt or authority. */
export function privateToolOwnerReceiptFixture(
  loanId = "loan.original",
  resourceRef = "owner",
  storePath = "instances/original/namespace",
) {
  const heads: readonly [string | null, string | null] = [
    "b".repeat(64),
    "c".repeat(64),
  ];
  const consumption: PrivateToolOwnerConsumptionReceipt = {
    schema_version: "1.0",
    loan_id: loanId,
    resource_ref: resourceRef,
    store_relative_path: storePath,
    revision: 3,
    body_sha256: "e".repeat(64),
    head_sha256: "f".repeat(64),
    head_pair_sha256: heads,
    size_bytes: 123,
    write_generation: 7,
    binding_pointer: "/handoff",
    receipt_ref: `private-owner-receipt:${"1".repeat(64)}`,
    receipt_sha256: "1".repeat(64),
    binding: {
      schema_version: "1.0",
      execution_ref: "execution.original",
      task_port_ref: "port.original",
      report_ref: "report.original",
      report_sha256: "2".repeat(64),
      final_record_sha256: "3".repeat(64),
      target_ref: "target.original",
      target_sha256: "4".repeat(64),
      disposition: "accepted",
    },
    finalization: {
      schema_version: "1.0",
      finalization_id: "5".repeat(64),
      relative_path: `${storePath}/handoff-finalization/${"5".repeat(64)}.json`,
      identity: {
        person_id: "person.original",
        workspace_id: "workspace.original",
        principal_id: "principal.original",
        device_id: "device.original",
        component_id: "component.fixture",
        instance_id: "instance.original",
        epoch_sha256: "7".repeat(64),
      },
      task: {
        loan_id: loanId,
        declaration_sha256: "a".repeat(64),
        task_port_ref: "port.original",
        caller_idempotency_key: "submit.original",
        external_task_ref: null,
        execution_ref: "execution.original",
      },
    },
  };
  const request: PrivateToolOwnerNativeAcknowledgementRequest = {
    schema_version: "2.0",
    operation: "llm.task.terminal-report.ack",
    caller_idempotency_key: "ack.original",
    report_ref: "report.original",
    disposition: "accepted",
    reason: null,
  };
  const response: ComponentWorkbenchTerminalReportAckResponse = {
    schema_version: "2.0",
    operation: "llm.task.terminal-report.ack.result",
    caller_idempotency_key: request.caller_idempotency_key,
    report_ref: request.report_ref,
    disposition: request.disposition,
    acknowledged: true,
    acknowledged_at_unix_ms: 100,
    error: null,
  };
  const business: PrivateToolOwnerBusinessFinalization = {
    format: "yichen-caller-handoff-finalization",
    version: 1,
    state: "delivery_finalized_release_pending",
    finalization_id: consumption.finalization.finalization_id,
    receipt_ref: `private-owner-delivery:${"8".repeat(64)}`,
    receipt_sha256: "8".repeat(64),
    runtime_evidence: "original_runtime",
    consumption_receipt: consumption,
    acknowledgement_request: request,
    acknowledgement_response: response,
    delivery: {
      resource_ref: resourceRef,
      store_relative_path: storePath,
      revision: 4,
      body_sha256: "a".repeat(64),
      head_sha256: "6".repeat(64),
      head_pair_sha256: heads,
      size_bytes: 234,
      binding_pointer: "/handoff",
      delivery_pointer: "/delivery",
    },
    runtime_release: "unattested",
  };
  const finished: PrivateToolOwnerFinishReceipt = {
    schema_version: "1.0",
    loan_id: loanId,
    resource_ref: resourceRef,
    store_relative_path: storePath,
    revision: 4,
    body_sha256: "a".repeat(64),
    head_pair_sha256: heads,
    delivery_pointer: "/delivery",
    consumption_receipt_ref: consumption.receipt_ref,
    acknowledged_at_unix_ms: 100,
    receipt_ref: `private-owner-finished:${"9".repeat(64)}`,
    receipt_sha256: "9".repeat(64),
    fully_released: true,
    business_finalization: business,
  };
  return { consumption, business, finished, request, response };
}
