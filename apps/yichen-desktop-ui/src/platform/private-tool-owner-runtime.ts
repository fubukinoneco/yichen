import type { UserDataDocumentOperationPort } from "../tools/component-user-data/document-store.js";
import type {
  ComponentWorkbenchTaskGetResponse,
  ComponentWorkbenchTerminalReportAckRequest,
  ComponentWorkbenchTerminalReportAckResponse,
  ComponentWorkbenchTerminalReportPullResponse,
} from "./component-llm-workbench-runtime.js";
import {
  isPrivateToolOwnerBusinessFinalization,
  isPrivateToolOwnerFinalizationLocator,
  type PrivateToolOwnerBusinessFinalization,
  type PrivateToolOwnerFinalizationLocator,
  type PrivateToolOwnerNativeAcknowledgementRequest,
} from "./private-tool-owner-finalization.js";
import { privateToolResourcePath } from "./private-tool-resource-path.js";

export type PrivateToolOwnerConsumptionBinding = Readonly<{
  schema_version: "1.0";
  execution_ref: string;
  task_port_ref: string;
  report_ref: string;
  report_sha256: string;
  final_record_sha256: string;
  target_ref: string;
  target_sha256: string;
  disposition: "accepted" | "dropped";
}>;
export type PrivateToolOwnerConsumptionReceipt = Readonly<{
  schema_version: "1.0";
  receipt_ref: string;
  receipt_sha256: string;
  loan_id: string;
  binding: PrivateToolOwnerConsumptionBinding;
  resource_ref: string;
  store_relative_path: string;
  revision: number;
  body_sha256: string;
  head_sha256: string;
  head_pair_sha256: readonly [string | null, string | null];
  size_bytes: number;
  write_generation: number;
  binding_pointer: string;
  finalization: PrivateToolOwnerFinalizationLocator;
}>;
export type PrivateToolOwnerFinishReceipt = Readonly<{
  schema_version: "1.0";
  loan_id: string;
  resource_ref: string;
  store_relative_path: string;
  revision: number;
  body_sha256: string;
  head_pair_sha256: readonly [string | null, string | null];
  delivery_pointer: string;
  consumption_receipt_ref: string;
  acknowledged_at_unix_ms: number;
  receipt_ref: string;
  receipt_sha256: string;
  fully_released: true;
  business_finalization: PrivateToolOwnerBusinessFinalization;
}>;
export type PrivateToolOwnerFinishSnapshot = Omit<
  PrivateToolOwnerFinishReceipt,
  "fully_released"
> &
  Readonly<{ fully_released: boolean }>;
export type PrivateToolOwnerStatus = Readonly<{
  schema_version: "1.0";
  loan_id: string;
  phase:
    | "awaiting_terminal_report"
    | "awaiting_consumption"
    | "awaiting_acknowledgement"
    | "finalizing_owner"
    | "fully_released";
  execution_ref: string | null;
  target: Readonly<{ target_ref: string; target_sha256: string }> | null;
  report: Readonly<{
    execution_ref: string;
    report_ref: string;
    report_sha256: string;
    final_record_sha256: string;
  }> | null;
  consumption_receipt: PrivateToolOwnerConsumptionReceipt | null;
  acknowledgement_request: PrivateToolOwnerNativeAcknowledgementRequest | null;
  acknowledgement_response: ComponentWorkbenchTerminalReportAckResponse | null;
  finished: PrivateToolOwnerFinishSnapshot | null;
  execution_released: boolean;
}>;
export type PrivateToolOwnerDocumentReadback = Readonly<{
  resource_ref: string;
  store_relative_path: string;
  revision: number;
  body_sha256: string;
}>;
export type PrivateToolOwner = Readonly<{
  status: () => Promise<PrivateToolOwnerStatus>;
  taskGet: () => Promise<ComponentWorkbenchTaskGetResponse>;
  terminalReportPull: () => Promise<ComponentWorkbenchTerminalReportPullResponse>;
  terminalReportAck: (
    request: ComponentWorkbenchTerminalReportAckRequest,
  ) => Promise<ComponentWorkbenchTerminalReportAckResponse>;
  /** Root-relative to the one declared resource. No execution handler receives this port. */
  resourcePort: (resourceRef: string) => UserDataDocumentOperationPort;
  /** Adapts the original component-root document facade without broadening its resource. */
  componentUserDataPort: (resourceRef: string) => UserDataDocumentOperationPort;
  consume: (
    request: PrivateToolOwnerDocumentReadback &
      Readonly<{ binding_pointer: string }>,
  ) => Promise<PrivateToolOwnerConsumptionReceipt>;
  finish: (
    request: PrivateToolOwnerDocumentReadback &
      Readonly<{ delivery_pointer: string }>,
  ) => Promise<PrivateToolOwnerFinishReceipt>;
  /** Wakeup events carry no proof; each callback follows a fresh authenticated status read. */
  subscribe: (
    listener: (status: PrivateToolOwnerStatus) => void | Promise<void>,
  ) => Promise<() => void>;
}>;
export type PrivateToolOwnerPorts = Readonly<{
  command: <T>(name: string, protocol: string, payload: unknown) => Promise<T>;
  listen: (listener: (loanId: string) => Promise<void>) => Promise<() => void>;
}>;
type Resource = Readonly<{
  resource_ref: string;
  kind: "file" | "directory";
  relative_path: string;
  operations: readonly string[];
}>;
const fail = () =>
  new Error("llm.workbench.private_tool.owner_response_invalid");
