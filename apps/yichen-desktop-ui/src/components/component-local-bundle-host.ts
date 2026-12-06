import type { ComponentAuthorRuntimePort } from "./component-authoring-api.js";
import { createComponentAuthorRuntimePort } from "./component-author-runtime.js";
import { bindComponentStandardToolRequirements } from "./component-standard-tool-authority.js";
import { createLocalComponentBundleBroker } from "./component-local-bundle-broker.js";
import { createLocalComponentBundleBulkHost } from "./component-local-bundle-bulk-host.js";
import { createLocalComponentBundleStandardHost } from "./component-local-bundle-standard-host.js";
import { componentLocalBundleNative, type LocalComponentBundleNativePort, type LocalComponentRuntimeDescriptor,
  type LocalComponentRealmRequest } from "../platform/component-local-bundle-native.js";
import type { ComponentToolRequirement } from "../../../../.tmp/yichen-contracts/index.js";

type Broker = ReturnType<typeof createLocalComponentBundleBroker>;
type Entry = { signature: string; runtime: ComponentAuthorRuntimePort; broker: Broker; current: boolean; pending: Set<string>;
  supportedToolIds: readonly string[]; missingFeatureSlices: readonly string[]; bulk: ReturnType<typeof createLocalComponentBundleBulkHost>;
  operations: Set<Promise<unknown>>; standard: ReturnType<typeof createLocalComponentBundleStandardHost> };
const TASK_TOOLS = Object.freeze([
  ["llm.task.cancel", "yichen.workbench.task_cancel"], ["llm.task.get", "yichen.workbench.task_get"],
  ["llm.task.list", "yichen.workbench.task_list"], ["llm.task.submit", "yichen.workbench.task_submit"],
  ["llm.task.terminal_report.ack", "yichen.workbench.task_terminal_report_ack"],
  ["llm.task.terminal_report.pull", "yichen.workbench.task_terminal_report_pull"],
] as const);
// Native has already intersected both groups with the original approved grant.
const grantedSlices = (requirement: ComponentToolRequirement): string[] =>
  [...new Set([...requirement.feature_slices, ...(requirement.optional_feature_slices ?? [])])].sort();
const fail = (code: string): Error => Object.assign(new Error(code), { code });
const object = (value: unknown): value is Record<string, unknown> => value !== null && typeof value === "object" && !Array.isArray(value);
function exact(value: unknown, keys: readonly string[]): asserts value is Record<string, unknown> {
  if (!object(value) || Object.keys(value).length !== keys.length || keys.some(key => !Object.hasOwn(value, key)))
    throw fail("component.port_request_invalid");
}
const errorCode = (error: unknown) => object(error) && typeof error.code === "string" && /^[a-zA-Z0-9_.-]{1,160}$/.test(error.code)
  ? error.code : "component.local_bundle.host_operation_failed";

