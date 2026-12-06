import type { ComponentAuthorRuntimePort } from "./component-authoring-api.js";
import {
  componentUserDataDocumentRelativePath,
  createComponentUserDataDocumentStore,
  requireStandardComponentUserDataTool,
  withComponentUserDataDocumentOperation,
} from "./component-standard-tools/component-user-data.js";
import { requireStandardLlmWorkbenchTool } from "./component-standard-tools/llm-workbench.js";
import type { ComponentWorkbenchPrivateTools } from "../platform/private-tool-composition-runtime.js";
import { createLocalComponentDocumentBroker } from "./component-local-bundle-document-broker.js";
import { createLocalComponentPrivateBroker } from "./component-local-bundle-private-broker.js";
import { localComponentBundleError } from "./component-local-bundle-contract.js";
import { localComponentNamespaceGuard } from "./component-local-bundle-namespace-guard.js";
import type { UserDataDocumentStore } from "../tools/component-user-data/document-store.js";
import { requireStandardFilePickerTool } from "./component-standard-tools/system-file-picker.js";
import { createLocalComponentResourceSaveBroker } from "./component-local-bundle-resource-save.js";

const DOCUMENT_METHODS = new Set([
  "documentPath", "documentLoad", "documentResultRead", "documentResultRelease",
  "documentSaveBegin", "documentSaveChunk", "documentSaveCommit", "documentSaveRelease",
  "documentOperationBegin", "documentOperationEnd", "documentCollect",
]);

/** Main-realm assembly only. Installed author code never imports this module. */
export function createLocalComponentBundleBroker(ports: Readonly<{
  runtime: ComponentAuthorRuntimePort;
  /** Canonical native person/component data domain, not a child field. */
  dataOwnerScope: object;
  isCurrent: () => boolean;
  notify: Parameters<typeof createLocalComponentPrivateBroker>[0]["notify"];
}>) {
  const { runtime } = ports;
  const stores = new Map<string, Readonly<{ store: UserDataDocumentStore; root: Promise<string>; ready: Promise<void> }>>();
  const namespaceGuard = localComponentNamespaceGuard(ports.dataOwnerScope);
  let retired = false;
  const current = () => !retired && ports.isCurrent();
  const workbench = () => requireStandardLlmWorkbenchTool(runtime);
  const resourceSaves = createLocalComponentResourceSaveBroker({
    isCurrent: current,
    save: request => requireStandardFilePickerTool(runtime).saveResourceFile(request),
  });
  const privateTools = (): ComponentWorkbenchPrivateTools => {
    const tools = workbench().privateTools;
    if (tools === undefined) throw localComponentBundleError("component.local_bundle.private_tools_unavailable");
    return tools;
  };
  const privateBroker = createLocalComponentPrivateBroker({
    tools: Object.freeze({
      prepare: async request => {
        for (const resource of request.document_resources ?? []) {
          store(resource.namespace);
          await stores.get(resource.namespace)!.ready;
        }
        return privateTools().prepare(request);
      },
      recoverPrepare: key => privateTools().recoverPrepare(key),
      releaseUnused: key => privateTools().releaseUnused(key),
    }),
    isCurrent: current,
    withRaw: namespaceGuard.withRaw,
    notify: event => {
      if (event.kind === "private_task_interrupted") void documents.interruptOwner(event.handle_ref).catch(() => undefined);
      ports.notify(event);
    },
  });
  const store = (namespace: string) => {
    const existing = stores.get(namespace);
    if (existing !== undefined) return existing.store;
    const document = createComponentUserDataDocumentStore(runtime, namespace);
    const root = componentUserDataDocumentRelativePath(runtime, namespace);
    const ready = namespaceGuard.register(root);
    void ready.catch(() => undefined);
    const guarded = Object.freeze<UserDataDocumentStore>({
      load: async () => { await ready; return document.load(); },
      save: async (revision, bytes) => { await ready; return document.save(revision, bytes); },
    });
    stores.set(namespace, { store: guarded, root, ready });
    return guarded;
  };
  const documents = createLocalComponentDocumentBroker({
    store,
    verifyOwner: privateBroker.verifyOwner,
    path: async namespace => { store(namespace); await stores.get(namespace)!.ready; return stores.get(namespace)!.root; },
    operate: async (namespace, owner, work) => {
      store(namespace);
      await stores.get(namespace)!.ready;
      if (owner.port_kind !== "component") throw localComponentBundleError("component.local_bundle.component_document_port_required");
      const nativeOwner = await privateBroker.ownerForDocumentOperation(owner.owner_ref);
      return withComponentUserDataDocumentOperation(runtime, namespace, nativeOwner.componentUserDataPort(owner.resource_ref), work);
    },
  }, current);
  const raw = async <T>(path: string, mutating: boolean, work: (data: ReturnType<typeof requireStandardComponentUserDataTool>) => Promise<T>): Promise<T> => {
    if (!current()) throw localComponentBundleError("component.local_bundle.port_retired");
    return namespaceGuard.withRaw(path, mutating, () => work(requireStandardComponentUserDataTool(runtime)));
  };
  return Object.freeze({
    dispatch: (method: string, args: unknown): Promise<unknown> => DOCUMENT_METHODS.has(method)
      ? documents.dispatch(method, args) : resourceSaves.handles(method)
        ? resourceSaves.dispatch(method, args) : privateBroker.dispatch(method, args),
    userData: Object.freeze({
      list: (path: string) => raw(path, false, data => data.list(path)),
      read: (path: string) => raw(path, false, data => data.read(path)),
      atomicReplace: (path: string, bytes: readonly number[]) => raw(path, true, data => data.atomicReplace(path, bytes)),
      delete: (path: string) => raw(path, true, data => data.delete(path)),
    }),
    workbench,
    /** Authoritative source/realm retirement only; not hide or Workbench restart. */
    retire: async () => {
      retired = true;
      await Promise.all([privateBroker.retire(), documents.retire(), resourceSaves.retire()]);
      stores.clear();
    },
  });
}