const object = (value: unknown): value is Record<string, unknown> =>
  value !== null && typeof value === "object" && !Array.isArray(value);
const natural = (value: unknown) =>
  Number.isSafeInteger(value) && (value as number) >= 0;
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
const pair = (value: unknown) =>
  Array.isArray(value) &&
  value.length === 2 &&
  value.every((item) => item === null || digest(item));
function finishSnapshot(
  value: unknown,
  loanId: string,
): value is PrivateToolOwnerFinishSnapshot {
  return (
    keys(value, [
      "schema_version",
      "loan_id",
      "resource_ref",
      "store_relative_path",
      "revision",
      "body_sha256",
      "head_pair_sha256",
      "delivery_pointer",
      "consumption_receipt_ref",
      "acknowledged_at_unix_ms",
      "receipt_ref",
      "receipt_sha256",
      "fully_released",
      "business_finalization",
    ]) &&
    value.schema_version === "1.0" &&
    value.loan_id === loanId &&
    text(value.resource_ref) &&
    typeof value.store_relative_path === "string" &&
    natural(value.revision) &&
    digest(value.body_sha256) &&
    pair(value.head_pair_sha256) &&
    text(value.delivery_pointer) &&
    text(value.consumption_receipt_ref) &&
    natural(value.acknowledged_at_unix_ms) &&
    text(value.receipt_ref) &&
    digest(value.receipt_sha256) &&
    typeof value.fully_released === "boolean" &&
    isPrivateToolOwnerBusinessFinalization(
      value.business_finalization,
      consumption,
    ) &&
    value.business_finalization.consumption_receipt.loan_id === loanId &&
    value.business_finalization.consumption_receipt.receipt_ref ===
      value.consumption_receipt_ref &&
    value.business_finalization.delivery.resource_ref === value.resource_ref &&
    value.business_finalization.delivery.store_relative_path ===
      value.store_relative_path &&
    value.business_finalization.delivery.revision === value.revision &&
    value.business_finalization.delivery.body_sha256 === value.body_sha256 &&
    value.business_finalization.delivery.delivery_pointer ===
      value.delivery_pointer &&
    value.business_finalization.acknowledgement_response
      .acknowledged_at_unix_ms === value.acknowledged_at_unix_ms
  );
}
function consumption(
  value: unknown,
  loanId: string,
): value is PrivateToolOwnerConsumptionReceipt {
  if (
    !keys(value, [
      "schema_version",
      "receipt_ref",
      "receipt_sha256",
      "loan_id",
      "binding",
      "resource_ref",
      "store_relative_path",
      "revision",
      "body_sha256",
      "head_sha256",
      "head_pair_sha256",
      "size_bytes",
      "write_generation",
      "binding_pointer",
      "finalization",
    ]) ||
    value.schema_version !== "1.0" ||
    value.loan_id !== loanId ||
    !text(value.receipt_ref) ||
    !digest(value.receipt_sha256) ||
    !text(value.resource_ref) ||
    typeof value.store_relative_path !== "string" ||
    !natural(value.revision) ||
    !digest(value.body_sha256) ||
    !digest(value.head_sha256) ||
    !pair(value.head_pair_sha256) ||
    !natural(value.size_bytes) ||
    !natural(value.write_generation) ||
    !text(value.binding_pointer)
  )
    return false;
  const binding = value.binding;
  const validBinding =
    keys(binding, [
      "schema_version",
      "execution_ref",
      "task_port_ref",
      "report_ref",
      "report_sha256",
      "final_record_sha256",
      "target_ref",
      "target_sha256",
      "disposition",
    ]) &&
    binding.schema_version === "1.0" &&
    text(binding.execution_ref) &&
    text(binding.task_port_ref) &&
    text(binding.report_ref) &&
    digest(binding.report_sha256) &&
    digest(binding.final_record_sha256) &&
    text(binding.target_ref) &&
    digest(binding.target_sha256) &&
    (binding.disposition === "accepted" || binding.disposition === "dropped");
  return (
    validBinding &&
    isPrivateToolOwnerFinalizationLocator(value.finalization, {
      loan_id: loanId,
      store_relative_path: value.store_relative_path as string,
      binding: binding as PrivateToolOwnerConsumptionBinding,
    })
  );
}

