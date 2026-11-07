import type { PrivateToolDomainOutcome } from "../tools/standard-tools/private-tool-result-adapter.js";
import type { PrivateToolJson } from "./private-tool-host-runtime.js";

export const PRIVATE_TOOL_WORKER_PROTOCOL_VERSION = 1 as const;
export const PRIVATE_TOOL_WORKER_RUNTIME_VERSION =
  "private-tool-classic-worker-v1" as const;
export const PRIVATE_TOOL_MODULE_READONLY_WORKER_RUNTIME_VERSION =
  "private-tool-module-readonly-classic-worker-v1" as const;
export const PRIVATE_TOOL_WORKER_CSP_PROFILE =
  "private-tool-no-ambient-v1" as const;
export const PRIVATE_TOOL_WORKER_MAX_MESSAGE_BYTES = 1024 * 1024;
export const PRIVATE_TOOL_WORKER_MAX_PENDING_IO = 8;
export const PRIVATE_TOOL_WORKER_MAX_FILE_BYTES = 240 * 1024;
export const PRIVATE_TOOL_WORKER_MAX_DOCUMENT_BYTES = 16 * 1024 * 1024;
export const PRIVATE_TOOL_WORKER_MAX_INPUT_LIST_ITEMS = 100;
export const PRIVATE_TOOL_WORKER_MAX_INPUT_TEXT_PAGE_BYTES = 8192;
export const PRIVATE_TOOL_WORKER_ASSET_ROOT = "assets/private-tool-workers/";
export const PRIVATE_TOOL_WORKER_PREFIX_ASSET = `${PRIVATE_TOOL_WORKER_ASSET_ROOT}bootstrap-prefix.js.txt`;
export const PRIVATE_TOOL_WORKER_SUFFIX_ASSET = `${PRIVATE_TOOL_WORKER_ASSET_ROOT}bootstrap-suffix.js.txt`;

export type PrivateToolWorkerExport = Readonly<{
  package_id: string;
  package_version: number;
  handler_ref: string;
  host_operation: string;
  export_name: string;
}>;

export type PrivateToolWorkerSourceFile = Readonly<{
  path: string;
  sha256: string;
}>;
export type PrivateToolWorkerCatalog = Readonly<{
  schema_version: 1;
  runtime_version: typeof PRIVATE_TOOL_WORKER_RUNTIME_VERSION;
  csp_profile: typeof PRIVATE_TOOL_WORKER_CSP_PROFILE;
  bootstrap_prefix: Readonly<{
    path: string;
    sha256: string;
    size_bytes: number;
  }>;
  bootstrap_suffix: Readonly<{
    path: string;
    sha256: string;
    size_bytes: number;
  }>;
  modules: readonly Readonly<{
    component_id: string;
    module_ref: string;
    worker_path: string;
    worker_sha256: string;
    size_bytes: number;
    source_graph_sha256: string;
    source_files: readonly PrivateToolWorkerSourceFile[];
    exports: readonly PrivateToolWorkerExport[];
  }>[];
}>;

/** Locators from native's verified catalog. These JSON fields are not a grant. */
export type PrivateToolWorkerAsset = Readonly<{
  schema_version: 1;
  component_id: string;
  module_ref: string;
  worker_path: string;
  worker_sha256: string;
  size_bytes: number;
  source_graph_sha256: string;
  runtime_version: typeof PRIVATE_TOOL_WORKER_RUNTIME_VERSION;
  csp_profile: typeof PRIVATE_TOOL_WORKER_CSP_PROFILE;
  exports: readonly PrivateToolWorkerExport[];
}>;

/** Only native's ModuleReadonly seal may supply this distinct owner/runtime. */
export type PrivateToolModuleReadonlyWorkerAsset = Readonly<
  Omit<PrivateToolWorkerAsset, "component_id" | "runtime_version"> & {
    owner_kind: "module_readonly";
    module_id: string;
    runtime_version: typeof PRIVATE_TOOL_MODULE_READONLY_WORKER_RUNTIME_VERSION;
  }
>;
export type PrivateToolWorkerExecutionAsset =
  | PrivateToolWorkerAsset
  | PrivateToolModuleReadonlyWorkerAsset;

export type PrivateToolWorkerResource = Readonly<{
  resource_ref: string;
  kind: "file" | "directory";
  representation: "files" | "document";
  operations: readonly ("read" | "list" | "atomic_replace")[];
}>;

export type PrivateToolWorkerReadonlyInputResource = Readonly<{
  resource_ref: string;
  kind: "readonly_input";
  representation: "readonly_input";
  operations: readonly ("describe" | "list" | "read_text_page")[];
  max_list_items: number;
  max_text_page_bytes: number;
  max_result_bytes: number;
}>;
export type PrivateToolWorkerExecutionResource =
  | PrivateToolWorkerResource
  | PrivateToolWorkerReadonlyInputResource;
export type PrivateToolWorkerInputListPage = Readonly<{
  items: readonly PrivateToolJson[];
  offset: number;
  next_offset: number;
  total_items: number;
  complete: boolean;
}>;
export type PrivateToolWorkerInputTextPage = Readonly<{
  text: string;
  offset: number;
  next_offset: number;
  total_bytes: number;
  complete: boolean;
}>;

export type PrivateToolWorkerDocumentSnapshot = Readonly<{
  revision: number;
  bytes: Uint8Array | null;
  recovered: boolean;
}>;

