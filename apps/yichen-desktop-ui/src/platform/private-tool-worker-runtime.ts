import {
  createMeasuredPrivateToolHandler,
  type PrivateToolDomainOutcome,
  type PrivateToolMeasurementPorts,
} from "../tools/standard-tools/private-tool-result-adapter.js";
import type {
  PrivateToolBinding,
  PrivateToolCall,
  PrivateToolHandler,
  PrivateToolJson,
} from "./private-tool-host-runtime.js";
import {
  PRIVATE_TOOL_MODULE_READONLY_WORKER_RUNTIME_VERSION,
  PRIVATE_TOOL_WORKER_CSP_PROFILE,
  PRIVATE_TOOL_WORKER_MAX_DOCUMENT_BYTES,
  PRIVATE_TOOL_WORKER_MAX_FILE_BYTES,
  PRIVATE_TOOL_WORKER_MAX_INPUT_LIST_ITEMS,
  PRIVATE_TOOL_WORKER_MAX_INPUT_TEXT_PAGE_BYTES,
  PRIVATE_TOOL_WORKER_MAX_MESSAGE_BYTES,
  PRIVATE_TOOL_WORKER_MAX_PENDING_IO,
  PRIVATE_TOOL_WORKER_RUNTIME_VERSION,
  type PrivateToolWorkerExecutionAsset,
  type PrivateToolWorkerExecutionResource,
  type PrivateToolWorkerDocumentSnapshot,
  type PrivateToolWorkerIdentity,
  type PrivateToolWorkerResourceRequest,
  type PrivateToolWorkerResourceResult,
  type PrivateToolWorkerReadonlyInputRequest,
  type PrivateToolWorkerReadonlyInputResource,
} from "./private-tool-worker-contract.js";

/** The production adapter wraps an actual dedicated Worker; fixtures inject only this port. */
export type PrivateToolWorkerPort = Readonly<{
  postMessage: (message: unknown, transfer?: Transferable[]) => void;
  terminate: () => void;
  listen: (
    type: "message" | "error" | "messageerror",
    listener: (event: Readonly<{ data?: unknown; isTrusted: boolean }>) => void,
  ) => () => void;
}>;
export type PrivateToolWorkerExecutionPorts = Readonly<{
  createWorker: (
    asset: PrivateToolWorkerExecutionAsset,
  ) => PrivateToolWorkerPort;
  measurement: PrivateToolMeasurementPorts;
  resource: (
    call: PrivateToolCall,
    request: Readonly<{
      operation: "read" | "list" | "atomic_replace";
      resource_ref: string;
      relative_path: string;
      bytes?: readonly number[];
    }>,
  ) => Promise<PrivateToolJson>;
  document: (
    call: PrivateToolCall,
    request: Readonly<{
      operation: "load" | "save";
      resource_ref: string;
      expected_revision?: number;
      bytes?: Uint8Array;
    }>,
  ) => Promise<PrivateToolWorkerDocumentSnapshot>;
  readonlyInput?: (
    call: PrivateToolCall,
    request: PrivateToolWorkerReadonlyInputRequest,
  ) => Promise<PrivateToolJson>;
  /** An observation only: a dead Worker does not cancel already-dispatched native IO. */
  onOutstandingResource?: (call: PrivateToolCall, count: number) => void;
}>;

const PREFIX = "private_tool_worker.";
const error = (code: string) => new Error(PREFIX + code);
const record = (value: unknown): value is Record<string, unknown> =>
  value !== null &&
  typeof value === "object" &&
  !Array.isArray(value) &&
  (Object.getPrototypeOf(value) === Object.prototype ||
    Object.getPrototypeOf(value) === null);
const keys = (
  value: unknown,
  required: readonly string[],
  optional: readonly string[] = [],
): value is Record<string, unknown> =>
  record(value) &&
  required.every((key) => Object.hasOwn(value, key)) &&
  Object.keys(value).every(
    (key) => required.includes(key) || optional.includes(key),
  );