/** Native retains original Task/owner authorization; these methods create no grant. */
export function createPrivateToolOwner(
  loanId: string,
  resources: readonly Resource[],
  ports: PrivateToolOwnerPorts,
): PrivateToolOwner {
  const invoke = <T>(operation: string, payload: unknown) =>
    ports.command<T>(
      `private_tool_owner_${operation}`,
      `llm.workbench.private_tools.owner.${operation}`,
      { contract_version: 1, loan_id: loanId, ...(payload as object) },
    );
  const status = async () => {
    const value = await invoke<PrivateToolOwnerStatus>("status", {});
    const unused =
      object(value) &&
      value.finished === null &&
      value.target === null &&
      value.report === null &&
      value.consumption_receipt === null &&
      value.acknowledgement_request === null &&
      value.acknowledgement_response === null;
    if (
      !keys(value, [
        "schema_version",
        "loan_id",
        "phase",
        "execution_ref",
        "target",
        "report",
        "consumption_receipt",
        "acknowledgement_request",
        "acknowledgement_response",
        "finished",
        "execution_released",
      ]) ||
      value.schema_version !== "1.0" ||
      value.loan_id !== loanId ||
      ![
        "awaiting_terminal_report",
        "awaiting_consumption",
        "awaiting_acknowledgement",
        "finalizing_owner",
        "fully_released",
      ].includes(value.phase) ||
      typeof value.execution_released !== "boolean" ||
      !(value.execution_ref === null || text(value.execution_ref)) ||
      !(
        value.target === null ||
        (keys(value.target, ["target_ref", "target_sha256"]) &&
          text(value.target.target_ref) &&
          digest(value.target.target_sha256))
      ) ||
      !(
        value.report === null ||
        (keys(value.report, [
          "execution_ref",
          "report_ref",
          "report_sha256",
          "final_record_sha256",
        ]) &&
          text(value.report.execution_ref) &&
          text(value.report.report_ref) &&
          digest(value.report.report_sha256) &&
          digest(value.report.final_record_sha256))
      ) ||
      !(
        value.consumption_receipt === null ||
        consumption(value.consumption_receipt, loanId)
      ) ||
      !(value.finished === null || finishSnapshot(value.finished, loanId)) ||
      (value.phase === "fully_released" &&
        (!value.execution_released ||
          (value.finished === null
            ? !unused
            : value.finished.fully_released !== true)))
    )
      throw fail();
    return value;
  };
  const resourcePort = (resourceRef: string): UserDataDocumentOperationPort => {
    const resource = resources.find(
      (item) => item.resource_ref === resourceRef,
    );
    if (resource === undefined)
      throw new Error("llm.workbench.private_tool.owner_resource_unavailable");
    const io = (
      operation: "read" | "list" | "atomic_replace" | "delete",
      path: string,
      bytes?: readonly number[],
    ) => {
      if (!resource.operations.includes(operation))
        return Promise.reject(
          new Error("llm.workbench.private_tool.owner_resource_denied"),
        );
      return invoke<unknown>("resource", {
        operation,
        resource_ref: resourceRef,
        relative_path: privateToolResourcePath(resource, path, operation),
        ...(bytes === undefined ? {} : { bytes: [...bytes] }),
      });
    };
    return Object.freeze<UserDataDocumentOperationPort>({
      read: async (path: string) => {
        const value = await io("read", path);
        if (!object(value)) throw fail();
        if (value.bytes === null) return null;
        if (
          !Array.isArray(value.bytes) ||
          value.bytes.length > 240 * 1024 ||
          !value.bytes.every(
            (byte) =>
              typeof byte === "number" &&
              Number.isInteger(byte) &&
              byte >= 0 &&
              byte <= 255,
          )
        )
          throw fail();
        return Uint8Array.from(value.bytes);
      },
      list: async (path: string) => {
        const value = await io("list", path);
        if (
          !object(value) ||
          !Array.isArray(value.entries) ||
          value.entries.length > 512
        )
          throw fail();
        return value.entries.map((item: unknown) => {
          if (
            !object(item) ||
            typeof item.name !== "string" ||
            (item.kind !== "file" && item.kind !== "directory") ||
            !(item.size_bytes === null || natural(item.size_bytes))
          )
            throw fail();
          return {
            name: item.name,
            kind: item.kind as "file" | "directory",
            size_bytes: item.size_bytes as number | null,
          };
        });
      },
      atomicReplace: async (path: string, bytes: readonly number[]) => {
        const value = await io("atomic_replace", path, bytes);
        if (!object(value) || value.applied !== true) throw fail();
      },
      ...(resource.operations.includes("delete")
        ? {
            delete: async (path: string) => {
              const value = await io("delete", path);
              if (!object(value) || value.applied !== true) throw fail();
            },
          }
        : {}),
    });
  };
  return Object.freeze<PrivateToolOwner>({
    status,
    taskGet: () =>
      invoke<ComponentWorkbenchTaskGetResponse>("task", {
        request: { operation: "get" },
      }),
    terminalReportPull: () =>
      invoke<ComponentWorkbenchTerminalReportPullResponse>("task", {
        request: { operation: "terminal_report_pull" },
      }),
    terminalReportAck: (request) =>
      invoke<ComponentWorkbenchTerminalReportAckResponse>("task", {
        request: { operation: "terminal_report_ack", ...request },
      }),
    resourcePort,
    componentUserDataPort: (resourceRef) => {
      const resource = resources.find(
        (item) => item.resource_ref === resourceRef,
      );
      if (resource === undefined)
        throw new Error(
          "llm.workbench.private_tool.owner_resource_unavailable",
        );
      const port = resourcePort(resourceRef);
      const deleteFile = port.delete?.bind(port);
      const relative = (path: string) => {
        const prefix = resource.relative_path;
        if (prefix === "") return path;
        if (path === prefix) return "";
        if (!path.startsWith(`${prefix}/`))
          throw new Error("llm.workbench.private_tool.owner_resource_denied");
        return path.slice(prefix.length + 1);
      };
      return Object.freeze({
        read: (path: string) => port.read(relative(path)),
        list: (path: string) => port.list(relative(path)),
        atomicReplace: (path: string, bytes: readonly number[]) =>
          port.atomicReplace(relative(path), bytes),
        ...(deleteFile === undefined
          ? {}
          : { delete: (path: string) => deleteFile(relative(path)) }),
      });
    },
    consume: async (request) => {
      const value = await invoke<PrivateToolOwnerConsumptionReceipt>(
        "consume",
        request,
      );
      if (
        !consumption(value, loanId) ||
        value.resource_ref !== request.resource_ref ||
        value.store_relative_path !== request.store_relative_path ||
        value.binding_pointer !== request.binding_pointer
      )
        throw fail();
      return value;
    },
    finish: async (request) => {
      const value = await invoke<PrivateToolOwnerFinishReceipt>(
        "finish",
        request,
      );
      if (
        !finishSnapshot(value, loanId) ||
        value.fully_released !== true ||
        value.resource_ref !== request.resource_ref ||
        value.store_relative_path !== request.store_relative_path ||
        value.revision !== request.revision ||
        value.body_sha256 !== request.body_sha256 ||
        value.delivery_pointer !== request.delivery_pointer
      )
        throw fail();
      return value;
    },
    subscribe: (listener) =>
      ports.listen(async (changed) => {
        if (changed === loanId) await listener(await status());
      }),
  });
}
