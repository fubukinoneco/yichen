import type { ComponentAuthorRuntimePort } from "./component-authoring-api.js";
import type { ComponentUserDataHandle } from "../platform/component-user-data-runtime.js";
import type {
  UserDataDocumentGarbageCollection,
  UserDataDocumentOperationPort,
  UserDataDocumentSnapshot,
  UserDataDocumentStore,
} from "../tools/component-user-data/document-store.js";
import {
  assertComponentStandardToolFeature,
  requireComponentStandardToolAuthorization,
} from "./component-standard-tool-authority.js";
import {
  LOCAL_COMPONENT_DOCUMENT_MAX_BYTES,
  LOCAL_COMPONENT_TRANSFER_CHUNK_BYTES,
  localComponentBundleError,
  localComponentBundleTools,
  localComponentBytes,
  localComponentNamespace,
  localComponentOwnerPort,
  localComponentSha256,
  type LocalComponentDocumentBinding,
  type LocalComponentDocumentBridge,
  type LocalComponentDocumentResult,
} from "./component-local-bundle-contract.js";

export type { ComponentUserDataEntry } from "../platform/component-user-data-runtime.js";
export type { UserDataDocumentGarbageCollection, UserDataDocumentOperationPort, UserDataDocumentSnapshot, UserDataDocumentStore };
export type ComponentUserDataTool = ComponentUserDataHandle;
export const userDataDocumentSha256 = localComponentSha256;

const stores = new WeakMap<ComponentAuthorRuntimePort, Map<string, UserDataDocumentStore>>();
const registrations = new WeakMap<ComponentAuthorRuntimePort, Map<string, Promise<string>>>();
const operationBindings = new WeakMap<UserDataDocumentStore, Readonly<{
  bridge: LocalComponentDocumentBridge;
  binding: LocalComponentDocumentBinding & Readonly<{ operation_ref: string }>;
}>>();

export function requireStandardComponentUserDataTool(runtime: ComponentAuthorRuntimePort): ComponentUserDataTool {
  const binding = localComponentBundleTools(runtime);
  const authorization = requireComponentStandardToolAuthorization(runtime, "yichen.component_user_data", [
    "user_data.atomic_replace", "user_data.delete", "user_data.list", "user_data.read",
  ]);
  return Object.freeze({
    list: path => { assertComponentStandardToolFeature(authorization, "user_data.list"); return binding.userData.list(path); },
    read: path => { assertComponentStandardToolFeature(authorization, "user_data.read"); return binding.userData.read(path); },
    atomicReplace: (path, bytes) => { assertComponentStandardToolFeature(authorization, "user_data.atomic_replace"); return binding.userData.atomicReplace(path, bytes); },
    delete: path => { assertComponentStandardToolFeature(authorization, "user_data.delete"); return binding.userData.delete(path); },
  });
}

async function receiveDocument(
  bridge: LocalComponentDocumentBridge,
  result: LocalComponentDocumentResult,
): Promise<UserDataDocumentSnapshot> {
  if (typeof result.result_ref !== "string" || result.result_ref.length === 0
    || !Number.isSafeInteger(result.revision) || result.revision < 0 || typeof result.recovered !== "boolean"
    || (result.size_bytes === null) !== (result.sha256 === null)
    || result.size_bytes !== null && (!Number.isSafeInteger(result.size_bytes)
      || result.size_bytes < 1 || result.size_bytes > LOCAL_COMPONENT_DOCUMENT_MAX_BYTES)
    || result.sha256 !== null && !/^[0-9a-f]{64}$/u.test(result.sha256))
    throw localComponentBundleError("component.local_bundle.document_response_invalid");
  const bytes = result.size_bytes === null ? null : new Uint8Array(result.size_bytes);
  if (bytes !== null) {
    for (let offset = 0; offset < bytes.length; offset += LOCAL_COMPONENT_TRANSFER_CHUNK_BYTES) {
      const chunk = await bridge.readResult(result.result_ref, offset);
      if (chunk.result_ref !== result.result_ref || chunk.offset !== offset
        || !localComponentBytes(chunk.bytes, LOCAL_COMPONENT_TRANSFER_CHUNK_BYTES)
        || chunk.bytes.length !== Math.min(LOCAL_COMPONENT_TRANSFER_CHUNK_BYTES, bytes.length - offset))
        throw localComponentBundleError("component.local_bundle.document_response_invalid");
      bytes.set(chunk.bytes, offset);
    }
    if (await localComponentSha256(bytes) !== result.sha256)
      throw localComponentBundleError("component.local_bundle.document_response_invalid");
  }
  // Releasing transport-only bytes cannot change the verified business snapshot.
  await bridge.releaseResult(result.result_ref).catch(() => undefined);
  return Object.freeze({ revision: result.revision, recovered: result.recovered, bytes });
}