const natural = (value: unknown): value is number =>
  Number.isSafeInteger(value) && (value as number) >= 0;
const ref = (value: unknown): value is string =>
  typeof value === "string" &&
  /^[A-Za-z0-9][A-Za-z0-9._:@-]{0,191}$/u.test(value);
function json(
  value: unknown,
  seen = new Set<unknown>(),
): value is PrivateToolJson {
  if (value === null || typeof value === "boolean" || typeof value === "string")
    return true;
  if (typeof value === "number") return Number.isFinite(value);
  if (typeof value !== "object" || seen.has(value)) return false;
  seen.add(value);
  const valid = Array.isArray(value)
    ? Array.from(value).every((item) => json(item, seen))
    : record(value) && Object.values(value).every((item) => json(item, seen));
  seen.delete(value);
  return valid;
}
function bounded(value: unknown): value is PrivateToolJson {
  try {
    return (
      json(value) &&
      new TextEncoder().encode(JSON.stringify(value)).byteLength <=
        PRIVATE_TOOL_WORKER_MAX_MESSAGE_BYTES
    );
  } catch {
    return false;
  }
}
const byteArray = (value: unknown): value is number[] =>
  Array.isArray(value) &&
  value.length <= PRIVATE_TOOL_WORKER_MAX_FILE_BYTES &&
  value.every((byte) => Number.isInteger(byte) && byte >= 0 && byte <= 255);
const relativePath = (value: unknown): value is string =>
  typeof value === "string" &&
  value.length <= 1024 &&
  !Array.from(value).some((character) => {
    const code = character.charCodeAt(0);
    return (
      character === "\\" ||
      character === ":" ||
      code < 32 ||
      (code >= 127 && code <= 159)
    );
  }) &&
  !value.startsWith("/") &&
  (value === "" ||
    value
      .split("/")
      .every((part) => part !== "" && part !== "." && part !== ".."));
function unknown(code: string): PrivateToolDomainOutcome {
  return {
    status: "outcome_unknown",
    disposition: "unknown",
    retryable: false,
    retry_after_unix_ms: null,
    result: null,
    error: {
      code: PREFIX + code,
      message: "Private tool execution is not confirmed.",
      retryable: false,
      details: {},
      cause_ref: null,
    },
  };
}
function domain(
  value: unknown,
  maxBytes: number,
): PrivateToolDomainOutcome | null {
  if (
    !bounded(value) ||
    !keys(value, [
      "status",
      "disposition",
      "retryable",
      "retry_after_unix_ms",
      "result",
      "error",
    ]) ||
    !["succeeded", "failed", "cancelled", "outcome_unknown"].includes(
      value.status as string,
    ) ||
    typeof value.disposition !== "string" ||
    value.disposition.length < 1 ||
    value.disposition.length > 192 ||
    typeof value.retryable !== "boolean" ||
    !(
      value.retry_after_unix_ms === null || natural(value.retry_after_unix_ms)
    ) ||
    new TextEncoder().encode(JSON.stringify(value)).byteLength > maxBytes
  )
    return null;
  const failure = value.error;
  if (
    failure !== null &&
    (!keys(failure, ["code", "message", "retryable", "details", "cause_ref"]) ||
      typeof failure.code !== "string" ||
      typeof failure.message !== "string" ||
      typeof failure.retryable !== "boolean" ||
      !record(failure.details) ||
      !(failure.cause_ref === null || typeof failure.cause_ref === "string"))
  )
    return null;
  return value as unknown as PrivateToolDomainOutcome;
}
const tuple = (
  value: Readonly<{
    package_id: string;
    package_version: number;
    handler_ref: string;
    host_operation: string;
  }>,
) =>
  JSON.stringify([
    value.package_id,
    value.package_version,
    value.handler_ref,
    value.host_operation,
  ]);

