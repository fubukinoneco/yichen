import type { ComponentAuthorRuntimePort } from "./component-authoring-api.js";
import type { UserDataDocumentStore, UserDataDocumentSnapshot, UserDataDocumentGarbageCollection } from "../tools/component-user-data/document-store.js";
import type { ComponentLlmWorkbenchHandle } from "../platform/component-llm-workbench-runtime.js";
import type { ComponentWorkbenchPrivateTools } from "../platform/private-tool-composition-runtime.js";

export const LOCAL_COMPONENT_TRANSFER_CHUNK_BYTES = 32 * 1024;
export const LOCAL_COMPONENT_DOCUMENT_MAX_BYTES = 16 * 1024 * 1024;

export type LocalComponentOwnerDocumentRef = Readonly<{
  owner_ref: string;
  resource_ref: string;
  port_kind: "component" | "resource";
}>;

export type LocalComponentDocumentBinding = Readonly<{
  namespace: string;
  operation_ref?: string;
}>;

export type LocalComponentDocumentResult = Readonly<{
  result_ref: string;
  revision: number;
  recovered: boolean;
  size_bytes: number | null;
  sha256: string | null;
}>;

export type LocalComponentDocumentSave = LocalComponentDocumentBinding & Readonly<{
  call_id: string;
  expected_revision: number;
  size_bytes: number;
  sha256: string;
}>;

export type LocalComponentDocumentBridge = Readonly<{
  path(namespace: string): Promise<string>;
  load(binding: LocalComponentDocumentBinding): Promise<LocalComponentDocumentResult>;
  readResult(resultRef: string, offset: number): Promise<Readonly<{
    result_ref: string;
    offset: number;
    bytes: readonly number[];
  }>>;
  releaseResult(resultRef: string): Promise<void>;
  beginSave(request: LocalComponentDocumentSave): Promise<Readonly<{ stage_ref: string; next_offset: number }>>;
  appendSave(stageRef: string, offset: number, bytes: readonly number[]): Promise<Readonly<{ next_offset: number }>>;
  commitSave(stageRef: string): Promise<LocalComponentDocumentResult>;
  releaseSave(stageRef: string): Promise<void>;
  beginOperation(namespace: string, owner: LocalComponentOwnerDocumentRef): Promise<string>;
  endOperation(operationRef: string): Promise<void>;
  collect(binding: LocalComponentDocumentBinding & Readonly<{ operation_ref: string }>): Promise<UserDataDocumentGarbageCollection>;
}>;

export type LocalComponentBundleTools = Readonly<{
  runtime: ComponentAuthorRuntimePort;
  userData: Readonly<{
    list(path: string): Promise<readonly { name: string; kind: "file" | "directory"; size_bytes: number | null }[]>;
    read(path: string): Promise<Uint8Array | null>;
    atomicReplace(path: string, bytes: readonly number[]): Promise<void>;
    delete(path: string): Promise<void>;
  }>;
  workbench: ComponentLlmWorkbenchHandle;
  documents: LocalComponentDocumentBridge;
}>;

export type LocalComponentDocumentOperationHost = Readonly<{
  store(namespace: string): UserDataDocumentStore;
  path(namespace: string): Promise<string>;
  /** Original native loan proof, only for operation-owned transport results. */
  verifyOwner(ownerRef: string): Promise<void>;
  operate<T>(
    namespace: string,
    owner: LocalComponentOwnerDocumentRef,
    work: (store: UserDataDocumentStore) => Promise<T>,
  ): Promise<T>;
}>;

export type LocalComponentPrivateTools = NonNullable<ComponentWorkbenchPrivateTools>;
export type { UserDataDocumentSnapshot };

const bindings = new WeakMap<ComponentAuthorRuntimePort, LocalComponentBundleTools>();
const ownerPorts = new WeakMap<object, LocalComponentOwnerDocumentRef>();

/** Framework bootstrap association; the native receiver remains the authority. */
export function bindLocalComponentBundleTools(binding: LocalComponentBundleTools): void {
  if (bindings.has(binding.runtime)) throw new Error("component.local_bundle.already_bound");
  bindings.set(binding.runtime, Object.freeze(binding));
}

export function localComponentBundleTools(runtime: ComponentAuthorRuntimePort): LocalComponentBundleTools {
  const binding = bindings.get(runtime);
  if (binding === undefined) throw new Error("component.local_bundle.runtime_unbound");
  return binding;
}

export function markLocalComponentOwnerPort(port: object, owner: LocalComponentOwnerDocumentRef): void {
  if (ownerPorts.has(port)) throw new Error("component.local_bundle.owner_port_conflict");
  ownerPorts.set(port, Object.freeze({ ...owner }));
}

export function localComponentOwnerPort(port: object): LocalComponentOwnerDocumentRef {
  const owner = ownerPorts.get(port);
  if (owner === undefined) throw new Error("component.local_bundle.owner_port_required");
  return owner;
}

export function localComponentBundleError(code: string): Error {
  return Object.assign(new Error(code), { code });
}

export function localComponentNamespace(value: string): void {
  if (!/^[a-z][a-z0-9-]{0,63}$/u.test(value))
    throw localComponentBundleError("component.user_data.document_owner_required");
}

export async function localComponentSha256(bytes: Uint8Array): Promise<string> {
  const digest = await crypto.subtle.digest("SHA-256", new Uint8Array(bytes).buffer);
  return Array.from(new Uint8Array(digest), value => value.toString(16).padStart(2, "0")).join("");
}

export function localComponentBytes(value: unknown, maximum: number): value is readonly number[] {
  return Array.isArray(value) && value.length <= maximum
    && value.every(byte => Number.isInteger(byte) && byte >= 0 && byte <= 255);
}
