import type {
  ComponentContentState, InstanceRuntimeEntry, ComponentProjectionHandoffContext,
  ComponentAuthorRuntimePort,
} from "../../src/components/component-authoring-api.js";
import { createComponentAuthorRuntimePortCore, type ComponentAuthorRuntimeServices } from "../../src/components/component-author-runtime-core.js";
import { collectUserDataDocumentOperationGarbage, createUserDataDocumentStore, runUserDataDocumentStoreOperation, userDataDocumentSha256, type UserDataDocumentPort, type UserDataDocumentStore } from "../../src/tools/component-user-data/document-store.js";
import { ResearchReaderController } from "../../../../components/system/yichen.research_reader/frontend/controller.js";
import type { ReaderHostPorts } from "../../../../components/system/yichen.research_reader/frontend/host-ports.js";

export function memoryFiles() {
  const files = new Map<string, Uint8Array>();
  const writes: { path: string; size: number }[] = [];
  const deleted: string[] = [];
  let beforeWrite: ((path: string, bytes: Uint8Array) => Promise<void>) | null = null;
  const port: UserDataDocumentPort = {
    read: async path => files.get(path)?.slice() ?? null,
    atomicReplace: async (path, values) => {
      const bytes = Uint8Array.from(values);
      await beforeWrite?.(path, bytes);
      files.set(path, bytes); writes.push({ path, size: bytes.byteLength });
    },
    list: async path => [...files.entries()].filter(([key]) => key.startsWith(`${path}/`) && !key.slice(path.length + 1).includes("/")).map(([key, bytes]) => ({ name: key.slice(path.length + 1), kind: "file" as const, size_bytes: bytes.byteLength })),
    delete: async path => { deleted.push(path); files.delete(path); },
  };
  return { files, writes, deleted, port, beforeWrite: (hook: typeof beforeWrite) => { beforeWrite = hook; } };
}

/** Isolated test backend behind the real scoped host core, not a production host replacement. */
export function scopedRuntime(instanceId = "reader-test", services?: ComponentAuthorRuntimeServices) {
  const componentId = "yichen.research_reader";
  let entry: InstanceRuntimeEntry = { instance: { contract_version: 1, owner_kind: "component", owner_id: componentId,
    instance_id: instanceId, person_id: "test-person", workspace_id: "test-workspace", lifecycle: "active", revision: 0 }, status: null };
  let content: ComponentContentState = { snapshot: null, pending_patches: [] };
  let handoff: Parameters<ComponentAuthorRuntimePort["registerProjectionHandoff"]>[0] | null = null;
  let beforeContentPublish: (() => Promise<void>) | null = null;
  const diagnostics: string[] = [];
  const notUsed = async (): Promise<never> => { throw new Error("test.unexpected_host_call"); };
  const runtime = createComponentAuthorRuntimePortCore(componentId, instanceId, {
    backend: {
      status: async () => entry,
      publishStatus: async (_id, revision, draft) => {
        if (revision !== entry.instance.revision) throw Object.assign(new Error("CAS"), { code: "component.instance_status_revision_conflict" });
        entry = { instance: { ...entry.instance, revision: revision + 1 }, status: { ...draft, contract_version: 1, instance_id: instanceId, revision: revision + 1 } };
        return entry;
      },
      content: async () => content,
      publishContent: async (_component, _id, revision, document) => {
        await beforeContentPublish?.();
        if (revision !== (content.snapshot?.revision ?? 0)) throw new Error("component.content_revision_conflict");
        content = { snapshot: { contract_version: 1, component_id: componentId, instance_id: instanceId, revision: revision + 1, document }, pending_patches: [] };
        return content;
      },
      rejectContentPatch: notUsed, pullCommands: async () => ({ commands: [], remaining: 0 }),
      acknowledgeCommand: async (_id, commandId) => ({ acknowledged_command_id: commandId, remaining: 0 }),
      subscribeCommands: async () => () => {}, subscribeContentPatches: async () => () => {}, writeFile: notUsed,
    },
    services: services ?? {
      registerProjectionHandoff: (_component, _id, handler) => { handoff = handler; return () => { if (handoff === handler) handoff = null; }; },
      acquireInstanceResource: (_component, _id, _key, create) => { const resource = create(); return { value: resource.value, release: () => { void resource.dispose(); } }; },
      acquireInstanceService: (_component, _id, _key, create) => { const resource = create(); return { value: resource.value, release: () => { void resource.dispose(); } }; },
    },
    diagnostics: { diagnosticTraceId: () => undefined, notifyYichenDiagnostic: () => {},
      recordYichenDiagnostic: async input => { diagnostics.push(input.code); },
      recordYichenDiagnosticWithoutNotification: async input => { diagnostics.push(input.causeCode ?? input.code); } },
  });
  return { runtime, diagnostics,
    beforeContentPublish: (hook: typeof beforeContentPublish) => { beforeContentPublish = hook; },
    handoff: async (context: ComponentProjectionHandoffContext | ComponentProjectionHandoffContext["reason"] = "full_page_open") => {
      await handoff?.(typeof context === "string" ? { reason: context, resourceDisposition: "transfer", executionDisposition: "continue" } : context);
    } };
}