/** Only a native-captured descriptor can establish the canonical main-window owner. */
export function createComponentLocalBundleHost(ports: Readonly<{
  native?: LocalComponentBundleNativePort;
  createRuntime?: (descriptor: LocalComponentRuntimeDescriptor) => ComponentAuthorRuntimePort;
  createBroker?: typeof createLocalComponentBundleBroker;
  createStandard?: typeof createLocalComponentBundleStandardHost;
}> = {}) {
  const native = ports.native ?? componentLocalBundleNative;
  const entries = new Map<string, Entry>();
  const dataScopes = new Map<string, object>();
  const retired = new Set<string>();
  const retirements = new Map<string, Promise<void>>();
  let stopped = false;
  let starts: Promise<void> | undefined;
  const subscriptions: (() => void)[] = [];
  const createRuntime = ports.createRuntime ?? (descriptor => {
    const source = descriptor.source;
    return bindComponentStandardToolRequirements(createComponentAuthorRuntimePort(source.component_id, source.instance_id,
      undefined, undefined, source.workspace_id), source.component_id,
    descriptor.tool_requirements.map(requirement => ({ packageId: requirement.package_id,
      featureSlices: grantedSlices(requirement) })).filter(requirement => requirement.featureSlices.length > 0));
  });
  const entry = (descriptor: LocalComponentRuntimeDescriptor) => {
    const source = Object.freeze({ ...descriptor.source });
    if (!object(source) || Object.values(source).some(value => typeof value !== "string" && typeof value !== "number")
      || [source.canonical_runtime_ref, source.data_scope_ref, source.person_id, source.workspace_id, source.component_id,
        source.component_version, source.version_digest, source.instance_id].some(value => typeof value !== "string" || !value || value.length > 256)
      || !Number.isSafeInteger(source.source_generation) || source.source_generation < 1 || !Array.isArray(descriptor.tool_requirements)
      || typeof descriptor.media_protocol_available !== "boolean")
      throw fail("component.port_scope_invalid");
    if (stopped || retired.has(source.canonical_runtime_ref)) throw fail("component.port_retired");
    const signature = JSON.stringify(descriptor);
    const existing = entries.get(source.canonical_runtime_ref);
    if (existing) {
      if (existing.signature !== signature) throw fail("component.port_scope_invalid");
      return existing;
    }
    let scope = dataScopes.get(source.data_scope_ref);
    if (!scope) { scope = Object.freeze({}); dataScopes.set(source.data_scope_ref, scope); }
    const runtime = createRuntime(structuredClone(descriptor));
    const slices = descriptor.tool_requirements.filter(requirement => ["yichen.workbench", "yichen.llm_workbench"].includes(requirement.package_id))
      .flatMap(grantedSlices);
    const dataSlices = descriptor.tool_requirements.filter(requirement => requirement.package_id === "yichen.component_user_data")
      .flatMap(grantedSlices);
    const standard = (ports.createStandard ?? createLocalComponentBundleStandardHost)({ runtime,
      mediaProtocolAvailable: descriptor.media_protocol_available,
      notify: event => { if (!stopped && entries.get(source.canonical_runtime_ref)?.current === true)
        void native.notify(source.canonical_runtime_ref, event).catch(() => undefined); },
      isCurrent: () => !stopped && entries.get(source.canonical_runtime_ref)?.current === true });
    const missingFeatureSlices = descriptor.tool_requirements.filter(requirement => requirement.requirement === "required")
      .flatMap(requirement => requirement.feature_slices.filter((slice: string) =>
      !(["yichen.workbench", "yichen.llm_workbench"].includes(requirement.package_id) && TASK_TOOLS.some(([available]) => available === slice))
      && !(requirement.package_id === "yichen.component_user_data" && ["user_data.list", "user_data.read", "user_data.atomic_replace", "user_data.delete"].includes(slice))
      && !standard.supportsFeature(requirement.package_id, slice)));
    const value: Entry = { signature, runtime, current: true, pending: new Set(), operations: new Set(), broker: undefined!, bulk: undefined!, missingFeatureSlices, standard,
      supportedToolIds: [...TASK_TOOLS.filter(([slice]) => slices.includes(slice)).map(([, tool]) => tool),
        ...["list", "read", "atomic_replace", "delete"].filter(operation => dataSlices.includes(`user_data.${operation}`))
          .map(operation => `yichen.component_user_data.${operation}`), ...standard.supportedToolIds] };
    value.broker = (ports.createBroker ?? createLocalComponentBundleBroker)({ runtime, dataOwnerScope: scope,
      isCurrent: () => !stopped && value.current,
      notify: event => { if (!stopped && value.current) void native.notify(source.canonical_runtime_ref, event).catch(() => undefined); },
    });
    value.bulk = createLocalComponentBundleBulkHost({ data: value.broker.userData, isCurrent: () => !stopped && value.current });
    entries.set(source.canonical_runtime_ref, value);
    return value;
  };
  const dispatch = async (value: Entry, method: string, args: unknown): Promise<unknown> => {
    const runtime = value.runtime;
    if (value.bulk.handles(method)) return value.bulk.dispatch(method, args);
    if (value.standard.handles(method)) return value.standard.dispatch(method, args);
    switch (method) {
      case "getStatus": exact(args, []); return runtime.getStatus();
      case "getContent": exact(args, []); return runtime.getContent();
      case "publishStatus": exact(args, ["expectedRuntimeRevision", "status"]);
        return runtime.publishStatus(args.expectedRuntimeRevision as number, args.status as Parameters<typeof runtime.publishStatus>[1]);
      case "publishContent": exact(args, ["expectedRevision", "document", "appliedPatchIds"]);
        return runtime.publishContent(args.expectedRevision as number, args.document as Parameters<typeof runtime.publishContent>[1], args.appliedPatchIds as string[]);
      case "rejectContentPatch": exact(args, ["expectedRevision", "patchId", "cause"]);
        return runtime.rejectContentPatch(args.patchId as string, args.expectedRevision as number, args.cause as string);
      case "pullCommands": exact(args, ["limit"]); return runtime.pullCommands(args.limit as number);
      case "acknowledgeCommand": exact(args, ["commandId"]); return runtime.acknowledgeCommand(args.commandId as string);
      case "reportDiagnostic": exact(args, ["cause"]); return runtime.reportDiagnostic(args.cause as string);
      case "toolSupport": exact(args, []); return { contract_version: 1, component_id: runtime.componentId, ready: value.missingFeatureSlices.length === 0,
        supported_tool_ids: value.supportedToolIds, missing_feature_slices: value.missingFeatureSlices };
      case "taskSubmit": return value.broker.workbench().taskSubmit(args as Parameters<ReturnType<Broker["workbench"]>["taskSubmit"]>[0]);
      case "taskGet": return value.broker.workbench().taskGet(args as Parameters<ReturnType<Broker["workbench"]>["taskGet"]>[0]);
      case "taskList": return value.broker.workbench().taskList(args as Parameters<ReturnType<Broker["workbench"]>["taskList"]>[0]);
      case "taskCancel": return value.broker.workbench().taskCancel(args as Parameters<ReturnType<Broker["workbench"]>["taskCancel"]>[0]);
      case "taskTerminalReportPull": return value.broker.workbench().terminalReportPull(args as Parameters<ReturnType<Broker["workbench"]>["terminalReportPull"]>[0]);
      case "taskTerminalReportAck": return value.broker.workbench().terminalReportAck(args as Parameters<ReturnType<Broker["workbench"]>["terminalReportAck"]>[0]);
      default:
        if (/^(document|private|resourceSave)/.test(method)) return value.broker.dispatch(method, args);
        throw fail("component.tool_unsupported");
    }
  };
  const receive = async (request: LocalComponentRealmRequest) => {
    const runtimeRef = request.runtime.source.canonical_runtime_ref;
    let owner: Entry | undefined;
    let accepted = false;
    let reply: Parameters<typeof native.reply>[0];
    try {
      owner = entry(request.runtime);
      if (owner.pending.has(request.request_id) || owner.pending.size >= 8) throw fail("remote.control_busy");
      owner.pending.add(request.request_id); accepted = true;
      const operation = dispatch(owner, request.method, request.args);
      owner.operations.add(operation);
      let result: unknown;
      try { result = await operation; }
      finally { owner.operations.delete(operation); }
      if (!owner.current || stopped) throw fail("component.port_retired");
      reply = { runtime_ref: runtimeRef, request_id: request.request_id, ok: true, value: result ?? null };
    } catch (error) { reply = { runtime_ref: runtimeRef, request_id: request.request_id, ok: false, error: errorCode(error) }; }
    try { await native.reply(reply); }
    finally { if (accepted) owner?.pending.delete(request.request_id); }
  };
  const retire = (runtimeRef: string): Promise<void> => {
    const pending = retirements.get(runtimeRef);
    if (pending) return pending;
    retired.add(runtimeRef);
    const owner = entries.get(runtimeRef);
    if (!owner) return Promise.resolve();
    owner.current = false;
    const drain = Promise.all([owner.bulk.retire(), owner.broker.retire(), owner.standard.retire(), Promise.allSettled([...owner.operations])])
      .then(() => { entries.delete(runtimeRef); });
    retirements.set(runtimeRef, drain);
    return drain;
  };
  return Object.freeze({
    surface: Object.freeze({ open: native.open, subscribe: native.subscribe, layout: native.layout, focus: native.focus, hide: native.hide }),
    start: () => starts ??= (async () => {
      try {
        for (const subscribe of [() => native.subscribeRetired(event => { void retire(event.runtime_ref).catch(() => undefined); }),
          () => native.subscribeRequests(request => { void receive(request).catch(() => undefined); })]) {
          const stop = await subscribe();
          if (stopped) stop(); else subscriptions.push(stop);
        }
      } catch (error) { for (const stop of subscriptions.splice(0)) stop(); throw error; }
    })(),
    dispose: async () => {
      stopped = true;
      for (const stop of subscriptions.splice(0)) stop();
      await Promise.all([...entries.keys()].map(retire));
      dataScopes.clear();
    },
  });
}
