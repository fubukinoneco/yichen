import type {
  WorkspaceRemoteCapabilityInvokeRequest,
  WorkspaceRemoteCapabilityInvokeResult,
} from "../../../../.tmp/yichen-contracts/index.js";
import type { WorkspaceCapabilityRuntimePort } from "./remote-capability-runtime.js";

const reads = new WeakMap<
  WorkspaceCapabilityRuntimePort,
  Map<string, Promise<WorkspaceRemoteCapabilityInvokeResult>>
>();

/** Merge identical in-flight reads only, never history caches, live polls or mutations. */
export function invokeConversationRead(
  runtime: WorkspaceCapabilityRuntimePort,
  request: WorkspaceRemoteCapabilityInvokeRequest,
): Promise<WorkspaceRemoteCapabilityInvokeResult> {
  if (request.effect !== "read_only" || request.action.endsWith("live_poll"))
    return runtime.invoke(request);
  let scoped = reads.get(runtime);
  if (scoped === undefined) {
    scoped = new Map();
    reads.set(runtime, scoped);
  }
  const key = JSON.stringify(request);
  const previous = scoped.get(key);
  if (previous !== undefined) return previous;
  let flight: Promise<WorkspaceRemoteCapabilityInvokeResult>;
  flight = runtime.invoke(request).finally(() => {
    if (scoped.get(key) === flight) scoped.delete(key);
  });
  scoped.set(key, flight);
  return flight;
}
