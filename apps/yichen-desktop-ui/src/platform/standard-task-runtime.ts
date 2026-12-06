import type {
  StandardTaskControlRequest,
  StandardTaskAction,
  StandardTaskListRequest,
  StandardTaskListResult,
  StandardTaskProjection,
  StandardTaskReference,
} from "../../../../.tmp/yichen-contracts/index.js";
import { DesktopRuntimeError, invokeDesktopCommand } from "./ipc-client.js";

export type LocalStandardTaskRuntimePort = Readonly<{
  list(request: StandardTaskListRequest): Promise<StandardTaskListResult>;
  get(reference: StandardTaskReference): Promise<StandardTaskProjection>;
  control(request: StandardTaskControlRequest): Promise<StandardTaskProjection>;
  report(reference: StandardTaskReference): Promise<unknown>;
}>;

type NativeInvoker = typeof invokeDesktopCommand;

export function createLocalStandardTaskRuntime(
  workspaceId: string,
  invoke: NativeInvoker = invokeDesktopCommand,
): LocalStandardTaskRuntimePort {
  return {
    list: (request) =>
      invoke("standard_task_list", "standard_task.list", {
        workspace_id: workspaceId,
        request,
      }),
    get: (request) =>
      invoke("standard_task_get", "standard_task.get", {
        workspace_id: workspaceId,
        request,
      }),
    control: (request) =>
      invoke("standard_task_control", "standard_task.control", {
        workspace_id: workspaceId,
        request,
      }),
    report: (request) =>
      invoke("standard_task_report", "standard_task.report", {
        workspace_id: workspaceId,
        request,
      }),
  };
}

export function standardTaskReference(
  task: StandardTaskProjection,
): StandardTaskReference {
  return {
    schema_version: task.schema_version,
    provider_id: task.provider_id,
    type_id: task.type_id,
    task_ref: task.task_ref,
    owner_locator: task.owner_locator,
  };
}

export function standardTaskViewKey(reference: StandardTaskReference): string {
  return JSON.stringify([
    reference.provider_id,
    reference.type_id,
    reference.task_ref,
    reference.owner_locator,
  ]);
}

export async function standardTaskControlKey(
  sourceNamespace: string,
  reference: StandardTaskReference,
  revision: string,
  action: StandardTaskAction,
): Promise<string> {
  const subtle = globalThis.crypto?.subtle;
  if (subtle === undefined)
    throw new DesktopRuntimeError(
      "standard_task.control_crypto_unavailable",
      "",
    );
  const intent = JSON.stringify([
    "system-panel.control.v1",
    sourceNamespace,
    standardTaskViewKey(reference),
    revision,
    action,
  ]);
  const digest = await subtle.digest(
    "SHA-256",
    new TextEncoder().encode(intent),
  );
  return `system-panel:v1:${Array.from(new Uint8Array(digest), (byte) => byte.toString(16).padStart(2, "0")).join("")}`;
}

export function standardTaskControlAvailable(): boolean {
  return typeof globalThis.crypto?.subtle?.digest === "function";
}