/** Facts, never authorization: a model cannot supply or override these fields. */
export function privateToolWorkerIdentity(
  call: PrivateToolCall,
): PrivateToolWorkerIdentity {
  const request = call.request;
  return Object.freeze({
    package_id: request.package_id,
    package_version: request.package_version,
    package_digest: request.package_digest,
    handler_ref: request.handler_ref,
    host_operation: request.host_operation,
    execution_id: request.execution_id,
    generation: request.generation,
    step_id: request.step_id,
    attempt_ref: request.attempt_ref,
    idempotency_key: request.idempotency_key,
    controller_request_sha256: request.controller_request_sha256,
    request_sha256: request.request_sha256,
    root_execution_id: call.root.root_execution_id,
    public_execution_ref: call.root.public_execution_ref,
  });
}

function resourceRequest(
  value: unknown,
  binary: unknown,
  declarations: readonly PrivateToolWorkerExecutionResource[],
): PrivateToolWorkerResourceRequest {
  if (!record(value) || !ref(value.resource_ref))
    throw error("resource_denied");
  const item = declarations.find(
    (resource) => resource.resource_ref === value.resource_ref,
  );
  if (item === undefined) throw error("resource_denied");
  if (item.representation === "readonly_input") {
    const input = value.readonly_input;
    if (
      binary !== undefined ||
      !keys(value, ["resource_ref", "readonly_input"]) ||
      !record(input) ||
      !(item.operations as readonly string[]).includes(
        input.operation as string,
      )
    )
      throw error("resource_denied");
    if (input.operation === "describe") {
      if (!keys(input, ["operation"])) throw error("invalid_readonly_input");
    } else if (
      input.operation === "list" ||
      input.operation === "read_text_page"
    ) {
      if (
        !keys(
          input,
          input.operation === "list"
            ? ["operation", "offset", "limit"]
            : ["operation", "entry_ref", "offset", "limit"],
        ) ||
        !natural(input.offset) ||
        !natural(input.limit) ||
        input.limit < 1 ||
        input.limit >
          (input.operation === "list"
            ? item.max_list_items
            : item.max_text_page_bytes) ||
        (input.operation === "read_text_page" &&
          (typeof input.entry_ref !== "string" ||
            input.entry_ref.length < 1 ||
            input.entry_ref.length > 1024 ||
            /[\\\x00-\x1f\x7f-\x9f]/u.test(input.entry_ref)))
      )
        throw error("invalid_readonly_input");
    } else throw error("resource_denied");
    return value as PrivateToolWorkerReadonlyInputRequest;
  }
  const operation = value.operation;
  const require = (representation: string, operations: readonly string[]) => {
    if (
      item.representation !== representation ||
      !operations.every((op) =>
        item.operations.includes(op as "read" | "list" | "atomic_replace"),
      )
    )
      throw error("resource_denied");
  };
  if (operation === "document.load" || operation === "document.save") {
    require("document", operation === "document.load"
      ? ["read"]
      : ["read", "list", "atomic_replace"]);
    if (
      operation === "document.load"
        ? !keys(value, ["operation", "resource_ref"]) || binary !== undefined
        : !keys(value, [
            "operation",
            "resource_ref",
            "expected_revision",
            "byte_length",
          ]) ||
          !natural(value.expected_revision) ||
          !natural(value.byte_length) ||
          value.byte_length < 1 ||
          value.byte_length > PRIVATE_TOOL_WORKER_MAX_DOCUMENT_BYTES ||
          !(binary instanceof ArrayBuffer) ||
          binary.byteLength !== value.byte_length
    )
      throw error("invalid_document_input");
  } else {
    if (binary !== undefined || !relativePath(value.relative_path))
      throw error("resource_denied");
    const atomic = operation === "file.atomic_replace";
    if (operation !== "file.read" && operation !== "file.list" && !atomic)
      throw error("resource_denied");
    require("files", [
      atomic ? "atomic_replace" : operation === "file.read" ? "read" : "list",
    ]);
    if (
      !keys(
        value,
        atomic
          ? ["operation", "resource_ref", "relative_path", "bytes"]
          : ["operation", "resource_ref", "relative_path"],
      ) ||
      (atomic && !byteArray(value.bytes))
    )
      throw error("invalid_resource_input");
  }
  return value as PrivateToolWorkerResourceRequest;
}