export type PrivateToolWorkerIdentity = Readonly<{
  package_id: string;
  package_version: number;
  package_digest: string;
  handler_ref: string;
  host_operation: string;
  execution_id: string;
  generation: number;
  step_id: string;
  attempt_ref: string;
  idempotency_key: string;
  controller_request_sha256: string;
  request_sha256: string;
  root_execution_id: string;
  public_execution_ref: string;
}>;

/** Only business input and this invocation's declared IO; no native or owner token. */
export type PrivateToolWorkerContext = Readonly<{
  /** Harness mode, never a model argument or a replacement native call. */
  operation: "execute" | "reconcile";
  arguments: PrivateToolJson;
  identity: PrivateToolWorkerIdentity;
  resources: readonly PrivateToolWorkerResource[];
  read: (
    resourceRef: string,
    relativePath: string,
  ) => Promise<Uint8Array | null>;
  list: (
    resourceRef: string,
    relativePath: string,
  ) => Promise<
    readonly Readonly<{
      name: string;
      kind: "file" | "directory";
      size_bytes: number | null;
    }>[]
  >;
  atomicReplace: (
    resourceRef: string,
    relativePath: string,
    bytes: Uint8Array,
  ) => Promise<void>;
  loadDocument: (
    resourceRef: string,
  ) => Promise<PrivateToolWorkerDocumentSnapshot>;
  saveDocument: (
    resourceRef: string,
    expectedRevision: number,
    bytes: Uint8Array,
  ) => Promise<PrivateToolWorkerDocumentSnapshot>;
}>;

export type PrivateToolWorkerTool = (
  context: PrivateToolWorkerContext,
) => PrivateToolDomainOutcome | Promise<PrivateToolDomainOutcome>;

/** Module readonly tools have no files, document store, writer or owner API. */
export type PrivateToolModuleReadonlyWorkerContext = Readonly<{
  operation: "execute" | "reconcile";
  arguments: PrivateToolJson;
  identity: PrivateToolWorkerIdentity;
  resources: readonly PrivateToolWorkerReadonlyInputResource[];
  describeInput: (resourceRef: string) => Promise<PrivateToolJson>;
  listInput: (
    resourceRef: string,
    page: Readonly<{ offset: number; limit: number }>,
  ) => Promise<PrivateToolWorkerInputListPage>;
  readInputTextPage: (
    resourceRef: string,
    page: Readonly<{ entry_ref: string; offset: number; limit: number }>,
  ) => Promise<PrivateToolWorkerInputTextPage>;
}>;
export type PrivateToolModuleReadonlyWorkerTool = (
  context: PrivateToolModuleReadonlyWorkerContext,
) => PrivateToolDomainOutcome | Promise<PrivateToolDomainOutcome>;

export type PrivateToolWorkerReadonlyInputOperation =
  | Readonly<{ operation: "describe" }>
  | Readonly<{ operation: "list"; offset: number; limit: number }>
  | Readonly<{
      operation: "read_text_page";
      entry_ref: string;
      offset: number;
      limit: number;
    }>;
export type PrivateToolWorkerReadonlyInputRequest = Readonly<{
  resource_ref: string;
  readonly_input: PrivateToolWorkerReadonlyInputOperation;
}>;

export type PrivateToolWorkerResourceRequest =
  | Readonly<{
      operation: "file.read" | "file.list";
      resource_ref: string;
      relative_path: string;
    }>
  | Readonly<{
      operation: "file.atomic_replace";
      resource_ref: string;
      relative_path: string;
      bytes: readonly number[];
    }>
  | Readonly<{ operation: "document.load"; resource_ref: string }>
  | Readonly<{
      operation: "document.save";
      resource_ref: string;
      expected_revision: number;
      byte_length: number;
    }>
  | PrivateToolWorkerReadonlyInputRequest;

export type PrivateToolWorkerInvoke = Readonly<{
  protocol_version: 1;
  type: "invoke";
  invocation_id: string;
  export_name: string;
  operation: "execute" | "reconcile";
  arguments: PrivateToolJson;
  identity: PrivateToolWorkerIdentity;
  resources: readonly PrivateToolWorkerExecutionResource[];
}>;

export type PrivateToolWorkerResourceResult =
  | Readonly<{
      protocol_version: 1;
      type: "resource_result";
      invocation_id: string;
      sequence: number;
      ok: true;
      value: PrivateToolJson;
      binary?: ArrayBuffer;
    }>
  | Readonly<{
      protocol_version: 1;
      type: "resource_result";
      invocation_id: string;
      sequence: number;
      ok: false;
      error_code: string;
    }>;

export type PrivateToolWorkerMessage =
  | Readonly<{
      protocol_version: 1;
      type: "ready";
      hardening_profile: typeof PRIVATE_TOOL_WORKER_CSP_PROFILE;
      exports: readonly string[];
    }>
  | Readonly<{
      protocol_version: 1;
      type: "resource";
      invocation_id: string;
      sequence: number;
      request: PrivateToolWorkerResourceRequest;
      binary?: ArrayBuffer;
    }>
  | Readonly<{
      protocol_version: 1;
      type: "outcome";
      invocation_id: string;
      outcome: PrivateToolDomainOutcome;
    }>
  | Readonly<{
      protocol_version: 1;
      type: "fault";
      error_code: string;
      invocation_id?: string;
    }>;
