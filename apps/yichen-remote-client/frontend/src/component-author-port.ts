import type {
  ComponentContentPatchEnvelope,
  ComponentContentState,
  ComponentInstanceCommand,
  ComponentInstanceCommandPullResult,
} from "../../../../.tmp/yichen-contracts/index.js";
import type { ComponentAuthorRuntimeBackend } from "../../../yichen-desktop-ui/src/components/component-author-runtime-core.js";
import type { CanonicalFileMediaSeed } from "../../../yichen-desktop-ui/src/components/component-authoring-api.js";
import type { ComponentNativeToolPort } from "./component-tool-native-provider.js";
import type { ComponentNativeMediaPort } from "./component-native-media-provider.js";
import { createComponentUserDataBulkPort } from "./component-userdata-bulk-port.js";
import { createComponentAuthorRpc } from "../../../yichen-desktop-ui/src/components/component-author-rpc.js";

export type ComponentAuthorBootstrap = Readonly<{
  componentId: string;
  instanceId: string;
  workspaceId: string;
  rendererId: string;
  viewportStyleId: string;
  portId: string;
  canonicalFileMediaSeed: CanonicalFileMediaSeed | null;
}>;

const MAX_BYTES = 262_144;
const MAX_PENDING = 8;
const REPLY_WAIT_MS = 30_000;
const MEDIA_FINGERPRINT_WAIT_MS = 601_000;
const codeError = (code: string): Error & { code: string } =>
  Object.assign(new Error(code), { code });

function readCanonicalFileSeed(value: unknown, code = "component.bootstrap_invalid"): CanonicalFileMediaSeed | null {
  if (value === null) return null;
  if (typeof value !== "object") throw codeError(code);
  const record = value as Record<string, unknown>;
  const keys = ["call_id", "directory_ref", "cursor", "entry_ref", "expected_revision", "kind"];
  const opaque = (value: unknown) => typeof value === "string" && /^[0-9a-fA-F]{64}$/u.test(value);
  if (Object.keys(record).length !== keys.length || Object.keys(record).some(key => !keys.includes(key))
    || typeof record.call_id !== "string" || !/^[A-Za-z0-9_-]{1,96}$/u.test(record.call_id)
    || !opaque(record.directory_ref) || !opaque(record.entry_ref)
    || !(record.cursor === null || opaque(record.cursor))
    || typeof record.expected_revision !== "string" || !/^[\x00-\x7f]{1,128}$/u.test(record.expected_revision)
    || /[\t\n\v\f\r ]/u.test(record.expected_revision)
    || !["audio", "video"].includes(record.kind as string)) throw codeError(code);
  return Object.freeze({ ...record }) as CanonicalFileMediaSeed;
}

function readBootstrap(value: unknown): ComponentAuthorBootstrap {
  if (value === null || typeof value !== "object") throw codeError("component.bootstrap_invalid");
  const entries = Object.entries(value);
  const keys = ["componentId", "instanceId", "workspaceId", "rendererId", "viewportStyleId", "portId"];
  const original = entries.filter(([key]) => keys.includes(key));
  if (original.length !== keys.length || entries.some(([key]) => !keys.includes(key) && key !== "canonicalFileMediaSeed")
    || original.some(([_key, value]) => typeof value !== "string" || value.length === 0 || value.length > 128
      || !/^[a-zA-Z0-9_.+-]+$/u.test(value))) throw codeError("component.bootstrap_invalid");
  const seed = entries.find(([key]) => key === "canonicalFileMediaSeed");
  return Object.freeze({ ...Object.fromEntries(original),
    canonicalFileMediaSeed: readCanonicalFileSeed(seed === undefined ? null : seed[1]),
  }) as ComponentAuthorBootstrap;
}

