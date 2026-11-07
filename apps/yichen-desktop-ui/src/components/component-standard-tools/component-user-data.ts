import type {
  ComponentUserDataEntry,
  ComponentUserDataHandle,
} from "../../platform/component-user-data-runtime.js";
import {
  collectUserDataDocumentOperationGarbage,
  createUserDataDocumentStore,
  runUserDataDocumentStoreOperation,
  type UserDataDocumentOperationPort,
  type UserDataDocumentStore,
  userDataDocumentSha256,
} from "../../tools/component-user-data/document-store.js";
import {
  requireStandardComponentUserDataTool as requireHostComponentUserDataTool,
  type StandardComponentUserDataTool,
} from "../../tools/standard-tools/component-user-data.js";
import type { ComponentAuthorRuntimePort } from "../component-authoring-api.js";
import {
  assertComponentStandardToolFeature,
  requireComponentStandardToolAuthorization,
} from "../component-standard-tool-authority.js";

export type ComponentUserDataTool = ComponentUserDataHandle;

const authorizedTools = new WeakMap<
  ComponentAuthorRuntimePort,
  ComponentUserDataTool
>();

/** Metadata only; it exposes no port and does not create a writer or grant. */
export async function componentUserDataDocumentRelativePath(
  runtime: ComponentAuthorRuntimePort,
  namespace: string,
): Promise<string> {
  const entry = documentStores.get(runtime)?.get(namespace);
  if (entry === undefined)
    throw new Error("component.user_data.document_owner_required");
  return entry.root;
}

export function requireStandardComponentUserDataTool(
  runtime: ComponentAuthorRuntimePort,
): ComponentUserDataTool {
  const existing = authorizedTools.get(runtime);
  if (existing !== undefined) return existing;
  const host: StandardComponentUserDataTool =
    requireHostComponentUserDataTool();
  const authorization = requireComponentStandardToolAuthorization(
    runtime,
    host.packageId,
    host.featureSlices,
  );
  const scoped = host.forScope({
    componentId: runtime.componentId,
    instanceId: runtime.instanceId,
  });
  const tool: ComponentUserDataTool = Object.freeze({
    list: (relativePath) => {
      assertComponentStandardToolFeature(authorization, "user_data.list");
      return scoped.list(relativePath);
    },
    read: (relativePath) => {
      assertComponentStandardToolFeature(authorization, "user_data.read");
      return scoped.read(relativePath);
    },
    atomicReplace: (relativePath, bytes) => {
      assertComponentStandardToolFeature(
        authorization,
        "user_data.atomic_replace",
      );
      return scoped.atomicReplace(relativePath, bytes);
    },
    delete: (relativePath) => {
      assertComponentStandardToolFeature(authorization, "user_data.delete");
      return scoped.delete(relativePath);
    },
  });
  authorizedTools.set(runtime, tool);
  return tool;
}

export type { ComponentUserDataEntry };
export { collectUserDataDocumentOperationGarbage, userDataDocumentSha256 };

type DocumentStoreEntry = Readonly<{
  store: UserDataDocumentStore;
  root: Promise<string>;
}>;
const documentStores = new WeakMap<
  ComponentAuthorRuntimePort,
  Map<string, DocumentStoreEntry>
>();

/** Framework-only: retain the actual registered writer, never look it up by claimed IDs. */
export async function resolveComponentUserDataDocumentOperation(
  runtime: ComponentAuthorRuntimePort,
  namespace: string,
): Promise<
  Readonly<{
    relativePath: string;
    operation: <T>(
      port: UserDataDocumentOperationPort,
      work: (operation: UserDataDocumentStore) => Promise<T>,
    ) => Promise<T>;
  }>
> {
  const entry = documentStores.get(runtime)?.get(namespace);
  if (entry === undefined)
    throw new Error("component.user_data.document_owner_required");
  return Object.freeze({
    relativePath: await entry.root,
    operation: <T>(
      port: UserDataDocumentOperationPort,
      work: (operation: UserDataDocumentStore) => Promise<T>,
    ) => runUserDataDocumentStoreOperation(entry.store, port, work),
  });
}

/** The host instance service must own the single writer for this document. */
export function createComponentUserDataDocumentStore(
  runtime: ComponentAuthorRuntimePort,
  namespace: string,
): UserDataDocumentStore {
  if (
    !/^[a-z][a-z0-9-]{0,63}$/u.test(namespace) ||
    runtime.acquireInstanceService === undefined
  )
    throw new Error("component.user_data.document_owner_required");
  let stores = documentStores.get(runtime);
  if (!stores) {
    stores = new Map();
    documentStores.set(runtime, stores);
  }
  const existing = stores.get(namespace);
  if (existing) return existing.store;
  const data = requireStandardComponentUserDataTool(runtime);
  const root = userDataDocumentSha256(
    new TextEncoder().encode(runtime.instanceId),
  ).then((digest) => `instances/i-${digest}/${namespace}`);
  const store = createUserDataDocumentStore({
    read: async (path) => data.read(`${await root}/${path}`),
    atomicReplace: async (path, bytes) =>
      data.atomicReplace(`${await root}/${path}`, bytes),
    list: async (path) => data.list(`${await root}/${path}`),
    delete: async (path) => data.delete(`${await root}/${path}`),
  });
  stores.set(namespace, { store, root });
  return store;
}

/** Host composition only: the supplied native role owns authority, not this helper. */
export async function withComponentUserDataDocumentOperation<T>(
  runtime: ComponentAuthorRuntimePort,
  namespace: string,
  grantedComponentPort: UserDataDocumentOperationPort,
  work: (operation: UserDataDocumentStore) => Promise<T>,
): Promise<T> {
  const entry = documentStores.get(runtime)?.get(namespace);
  if (entry === undefined)
    throw new Error("component.user_data.document_owner_required");
  const read = grantedComponentPort.read.bind(grantedComponentPort);
  const atomicReplace =
    grantedComponentPort.atomicReplace.bind(grantedComponentPort);
  const list = grantedComponentPort.list.bind(grantedComponentPort);
  const deleteFile = grantedComponentPort.delete?.bind(grantedComponentPort);
  const prefix = `${await entry.root}/`;
  return runUserDataDocumentStoreOperation(
    entry.store,
    {
      read: (path) => read(prefix + path),
      atomicReplace: (path, bytes) => atomicReplace(prefix + path, bytes),
      list: (path) => list(prefix + path),
      ...(deleteFile === undefined
        ? {}
        : { delete: (path: string) => deleteFile(prefix + path) }),
    },
    work,
  );
}

export type {
  UserDataDocumentGarbageCollection,
  UserDataDocumentOperationPort,
  UserDataDocumentSnapshot,
  UserDataDocumentStore,
} from "../../tools/component-user-data/document-store.js";