function validateResources(
  value: readonly PrivateToolWorkerExecutionResource[],
  moduleReadonly: boolean,
  maxResultBytes: number,
) {
  const refs = new Set<string>();
  if (value.length > 64 || (moduleReadonly && value.length === 0))
    throw error("resource_denied");
  for (const resource of value) {
    if (resource.representation === "readonly_input") {
      if (
        !moduleReadonly ||
        !keys(resource, [
          "resource_ref",
          "kind",
          "representation",
          "operations",
          "max_list_items",
          "max_text_page_bytes",
          "max_result_bytes",
        ]) ||
        !ref(resource.resource_ref) ||
        refs.has(resource.resource_ref) ||
        resource.kind !== "readonly_input" ||
        !Array.isArray(resource.operations) ||
        resource.operations.length < 1 ||
        new Set(resource.operations).size !== resource.operations.length ||
        !resource.operations.every((op) =>
          ["describe", "list", "read_text_page"].includes(op),
        ) ||
        !natural(resource.max_list_items) ||
        resource.max_list_items < 1 ||
        resource.max_list_items > PRIVATE_TOOL_WORKER_MAX_INPUT_LIST_ITEMS ||
        !natural(resource.max_text_page_bytes) ||
        resource.max_text_page_bytes < 1 ||
        resource.max_text_page_bytes >
          PRIVATE_TOOL_WORKER_MAX_INPUT_TEXT_PAGE_BYTES ||
        !natural(resource.max_result_bytes) ||
        resource.max_result_bytes < 1 ||
        resource.max_result_bytes >
          Math.min(PRIVATE_TOOL_WORKER_MAX_FILE_BYTES, maxResultBytes)
      )
        throw error("resource_denied");
      refs.add(resource.resource_ref);
      continue;
    }
    if (
      moduleReadonly ||
      !keys(resource, [
        "resource_ref",
        "kind",
        "representation",
        "operations",
      ]) ||
      !ref(resource.resource_ref) ||
      refs.has(resource.resource_ref) ||
      !["file", "directory"].includes(resource.kind) ||
      !["files", "document"].includes(resource.representation) ||
      (resource.representation === "document" &&
        resource.kind !== "directory") ||
      resource.operations.length < 1 ||
      new Set(resource.operations).size !== resource.operations.length ||
      !resource.operations.every((op) =>
        ["read", "list", "atomic_replace"].includes(op),
      )
    )
      throw error("resource_denied");
    refs.add(resource.resource_ref);
  }
}

function readonlyInputResult(
  value: PrivateToolJson,
  request: PrivateToolWorkerReadonlyInputRequest,
  resource: PrivateToolWorkerReadonlyInputResource,
): boolean {
  if (
    !bounded(value) ||
    new TextEncoder().encode(JSON.stringify(value)).byteLength >
      resource.max_result_bytes
  )
    return false;
  const input = request.readonly_input;
  if (input.operation === "describe") return true;
  const text = input.operation === "read_text_page";
  if (
    !keys(value, [
      text ? "text" : "items",
      "offset",
      "next_offset",
      text ? "total_bytes" : "total_items",
      "complete",
    ])
  )
    return false;
  const total = text ? value.total_bytes : value.total_items;
  if (
    value.offset !== input.offset ||
    !natural(value.offset) ||
    !natural(value.next_offset) ||
    !natural(total) ||
    value.next_offset < value.offset ||
    value.next_offset > total ||
    typeof value.complete !== "boolean" ||
    value.complete !== (value.next_offset === total)
  )
    return false;
  const length = text
    ? typeof value.text === "string"
      ? new TextEncoder().encode(value.text).byteLength
      : -1
    : Array.isArray(value.items)
      ? value.items.length
      : -1;
  return (
    length >= 0 &&
    length <= input.limit &&
    value.next_offset - value.offset === length &&
    (value.complete || length > 0)
  );
}

