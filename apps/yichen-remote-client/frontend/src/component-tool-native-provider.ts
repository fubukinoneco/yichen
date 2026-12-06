import type { RemoteComponentStandardToolSupport } from "../../../../.tmp/yichen-contracts/index.js";
import type { componentUserDataRuntime, ComponentUserDataEntry } from "../../../yichen-desktop-ui/src/platform/component-user-data-runtime.js";
import type { componentLlmWorkbenchRuntime } from "../../../yichen-desktop-ui/src/platform/component-llm-workbench-runtime.js";
import type { ComponentWorkbenchAdmissionStatus } from "../../../yichen-desktop-ui/src/platform/component-workbench-remote-recovery.js";
import type { AnnotationObjectScope, AnnotationPage, AnnotationRecord, AnnotationScope, AnnotationStoreHandle } from "../../../yichen-desktop-ui/src/tools/annotation-store/index.js";
import { createComponentNativeFileProvider, type ComponentNativeFilePort } from "./component-native-file-provider.js";
import { bindComponentToolProviders, requireToolCallback, type ComponentToolProviders, type ComponentToolScope } from "./component-tools/dispatcher.js";
import { consumeComponentToolSupport } from "./component-tools/support.js";

type UserDataPath = Readonly<{ relative_path: string }>;
type AnnotationList = Readonly<{
  object: AnnotationObjectScope;
  input: Readonly<{ cursor: string | null; limit: number; include_deleted: boolean }>;
}>;
type AnnotationUpsert = Readonly<{
  object: AnnotationObjectScope;
  input: Readonly<{ mutation_id: string; expected_revision: number; record_id: string; record_type: "note" | "bookmark";
    anchor: AnnotationRecord["anchor"]; body: string }>;
}>;
type AnnotationDelete = Readonly<{
  object: AnnotationObjectScope;
  input: Readonly<{ mutation_id: string; expected_revision: number; record_id: string }>;
}>;
type Workbench = Omit<typeof componentLlmWorkbenchRuntime, "subscribeReadiness" | "privateTools">;
type MutableCallbacks<T> = { -readonly [K in keyof T]?: T[K] };
type TaskRequest<K extends keyof Workbench> = Parameters<Workbench[K]>[1];
type TaskResult<K extends keyof Workbench> = ReturnType<Workbench[K]>;

// Only actual, finite native callbacks enter this adapter. Scope, member,
// device, source, permission and wire mutation keys are never JS arguments.
export type ComponentNativeToolPort = Readonly<{
  support(): Promise<RemoteComponentStandardToolSupport>;
  userDataList?(request: UserDataPath): Promise<Readonly<{ entries: ReadonlyArray<ComponentUserDataEntry> }>>;
  userDataRead?(request: UserDataPath): Promise<Readonly<{ bytes: ReadonlyArray<number> | Uint8Array | null }>>;
  userDataAtomicReplace?(request: UserDataPath & Readonly<{ bytes: ReadonlyArray<number> | Uint8Array }>): Promise<Readonly<{ applied: true }>>;
  userDataDelete?(request: UserDataPath): Promise<Readonly<{ applied: true }>>;
  annotationList?(request: AnnotationList): Promise<AnnotationPage>;
  annotationUpsert?(request: AnnotationUpsert): Promise<AnnotationRecord>;
  annotationDelete?(request: AnnotationDelete): Promise<AnnotationRecord>;
  taskSubmit?(request: TaskRequest<"taskSubmit">): TaskResult<"taskSubmit">;
  taskGet?(request: TaskRequest<"taskGet">): TaskResult<"taskGet">;
  taskList?(request: TaskRequest<"taskList">): TaskResult<"taskList">;
  taskCancel?(request: TaskRequest<"taskCancel">): TaskResult<"taskCancel">;
  taskTerminalReportPull?(request: TaskRequest<"terminalReportPull">): TaskResult<"terminalReportPull">;
  taskTerminalReportAck?(request: TaskRequest<"terminalReportAck">): TaskResult<"terminalReportAck">;
  taskAdmissionStatus?(request: Readonly<{ caller_idempotency_key: string }>): Promise<ComponentWorkbenchAdmissionStatus>;
  files?: ComponentNativeFilePort;
}>;

function error(code: string): Error { return Object.assign(new Error(code), { code }); }