function documentProxy(bridge: LocalComponentDocumentBridge, binding: LocalComponentDocumentBinding): UserDataDocumentStore {
  let pending: Readonly<{ expected: number; bytes: Uint8Array; callId: string; stageRef?: string; offset: number }> | undefined;
  let saving = false;
  const current = () => {
    if (binding.operation_ref !== undefined && !operationBindings.has(proxy))
      throw localComponentBundleError("component.local_bundle.document_operation_retired");
  };
  const proxy = Object.freeze<UserDataDocumentStore>({
    load: async () => { current(); return receiveDocument(bridge, await bridge.load(binding)); },
    save: async (expectedRevision, input) => {
      current();
      if (!Number.isSafeInteger(expectedRevision) || expectedRevision < 0 || !(input instanceof Uint8Array)
        || input.byteLength < 1 || input.byteLength > LOCAL_COMPONENT_DOCUMENT_MAX_BYTES)
        throw localComponentBundleError("user_data.document.invalid_input");
      if (saving) throw localComponentBundleError("component.local_bundle.document_save_pending");
      if (pending !== undefined && (pending.expected !== expectedRevision || pending.bytes.length !== input.length
        || !pending.bytes.every((value, index) => value === input[index])))
        throw localComponentBundleError("component.local_bundle.document_save_unconfirmed");
      pending ??= { expected: expectedRevision, bytes: new Uint8Array(input), callId: crypto.randomUUID(), offset: 0 };
      saving = true;
      try {
        if (pending.stageRef === undefined) {
          const response = await bridge.beginSave({ ...binding, call_id: pending.callId,
            expected_revision: expectedRevision, size_bytes: pending.bytes.length, sha256: await localComponentSha256(pending.bytes) });
          if (typeof response.stage_ref !== "string" || response.next_offset !== 0)
            throw localComponentBundleError("component.local_bundle.document_response_invalid");
          pending = { ...pending, stageRef: response.stage_ref };
        }
        while (pending.offset < pending.bytes.length) {
          const offset = pending.offset;
          const end = Math.min(offset + LOCAL_COMPONENT_TRANSFER_CHUNK_BYTES, pending.bytes.length);
          const response = await bridge.appendSave(pending.stageRef!, offset, Array.from(pending.bytes.subarray(offset, end)));
          if (response.next_offset !== end) throw localComponentBundleError("component.local_bundle.document_response_invalid");
          pending = { ...pending, offset: end };
        }
        const result = await receiveDocument(bridge, await bridge.commitSave(pending.stageRef!));
        await bridge.releaseSave(pending.stageRef!).catch(() => undefined);
        pending = undefined;
        return result;
      } finally { saving = false; }
    },
  });
  if (binding.operation_ref !== undefined) operationBindings.set(proxy, { bridge, binding: { ...binding, operation_ref: binding.operation_ref } });
  return proxy;
}

export function createComponentUserDataDocumentStore(runtime: ComponentAuthorRuntimePort, namespace: string): UserDataDocumentStore {
  localComponentNamespace(namespace);
  requireStandardComponentUserDataTool(runtime);
  let registered = stores.get(runtime);
  if (registered === undefined) { registered = new Map(); stores.set(runtime, registered); }
  const existing = registered.get(namespace);
  if (existing !== undefined) return existing;
  const proxy = documentProxy(localComponentBundleTools(runtime).documents, { namespace });
  registered.set(namespace, proxy);
  let pending = registrations.get(runtime);
  if (pending === undefined) { pending = new Map(); registrations.set(runtime, pending); }
  const registration = localComponentBundleTools(runtime).documents.path(namespace);
  pending.set(namespace, registration);
  void registration.catch(() => undefined);
  return proxy;
}

export async function ensureLocalComponentDocuments(runtime: ComponentAuthorRuntimePort, namespaces: readonly string[]): Promise<void> {
  for (const namespace of namespaces) {
    const registered = registrations.get(runtime)?.get(namespace);
    if (registered === undefined) throw localComponentBundleError("component.user_data.document_owner_required");
    await registered;
  }
}

export async function componentUserDataDocumentRelativePath(runtime: ComponentAuthorRuntimePort, namespace: string): Promise<string> {
  if (!stores.get(runtime)?.has(namespace)) throw localComponentBundleError("component.user_data.document_owner_required");
  return registrations.get(runtime)!.get(namespace)!;
}

/** The callback stays in this realm; the broker owns the one original store queue. */
export async function withComponentUserDataDocumentOperation<T>(
  runtime: ComponentAuthorRuntimePort,
  namespace: string,
  grantedPort: UserDataDocumentOperationPort,
  work: (operation: UserDataDocumentStore) => Promise<T>,
): Promise<T> {
  if (!stores.get(runtime)?.has(namespace)) throw localComponentBundleError("component.user_data.document_owner_required");
  const bridge = localComponentBundleTools(runtime).documents;
  const operationRef = await bridge.beginOperation(namespace, localComponentOwnerPort(grantedPort));
  const proxy = documentProxy(bridge, { namespace, operation_ref: operationRef });
  let result: T;
  try { result = await work(proxy); }
  catch (error) {
    operationBindings.delete(proxy);
    try { await bridge.endOperation(operationRef); }
    catch (cleanup) { throw new AggregateError([error, cleanup], "component.local_bundle.document_operation_unconfirmed"); }
    throw error;
  }
  operationBindings.delete(proxy);
  await bridge.endOperation(operationRef);
  return result;
}

export function resolveComponentUserDataDocumentOperation(): never {
  throw localComponentBundleError("component.local_bundle.framework_operation_required");
}

export function collectUserDataDocumentOperationGarbage(operation: UserDataDocumentStore): Promise<UserDataDocumentGarbageCollection> {
  const scoped = operationBindings.get(operation);
  if (scoped === undefined) return Promise.reject(localComponentBundleError("user_data.document.operation_required"));
  return scoped.bridge.collect(scoped.binding);
}