/** The transport is the captured raw-Wry decoder, never a Tauri/native invoke adapter. */
export function createComponentAuthorPort<Extension = undefined>(
  value: unknown,
  postMessage: (message: string) => void,
  extend?: (rpc: ReturnType<typeof createComponentAuthorRpc>) => Extension,
) {
  const bootstrap = readBootstrap(value);
  const commandListeners = new Set<(command: ComponentInstanceCommand) => void>();
  const patchListeners = new Set<(patch: ComponentContentPatchEnvelope) => void>();
  let disposed = false;
  let visible = true;
  let polling = false;
  let pollTimer: ReturnType<typeof setTimeout> | undefined;
  let lastCommands = new Set<string>();
  let lastPatches = new Set<string>();

  const scope = (instanceId: string, componentId = bootstrap.componentId) => {
    if (instanceId !== bootstrap.instanceId || componentId !== bootstrap.componentId)
      throw codeError("component.port_scope_invalid");
  };
  const rpc = createComponentAuthorRpc(postMessage, {
    maximumBytes: MAX_BYTES, maximumPending: MAX_PENDING,
    timeout: method => method === "canonicalFileMediaOpen" || method === "readerOperationResult" ? undefined
      : method === "localMediaFingerprint" ? MEDIA_FINGERPRINT_WAIT_MS : REPLY_WAIT_MS,
    timeoutCode: method => ["publishStatus", "publishContent", "rejectContentPatch", "acknowledgeCommand",
      "userDataAtomicReplace", "userDataReplaceSealed", "userDataDelete", "annotationUpsert", "annotationDelete",
      "taskSubmit", "taskCancel", "taskTerminalReportAck", "filePrepareAsset",
      "fileSaveBegin", "fileSaveChunk", "fileSaveFinish"].includes(method)
      ? "remote.mutation_outcome_unknown" : "remote.request_timeout",
    busyCode: "remote.control_busy", retiredCode: "component.port_retired",
    unavailableCode: "component.port_unavailable", oversizedCode: "component.port_message_too_large",
  });
  const { call, receive } = rpc;
  const extension = extend?.(rpc);

  const content = () => call<ComponentContentState>("getContent", {});
  const commands = (limit: number) => call<ComponentInstanceCommandPullResult>("pullCommands", { limit });
  const schedulePoll = () => {
    if (pollTimer !== undefined || polling || disposed || !visible || (!commandListeners.size && !patchListeners.size)) return;
    pollTimer = setTimeout(() => { pollTimer = undefined; void poll(); }, 1_000);
  };
  const poll = async () => {
    if (disposed || !visible || polling) return;
    polling = true;
    try {
      if (patchListeners.size) {
        const state = await content();
        if (!disposed && visible) {
          const next = new Set<string>();
          for (const patch of state.pending_patches) {
            if (patch.instance_id !== bootstrap.instanceId || patch.component_id !== bootstrap.componentId) continue;
            next.add(patch.patch_id);
            if (!lastPatches.has(patch.patch_id)) for (const listener of patchListeners) listener(patch);
          }
          lastPatches = next;
        }
      }
      if (!disposed && visible && commandListeners.size) {
        const result = await commands(32);
        if (!disposed && visible) {
          const next = new Set<string>();
          for (const command of result.commands) {
            if (command.instance_id !== bootstrap.instanceId || command.component_id !== bootstrap.componentId) continue;
            next.add(command.command_id);
            if (!lastCommands.has(command.command_id)) for (const listener of commandListeners) listener(command);
          }
          lastCommands = next;
        }
      }
    } catch { /* Hints are best effort; explicit SDK reads preserve their typed failures. */ }
    finally { polling = false; schedulePoll(); }
  };

  const backend: ComponentAuthorRuntimeBackend = Object.freeze({
    status: instance => { scope(instance); return call("getStatus", {}); },
    publishStatus: (instance, expectedRuntimeRevision, status) => {
      scope(instance); return call("publishStatus", { expectedRuntimeRevision, status });
    },
    content: instance => { scope(instance); return content(); },
    publishContent: (component, instance, expectedRevision, document, appliedPatchIds) => {
      scope(instance, component); return call("publishContent", { expectedRevision, document, appliedPatchIds });
    },
    rejectContentPatch: (component, instance, expectedRevision, patchId, cause) => {
      scope(instance, component); return call("rejectContentPatch", { expectedRevision, patchId, cause });
    },
    pullCommands: (instance, limit) => { scope(instance); return commands(limit); },
    acknowledgeCommand: (instance, commandId) => { scope(instance); return call("acknowledgeCommand", { commandId }); },
    subscribeCommands: async listener => {
      if (disposed) throw codeError("component.port_retired");
      commandListeners.add(listener); schedulePoll(); return () => { commandListeners.delete(listener); };
    },
    subscribeContentPatches: async listener => {
      if (disposed) throw codeError("component.port_retired");
      patchListeners.add(listener); schedulePoll(); return () => { patchListeners.delete(listener); };
    },
    writeFile: async () => { throw codeError("remote.component_write_file_unsupported"); },
  });

  const userDataBulk = createComponentUserDataBulkPort({
    beginReplace: request => call("userDataReplaceBegin", { ...request }),
    appendReplace: request => call("userDataReplaceChunk", { ...request }),
    sealReplace: request => call("userDataReplaceSeal", { ...request }),
    replaceSealed: request => call("userDataReplaceSealed", { ...request }),
    read: request => call("userDataBulkRead", { ...request }),
    list: request => call("userDataBulkList", { ...request }),
    readResult: request => call("userDataResultRead", { ...request }),
    releaseResult: request => call("userDataResultRelease", { ...request }),
  }, () => !disposed);
  const nativeTools: ComponentNativeToolPort = Object.freeze<ComponentNativeToolPort>({
    support: () => call("toolSupport", {}),
    ...userDataBulk,
    userDataDelete: request => call("userDataDelete", { ...request }),
    annotationList: request => call("annotationList", { ...request }),
    annotationUpsert: request => call("annotationUpsert", { ...request }),
    annotationDelete: request => call("annotationDelete", { ...request }),
    taskSubmit: request => call("taskSubmit", { ...request }),
    taskGet: request => call("taskGet", { ...request }),
    taskList: request => call("taskList", { ...request }),
    taskCancel: request => call("taskCancel", { ...request }),
    taskTerminalReportPull: request => call("taskTerminalReportPull", { ...request }),
    taskTerminalReportAck: request => call("taskTerminalReportAck", { ...request }),
    taskAdmissionStatus: request => call("taskAdmissionStatus", { ...request }),
    files: Object.freeze({
      select: request => call("fileSelect", { request }),
      enumerate: request => call("fileEnumerate", { ...request }),
      read: request => call("fileRead", { ...request }),
      prepareAssetReference: request => call("filePrepareAsset", { ...request }),
      saveBegin: request => call("fileSaveBegin", { ...request }),
      saveChunk: request => call("fileSaveChunk", { ...request, bytes: [...request.bytes] }),
      saveFinish: request => call("fileSaveFinish", { ...request }),
      release: request => call("fileRelease", { references: [...request.references] }),
      renew: request => call("fileRenew", { references: [...request.references] }),
    }),
  });
  const nativeMedia: ComponentNativeMediaPort = Object.freeze<ComponentNativeMediaPort>({
    open: request => call("localMediaOpen", { ...request }),
    release: request => call("localMediaRelease", { ...request }),
    fingerprint: request => call("localMediaFingerprint", { ...request }),
    openCanonicalFile: request => {
      scope(request.instance_id, request.component_id);
      const keys = ["component_id", "instance_id", "call_id", "directory_ref", "cursor",
        "entry_ref", "expected_revision", "kind"];
      if (Object.keys(request).length !== keys.length || Object.keys(request).some(key => !keys.includes(key))) {
        throw codeError("media_source.request_invalid");
      }
      const args = readCanonicalFileSeed({ call_id: request.call_id, directory_ref: request.directory_ref,
        cursor: request.cursor, entry_ref: request.entry_ref, expected_revision: request.expected_revision,
        kind: request.kind }, "media_source.request_invalid")!;
      return call("canonicalFileMediaOpen", { ...args });
    },
  });

  return Object.freeze({
    bootstrap, backend, receive, nativeTools, nativeMedia, extension,
    isCurrent: () => !disposed,
    reportDiagnostic: (cause: string) => call<void>("reportDiagnostic", { cause }),
    setVisible: (next: boolean) => {
      visible = next === true;
      if (!visible && pollTimer !== undefined) { clearTimeout(pollTimer); pollTimer = undefined; }
      if (visible) schedulePoll();
    },
    dispose: () => {
      disposed = true;
      if (pollTimer !== undefined) clearTimeout(pollTimer);
      commandListeners.clear(); patchListeners.clear();
      rpc.dispose();
      // No cancel, close-instance, session-close, or acknowledgement is emitted by detachment.
    },
  });
}

export function installComponentAuthorPort<Extension = undefined>(
  extend?: (rpc: ReturnType<typeof createComponentAuthorRpc>) => Extension,
) {
  const realm = window as unknown as {
    __YICHEN_COMPONENT_BOOTSTRAP__: unknown;
    __YICHEN_COMPONENT_VISIBLE__?: boolean;
    ipc: { postMessage: (message: string) => void };
  };
  const postMessage = realm.ipc.postMessage.bind(realm.ipc);
  const port = createComponentAuthorPort(realm.__YICHEN_COMPONENT_BOOTSTRAP__, postMessage, extend);
  port.setVisible(realm.__YICHEN_COMPONENT_VISIBLE__ !== false);
  Object.defineProperty(window, "__YICHEN_COMPONENT_REPLY__", { value: port.receive, configurable: false, writable: false });
  Object.defineProperty(window, "__YICHEN_COMPONENT_VISIBILITY__", { value: port.setVisible, configurable: false, writable: false });
  window.addEventListener("pagehide", port.dispose, { once: true });
  return port;
}