/** One original call per fresh Worker. Host runtime remains the sole attempt/ACK owner. */
export function createPrivateToolWorkerExecution(
  binding: PrivateToolBinding,
  asset: PrivateToolWorkerExecutionAsset,
  declarations: readonly PrivateToolWorkerExecutionResource[],
  ports: Omit<PrivateToolWorkerExecutionPorts, "measurement">,
  operation: "execute" | "reconcile" = "execute",
): (call: PrivateToolCall) => Promise<PrivateToolDomainOutcome> {
  const moduleReadonly =
    asset.runtime_version ===
    PRIVATE_TOOL_MODULE_READONLY_WORKER_RUNTIME_VERSION;
  validateResources(declarations, moduleReadonly, binding.max_result_bytes);
  if (moduleReadonly && ports.readonlyInput === undefined)
    throw error("readonly_input_unavailable");
  const resources = Object.freeze(
    declarations
      .map((item) =>
        Object.freeze({
          ...item,
          operations: Object.freeze(
            (item.operations as readonly string[]).filter(
              (op) => operation === "execute" || op !== "atomic_replace",
            ),
          ),
        }),
      )
      .filter((item) => item.operations.length > 0),
  ) as readonly PrivateToolWorkerExecutionResource[];
  const exports = asset.exports.filter(
    (item) => tuple(item) === tuple(binding),
  );
  const selected = exports[0];
  if (
    asset.schema_version !== 1 ||
    (!moduleReadonly &&
      asset.runtime_version !== PRIVATE_TOOL_WORKER_RUNTIME_VERSION) ||
    (moduleReadonly
      ? !("module_id" in asset) ||
        !ref(asset.module_id) ||
        !("owner_kind" in asset) ||
        asset.owner_kind !== "module_readonly" ||
        "component_id" in asset
      : "owner_kind" in asset || "module_id" in asset) ||
    asset.csp_profile !== PRIVATE_TOOL_WORKER_CSP_PROFILE ||
    !/^[0-9a-f]{64}$/u.test(asset.worker_sha256) ||
    asset.worker_path !==
      `assets/private-tool-workers/${asset.worker_sha256}.js` ||
    exports.length !== 1 ||
    selected === undefined
  )
    throw error("module_unavailable");
  const exportName = selected.export_name;
  return (call) =>
    new Promise<PrivateToolDomainOutcome>((resolve) => {
      if (
        "module_id" in asset &&
        (call.caller.caller_kind !== "module" ||
          call.caller.caller_id !== asset.module_id)
      ) {
        resolve(unknown("owner_mismatch"));
        return;
      }
      let worker: PrivateToolWorkerPort;
      try {
        worker = ports.createWorker(asset);
      } catch {
        resolve(unknown("startup_failed"));
        return;
      }
      let settled = false,
        closed = false,
        invoked = false,
        nextSequence = 1;
      let drainingOutcome: PrivateToolDomainOutcome | null = null;
      const pending = new Set<number>();
      const unlisten: (() => void)[] = [];
      const invocationId = call.request_id;
      const observe = () => {
        try {
          ports.onOutstandingResource?.(call, pending.size);
        } catch {
          /* Observation is not a receipt. */
        }
      };
      const close = () => {
        if (closed) return;
        closed = true;
        for (const stop of unlisten) stop();
        worker.terminate();
      };
      const finish = (outcome: PrivateToolDomainOutcome) => {
        if (settled) return;
        settled = true;
        clearTimeout(timer);
        close();
        observe();
        resolve(outcome);
      };
      const timer = setTimeout(
        () => finish(unknown("deadline_expired")),
        call.request.timeout_ms,
      );
      const send = (message: PrivateToolWorkerResourceResult) => {
        if (settled || closed) return;
        try {
          const binary = "binary" in message ? message.binary : undefined;
          worker.postMessage(message, binary === undefined ? [] : [binary]);
        } catch {
          finish(unknown("reply_failed"));
        }
      };
      const resource = async (
        sequence: number,
        request: PrivateToolWorkerResourceRequest,
        binary: unknown,
      ) => {
        pending.add(sequence);
        observe();
        try {
          let value: PrivateToolJson, transfer: ArrayBuffer | undefined;
          if ("readonly_input" in request) {
            const resource = resources.find(
              (item) => item.resource_ref === request.resource_ref,
            );
            if (
              ports.readonlyInput === undefined ||
              resource?.representation !== "readonly_input"
            )
              throw error("readonly_input_unavailable");
            value = await ports.readonlyInput(call, request);
            if (!readonlyInputResult(value, request, resource))
              throw error("invalid_readonly_result");
          } else if (
            request.operation === "document.load" ||
            request.operation === "document.save"
          ) {
            const snapshot = await ports.document(call, {
              operation:
                request.operation === "document.load" ? "load" : "save",
              resource_ref: request.resource_ref,
              ...(request.operation === "document.save"
                ? {
                    expected_revision: request.expected_revision,
                    bytes: new Uint8Array(binary as ArrayBuffer).slice(),
                  }
                : {}),
            });
            if (
              !natural(snapshot.revision) ||
              typeof snapshot.recovered !== "boolean" ||
              !(
                snapshot.bytes === null ||
                (snapshot.bytes instanceof Uint8Array &&
                  snapshot.bytes.byteLength > 0 &&
                  snapshot.bytes.byteLength <=
                    PRIVATE_TOOL_WORKER_MAX_DOCUMENT_BYTES)
              )
            )
              throw error("invalid_document_result");
            if (closed) return;
            // A controller/store buffer is never transferred or detached.
            transfer =
              snapshot.bytes === null
                ? undefined
                : snapshot.bytes.slice().buffer;
            value = {
              revision: snapshot.revision,
              recovered: snapshot.recovered,
              byte_length: transfer?.byteLength ?? null,
            };
          } else {
            value = await ports.resource(call, {
              operation:
                request.operation === "file.read"
                  ? "read"
                  : request.operation === "file.list"
                    ? "list"
                    : "atomic_replace",
              resource_ref: request.resource_ref,
              relative_path: request.relative_path,
              ...(request.operation === "file.atomic_replace"
                ? { bytes: request.bytes }
                : {}),
            });
            if (
              !bounded(value) ||
              (request.operation === "file.read" &&
                (!keys(value, ["bytes"]) ||
                  !(value.bytes === null || byteArray(value.bytes)))) ||
              (request.operation === "file.atomic_replace" &&
                (!keys(value, ["applied"]) || value.applied !== true))
            )
              throw error("invalid_resource_result");
          }
          send({
            protocol_version: 1,
            type: "resource_result",
            invocation_id: invocationId,
            sequence,
            ok: true,
            value,
            ...(transfer === undefined ? {} : { binary: transfer }),
          });
        } catch (cause) {
          if (drainingOutcome !== null)
            drainingOutcome = unknown("resource_outcome_unknown");
          const message = cause instanceof Error ? cause.message : "";
          const code = /^[a-z0-9_.]{1,192}$/u.test(message)
            ? message
            : `${PREFIX}resource_outcome_unknown`;
          send({
            protocol_version: 1,
            type: "resource_result",
            invocation_id: invocationId,
            sequence,
            ok: false,
            error_code: code,
          });
        } finally {
          pending.delete(sequence);
          observe();
          if (pending.size === 0 && drainingOutcome !== null)
            finish(drainingOutcome);
        }
      };
      unlisten.push(
        worker.listen("message", (event) => {
          if (settled || closed || !event.isTrusted || !record(event.data))
            return;
          const { binary, ...message } = event.data;
          if (!bounded(message) || message.protocol_version !== 1) {
            finish(unknown("invalid_message"));
            return;
          }
          if (
            message.type === "ready" &&
            !invoked &&
            binary === undefined &&
            keys(message, [
              "protocol_version",
              "type",
              "hardening_profile",
              "exports",
            ]) &&
            message.hardening_profile === PRIVATE_TOOL_WORKER_CSP_PROFILE &&
            Array.isArray(message.exports) &&
            message.exports.length <= 64 &&
            message.exports.includes(exportName)
          ) {
            invoked = true;
            try {
              worker.postMessage({
                protocol_version: 1,
                type: "invoke",
                invocation_id: invocationId,
                export_name: exportName,
                operation,
                arguments: call.request.arguments,
                identity: privateToolWorkerIdentity(call),
                resources,
              });
            } catch {
              finish(unknown("invoke_failed"));
            }
            return;
          }
          if (message.invocation_id !== invocationId || !invoked) {
            finish(unknown("identity_mismatch"));
            return;
          }
          if (
            message.type === "resource" &&
            keys(message, [
              "protocol_version",
              "type",
              "invocation_id",
              "sequence",
              "request",
            ]) &&
            message.sequence === nextSequence &&
            pending.size < PRIVATE_TOOL_WORKER_MAX_PENDING_IO
          ) {
            try {
              const request = resourceRequest(
                message.request,
                binary,
                resources,
              );
              nextSequence += 1;
              void resource(message.sequence as number, request, binary);
            } catch {
              finish(unknown("resource_denied"));
            }
            return;
          }
          if (
            message.type === "outcome" &&
            binary === undefined &&
            keys(message, [
              "protocol_version",
              "type",
              "invocation_id",
              "outcome",
            ])
          ) {
            const outcome = domain(message.outcome, binding.max_result_bytes);
            if (outcome === null) {
              finish(unknown("invalid_outcome"));
              return;
            }
            if (pending.size === 0) finish(outcome);
            else {
              // Returning from caller code does not retire an already-dispatched IO lease.
              drainingOutcome = outcome;
              close();
            }
            return;
          }
          finish(unknown("invalid_message"));
        }),
      );
      unlisten.push(
        worker.listen("error", () => finish(unknown("worker_crashed"))),
      );
      unlisten.push(
        worker.listen("messageerror", () =>
          finish(unknown("message_decode_failed")),
        ),
      );
    });
}