export function controllerFixture(storage = memoryFiles(), instanceId = "reader-test") {
  const scope = scopedRuntime(instanceId);
  const timers = new Map<ReturnType<ReaderHostPorts["schedule"]>, () => void>();
  let timerIndex = 0, taskCalls = 0, packageSaveCalls = 0, packageOpenCalls = 0;
  let imported: string | null = null, exported = "";
  let prepareSource: ReaderHostPorts["prepareSource"] = async () => null;
  let requestId: ReaderHostPorts["requestId"] = () => "test.request";
  let saveResult: Awaited<ReturnType<ReaderHostPorts["savePackage"]>> = { relativePath: "resource-data/test-person/yichen.research_reader/synthetic/reading-session.json", sha256: "b".repeat(64) };
  let saveError: Error | null = null;
  let packageSaver: ReaderHostPorts["savePackage"] | null = null;
  const unavailable = async (): Promise<never> => { taskCalls++; throw new Error("test.ai_not_available"); };
  let workbench: ReaderHostPorts["workbench"] = { taskSubmit: unavailable, taskGet: unavailable, taskList: unavailable, taskCancel: unavailable, terminalReportPull: unavailable, terminalReportAck: unavailable };
  const store = createUserDataDocumentStore(storage.port);
  const stores = new Map<string, UserDataDocumentStore>([["reading-session-v1", store]]);
  const documentStorage = new Map<string, ReturnType<typeof memoryFiles>>([["reading-session-v1", storage]]);
  const documentStore = (namespace: string) => {
    if (!/^[a-z][a-z0-9-]{0,63}$/u.test(namespace)) throw new Error("test.document_namespace_invalid");
    const existing = stores.get(namespace);
    if (existing) return existing;
    const owned = memoryFiles(); const created = createUserDataDocumentStore(owned.port);
    stores.set(namespace, created); documentStorage.set(namespace, owned); return created;
  };
  const host: ReaderHostPorts = {
    get workbench() { return workbench; },
    store, requestId: () => requestId(),
    documents: { store: documentStore, digest: userDataDocumentSha256,
      relativePath: async namespace => { if (!stores.has(namespace)) throw new Error("test.document_owner_required"); return `instances/i-${await userDataDocumentSha256(new TextEncoder().encode(instanceId))}/${namespace}`; },
      collect: collectUserDataDocumentOperationGarbage,
      withGrantedPort: (namespace, port, work) => runUserDataDocumentStoreOperation(documentStore(namespace), port, work) },
    schedule: callback => { const id = ++timerIndex as unknown as ReturnType<ReaderHostPorts["schedule"]>; timers.set(id, callback); return id; },
    cancel: id => { timers.delete(id); },
    prepareSource: control => prepareSource(control), openPackage: async () => { packageOpenCalls++; return imported; }, savePackage: async text => { packageSaveCalls++; if (saveError) throw saveError; exported = text; return packageSaver ? packageSaver(text) : saveResult; },
  };
  const controller = new ResearchReaderController(scope.runtime, host);
  return { ...scope, storage, host, controller, timers, setImport: (text: string) => { imported = text; },
    setSourcePreparation: (handler: ReaderHostPorts["prepareSource"]) => { prepareSource = handler; },
    setRequestId: (handler: ReaderHostPorts["requestId"]) => { requestId = handler; },
    setPrivateTools: (value: NonNullable<ReaderHostPorts["workbench"]["privateTools"]>) => { workbench = { ...workbench, privateTools: value }; },
    setSaveResult: (value: typeof saveResult) => { saveResult = value; }, setSaveError: (error: Error | null) => { saveError = error; }, exported: () => exported, taskCalls: () => taskCalls,
    setPackageSaver: (value: ReaderHostPorts["savePackage"]) => { packageSaver = value; },
    packageSaveCalls: () => packageSaveCalls, packageOpenCalls: () => packageOpenCalls,
    documentStorage: (namespace: string) => { documentStore(namespace); return documentStorage.get(namespace)!; } };
}