export function createComponentNativeToolProviders(
  captured: ComponentToolScope,
  native: ComponentNativeToolPort,
  isCurrent: () => boolean,
): ComponentToolProviders {
  const scope = Object.freeze({ componentId: captured.componentId, instanceId: captured.instanceId });
  const port = Object.freeze({ ...native, files: native.files === undefined ? undefined : Object.freeze({ ...native.files }) });
  const check = (candidate: ComponentToolScope) => {
    if (!isCurrent()) throw error("component.tool_port_retired");
    if (candidate.componentId !== scope.componentId || candidate.instanceId !== scope.instanceId)
      throw error("component.tool_scope_invalid");
  };
  const settle = async <T>(operation: Promise<T>): Promise<T> => {
    const result = await operation;
    check(scope);
    return result;
  };
  const userData: MutableCallbacks<typeof componentUserDataRuntime> = {};
  if (port.userDataList !== undefined) userData.list = async (candidate, relativePath) => {
    check(candidate);
    const result = await settle(port.userDataList!({ relative_path: relativePath }));
    return Object.freeze(result.entries.map(entry => Object.freeze({ ...entry })));
  };
  if (port.userDataRead !== undefined) userData.read = async (candidate, relativePath) => {
    check(candidate);
    const result = await settle(port.userDataRead!({ relative_path: relativePath }));
    return result.bytes === null || result.bytes instanceof Uint8Array ? result.bytes : Uint8Array.from(result.bytes);
  };
  if (port.userDataAtomicReplace !== undefined) userData.atomicReplace = async (candidate, relativePath, bytes) => {
    check(candidate);
    const result = await settle(port.userDataAtomicReplace!({ relative_path: relativePath, bytes }));
    if (result.applied !== true) throw error("remote.capability_response_invalid");
  };
  if (port.userDataDelete !== undefined) userData.delete = async (candidate, relativePath) => {
    check(candidate);
    const result = await settle(port.userDataDelete!({ relative_path: relativePath }));
    if (result.applied !== true) throw error("remote.capability_response_invalid");
  };

  const annotations = port.annotationList === undefined && port.annotationUpsert === undefined && port.annotationDelete === undefined
    ? undefined : Object.freeze({
      createStore(candidate: AnnotationScope): AnnotationStoreHandle {
        check(candidate);
        const object = candidate.object === undefined ? undefined : Object.freeze({ ...candidate.object });
        const requireObject = () => {
          check(scope);
          if (object === undefined) throw error("annotation_store.object_not_ready");
          return object;
        };
        return Object.freeze<AnnotationStoreHandle>({
          durability: "persistent", objectScopeRequired: true,
          list(options = {}) {
            return settle(requireToolCallback(port.annotationList)({ object: requireObject(), input: {
              cursor: options.cursor ?? null, limit: options.limit ?? 50, include_deleted: options.includeDeleted ?? false,
            } }));
          },
          upsert(input) {
            return settle(requireToolCallback(port.annotationUpsert)({ object: requireObject(), input: {
              mutation_id: input.mutationId, expected_revision: input.expectedRevision, record_id: input.recordId,
              record_type: input.recordType, anchor: { ...input.anchor }, body: input.body,
            } }));
          },
          deleteRecord(input) {
            return settle(requireToolCallback(port.annotationDelete)({ object: requireObject(), input: {
              mutation_id: input.mutationId, expected_revision: input.expectedRevision, record_id: input.recordId,
            } }));
          },
        });
      },
    });

  const workbench: MutableCallbacks<Workbench> = {};
  if (port.taskSubmit !== undefined) workbench.taskSubmit = (candidate, request) => {
    check(candidate); return settle(port.taskSubmit!(request));
  };
  if (port.taskGet !== undefined) workbench.taskGet = (candidate, request) => {
    check(candidate); return settle(port.taskGet!(request));
  };
  if (port.taskList !== undefined) workbench.taskList = (candidate, request = {}) => {
    check(candidate); return settle(port.taskList!(request));
  };
  if (port.taskCancel !== undefined) workbench.taskCancel = (candidate, request) => {
    check(candidate); return settle(port.taskCancel!(request));
  };
  if (port.taskTerminalReportPull !== undefined) workbench.terminalReportPull = (candidate, request = {}) => {
    check(candidate); return settle(port.taskTerminalReportPull!(request));
  };
  if (port.taskTerminalReportAck !== undefined) workbench.terminalReportAck = (candidate, request) => {
    check(candidate); return settle(port.taskTerminalReportAck!(request));
  };
  return Object.freeze({
    userData: Object.freeze(userData), workbench: Object.freeze(workbench),
    ...(annotations === undefined ? {} : { annotations }),
    ...(port.files === undefined ? {} : { stagedFiles: createComponentNativeFileProvider(scope, port.files, isCurrent) }),
  });
}

export function bindComponentNativeToolProviders(
  captured: ComponentToolScope,
  port: ComponentNativeToolPort,
  isCurrent: () => boolean,
  projection: RemoteComponentStandardToolSupport,
) {
  if (!isCurrent()) throw error("component.tool_port_retired");
  if (projection.contract_version !== 1 || projection.component_id !== captured.componentId
    || projection.ready !== true) throw error("component.tool_unsupported");
  const support = consumeComponentToolSupport({ supportedToolIds: projection.supported_tool_ids });
  let files: ComponentNativeFilePort | undefined;
  if (port.files !== undefined) {
    const { prepareAssetReference, ...fileBase } = port.files;
    files = Object.freeze({ ...fileBase,
      ...(support.supports("yichen.system_file_picker.prepare_asset_reference") && prepareAssetReference !== undefined
        ? { prepareAssetReference } : {}),
    });
  }
  return bindComponentToolProviders({
    scope: captured, providers: createComponentNativeToolProviders(captured, { ...port, ...(files === undefined ? {} : { files }) }, isCurrent),
    assertSupported: support.assertSupported,
  });
}