export function createPrivateToolWorkerHandler(
  binding: PrivateToolBinding,
  asset: PrivateToolWorkerExecutionAsset,
  declarations: readonly PrivateToolWorkerExecutionResource[],
  ports: PrivateToolWorkerExecutionPorts,
): PrivateToolHandler {
  const execute = createPrivateToolWorkerExecution(
    binding,
    asset,
    declarations,
    ports,
  );
  const reconcile = createPrivateToolWorkerExecution(
    binding,
    asset,
    declarations,
    ports,
    "reconcile",
  );
  return createMeasuredPrivateToolHandler(
    binding,
    {
      execute: ({ call }) => execute(call),
      reconcile: ({ call }) => reconcile(call),
    },
    ports.measurement,
  );
}

/** Native already validated the original formal main URL and packaged asset. */
export function createNativePrivateToolWorker(
  asset: PrivateToolWorkerExecutionAsset,
): PrivateToolWorkerPort {
  const url = new URL(
    asset.worker_path,
    new URL("/", globalThis.location.href),
  );
  const worker = new Worker(url, {
    type: "classic",
    name: "yichen-private-tool",
  });
  return Object.freeze({
    postMessage: (message: unknown, transfer: Transferable[] = []) =>
      worker.postMessage(message, transfer),
    terminate: () => worker.terminate(),
    listen: (type, callback) => {
      const listener = (event: Event) =>
        callback({
          isTrusted: event.isTrusted,
          ...(event instanceof MessageEvent ? { data: event.data } : {}),
        });
      worker.addEventListener(type, listener);
      return () => worker.removeEventListener(type, listener);
    },
  });
}
