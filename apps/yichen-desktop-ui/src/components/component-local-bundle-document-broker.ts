import type { UserDataDocumentSnapshot, UserDataDocumentStore } from "../tools/component-user-data/document-store.js";
import { collectUserDataDocumentOperationGarbage } from "../tools/component-user-data/document-store.js";
import {
  LOCAL_COMPONENT_DOCUMENT_MAX_BYTES,
  LOCAL_COMPONENT_TRANSFER_CHUNK_BYTES,
  localComponentBundleError,
  localComponentBytes,
  localComponentNamespace,
  localComponentSha256,
  type LocalComponentDocumentBinding,
  type LocalComponentDocumentOperationHost,
  type LocalComponentDocumentResult,
  type LocalComponentDocumentSave,
  type LocalComponentOwnerDocumentRef,
} from "./component-local-bundle-contract.js";

const MAX_TRANSFERS = 4;
const MAX_RETAINED_BYTES = 64 * 1024 * 1024;
type Operation = {
  namespace: string;
  owner: LocalComponentOwnerDocumentRef;
  store?: UserDataDocumentStore;
  accepting: boolean;
  io: Promise<unknown>;
  stop: () => void;
  completed: Promise<void>;
};
type Stage = {
  request: LocalComponentDocumentSave;
  operation?: Operation;
  bytes: Uint8Array;
  offset: number;
  attempted: boolean;
  result?: UserDataDocumentSnapshot;
  committing?: Promise<UserDataDocumentSnapshot>;
};
const fail = (code: string) => localComponentBundleError(`component.local_bundle.${code}`);
const natural = (value: unknown): value is number => Number.isSafeInteger(value) && (value as number) >= 0;
const token = (value: unknown): value is string => typeof value === "string" && /^[a-zA-Z0-9_-]{1,96}$/u.test(value);
const record = (value: unknown): value is Record<string, unknown> => value !== null && typeof value === "object" && !Array.isArray(value);
function exact(value: unknown, required: readonly string[], optional: readonly string[] = []): asserts value is Record<string, unknown> {
  if (!record(value) || required.some(key => !Object.hasOwn(value, key))
    || Object.keys(value).some(key => !required.includes(key) && !optional.includes(key))) throw fail("document_request_invalid");
}
function binding(value: unknown): LocalComponentDocumentBinding {
  if (!record(value) || typeof value.namespace !== "string" || value.operation_ref !== undefined && !token(value.operation_ref))
    throw fail("document_request_invalid");
  localComponentNamespace(value.namespace);
  return { namespace: value.namespace, ...(value.operation_ref === undefined ? {} : { operation_ref: value.operation_ref as string }) };
}

/** Trusted framework broker. It never reconstructs a store from author file callbacks. */
export function createLocalComponentDocumentBroker(
  host: LocalComponentDocumentOperationHost,
  isCurrent: () => boolean,
  nextRef: () => string = () => crypto.randomUUID(),
) {
  const results = new Map<string, UserDataDocumentSnapshot>();
  const resultOperations = new Map<string, Operation>();
  const stages = new Map<string, Stage>();
  const calls = new Map<string, string>();
  const operations = new Map<string, Operation>();
  let retired = false;
  const current = () => { if (retired || !isCurrent()) throw fail("port_retired"); };
  const newRef = () => {
    const ref = nextRef();
    if (!token(ref) || results.has(ref) || stages.has(ref) || operations.has(ref)) throw fail("reference_unavailable");
    return ref;
  };
  const retained = () => [...results.values()].reduce((sum, item) => sum + (item.bytes?.length ?? 0), 0)
    + [...stages.values()].reduce((sum, item) => sum + item.bytes.length, 0);
  const operationFor = (request: LocalComponentDocumentBinding): Operation | undefined => {
    if (request.operation_ref === undefined) return undefined;
    const operation = operations.get(request.operation_ref);
    if (operation === undefined || operation.namespace !== request.namespace || !operation.accepting) throw fail("document_operation_retired");
    return operation;
  };
  const verifyOperation = async (operation: Operation | undefined) => {
    current();
    if (operation === undefined) return;
    if (!operation.accepting) throw fail("document_operation_retired");
    await host.verifyOwner(operation.owner.owner_ref);
    current();
    if (!operation.accepting) throw fail("document_operation_retired");
  };
  const clearOperationBuffers = (operation: Operation) => {
    for (const [ref, owner] of resultOperations) if (owner === operation) { results.delete(ref); resultOperations.delete(ref); }
    for (const [ref, stage] of stages) if (stage.operation === operation) {
      stages.delete(ref); calls.delete(stage.request.call_id);
      stage.bytes = new Uint8Array(0);
    }
  };
  const putResult = async (value: UserDataDocumentSnapshot, request: LocalComponentDocumentBinding): Promise<LocalComponentDocumentResult> => {
    current();
    const operation = operationFor(request);
    await verifyOperation(operation);
    if (!natural(value.revision) || typeof value.recovered !== "boolean"
      || value.bytes !== null && (!(value.bytes instanceof Uint8Array) || value.bytes.length < 1
        || value.bytes.length > LOCAL_COMPONENT_DOCUMENT_MAX_BYTES)) throw fail("document_response_invalid");
    const bytes = value.bytes === null ? null : new Uint8Array(value.bytes);
    if (results.size >= MAX_TRANSFERS || retained() + (bytes?.length ?? 0) > MAX_RETAINED_BYTES)
      throw fail("document_transfer_busy");
    const resultRef = newRef();
    const snapshot = Object.freeze({ revision: value.revision, recovered: value.recovered, bytes });
    results.set(resultRef, snapshot);
    if (operation !== undefined) resultOperations.set(resultRef, operation);
    try {
      const result = Object.freeze({ result_ref: resultRef, revision: snapshot.revision, recovered: snapshot.recovered,
        size_bytes: bytes?.length ?? null, sha256: bytes === null ? null : await localComponentSha256(bytes) });
      await verifyOperation(operation);
      return result;
    } catch (error) { results.delete(resultRef); resultOperations.delete(resultRef); throw error; }
  };
  const operate = async <T>(request: LocalComponentDocumentBinding, work: (store: UserDataDocumentStore) => Promise<T>): Promise<T> => {
    current();
    if (request.operation_ref === undefined) return work(host.store(request.namespace));
    const operation = operations.get(request.operation_ref);
    if (operation === undefined || operation.namespace !== request.namespace || !operation.accepting || operation.store === undefined)
      throw fail("document_operation_retired");
    const run = operation.io.then(() => {
      current();
      if (!operation.accepting || operation.store === undefined) throw fail("document_operation_retired");
      return work(operation.store);
    });
    operation.io = run.catch(() => undefined);
    return run;
  };

  const beginOperation = async (namespace: string, owner: LocalComponentOwnerDocumentRef): Promise<string> => {
    current(); localComponentNamespace(namespace);
    if (operations.size >= MAX_TRANSFERS) throw fail("document_operation_busy");
    const ref = newRef();
    let entered!: () => void;
    let rejectEntry!: (error: unknown) => void;
    const ready = new Promise<void>((resolve, reject) => { entered = resolve; rejectEntry = reject; });
    let stop!: () => void;
    const stopped = new Promise<void>(resolve => { stop = resolve; });
    const operation: Operation = { namespace, owner: Object.freeze({ ...owner }), accepting: true,
      io: Promise.resolve(), stop, completed: Promise.resolve() };
    operations.set(ref, operation);
    operation.completed = Promise.resolve().then(() => host.operate(namespace, owner, async store => {
      current();
      if (!operation.accepting) throw fail("document_operation_retired");
      operation.store = store;
      entered();
      await stopped;
      // End the original callback only after every admitted physical I/O settles.
      await operation.io;
    })).then(() => undefined).catch(error => { rejectEntry(error); throw error; }).finally(() => {
      operation.accepting = false;
      delete operation.store;
      clearOperationBuffers(operation);
      operations.delete(ref);
    });
    void operation.completed.catch(() => undefined);
    await ready;
    return ref;
  };

  const beginSave = (request: LocalComponentDocumentSave) => {
    current();
    const operation = operationFor(request);
    const previousRef = calls.get(request.call_id);
    if (previousRef !== undefined) {
      const previous = stages.get(previousRef)!;
      if (JSON.stringify(previous.request) !== JSON.stringify(request)) throw fail("document_save_conflict");
      return Object.freeze({ stage_ref: previousRef, next_offset: 0 });
    }
    if (stages.size >= MAX_TRANSFERS || retained() + request.size_bytes > MAX_RETAINED_BYTES)
      throw fail("document_transfer_busy");
    const stageRef = newRef();
    stages.set(stageRef, { request: Object.freeze({ ...request }), ...(operation === undefined ? {} : { operation }),
      bytes: new Uint8Array(request.size_bytes), offset: 0, attempted: false });
    calls.set(request.call_id, stageRef);
    return Object.freeze({ stage_ref: stageRef, next_offset: 0 });
  };

  const commit = async (stageRef: string): Promise<LocalComponentDocumentResult> => {
    current();
    const stage = stages.get(stageRef);
    if (stage === undefined || stage.offset !== stage.bytes.length) throw fail("document_stage_invalid");
    if (stage.operation !== undefined && !stage.operation.accepting) throw fail("document_operation_retired");
    if (await localComponentSha256(stage.bytes) !== stage.request.sha256) throw fail("document_stage_invalid");
    if (stage.result === undefined) {
      if (stage.committing !== undefined) stage.result = await stage.committing;
      else if (stage.attempted) {
        // A retry observes the one original save; it cannot publish again.
        const observed = await operate(stage.request, store => store.load());
        if (observed.bytes === null || observed.revision !== stage.request.expected_revision + 1
          || observed.bytes.length !== stage.bytes.length || await localComponentSha256(observed.bytes) !== stage.request.sha256)
          throw fail("document_save_unconfirmed");
        stage.result = observed;
      } else {
        stage.attempted = true;
        stage.committing = operate(stage.request, store => store.save(stage.request.expected_revision, new Uint8Array(stage.bytes)));
        try { stage.result = await stage.committing; }
        finally { delete stage.committing; }
      }
    }
    return putResult(stage.result, stage.request);
  };

  const dispatch = async (method: string, args: unknown): Promise<unknown> => {
    current();
    switch (method) {
      case "documentPath": {
        exact(args, ["namespace"]);
        const request = binding(args);
        host.store(request.namespace);
        return host.path(request.namespace);
      }
      case "documentLoad": {
        exact(args, ["namespace"], ["operation_ref"]);
        const request = binding(args);
        return putResult(await operate(request, store => store.load()), request);
      }
      case "documentResultRead": {
        exact(args, ["result_ref", "offset"]);
        if (!token(args.result_ref) || !natural(args.offset)) throw fail("document_request_invalid");
        const snapshot = results.get(args.result_ref);
        if (snapshot?.bytes === null || snapshot?.bytes === undefined || args.offset >= snapshot.bytes.length)
          throw fail("document_result_invalid");
        const operation = resultOperations.get(args.result_ref);
        await verifyOperation(operation);
        const result = Object.freeze({ result_ref: args.result_ref, offset: args.offset,
          bytes: Array.from(snapshot.bytes.subarray(args.offset, args.offset + LOCAL_COMPONENT_TRANSFER_CHUNK_BYTES)) });
        await verifyOperation(operation);
        return result;
      }
      case "documentResultRelease": {
        exact(args, ["result_ref"]);
        if (!token(args.result_ref)) throw fail("document_request_invalid");
        results.delete(args.result_ref);
        resultOperations.delete(args.result_ref);
        return null;
      }
      case "documentSaveBegin": {
        exact(args, ["namespace", "call_id", "expected_revision", "size_bytes", "sha256"], ["operation_ref"]);
        const scope = binding(args);
        if (!token(args.call_id) || !natural(args.expected_revision) || !natural(args.size_bytes)
          || args.size_bytes < 1 || args.size_bytes > LOCAL_COMPONENT_DOCUMENT_MAX_BYTES
          || typeof args.sha256 !== "string" || !/^[0-9a-f]{64}$/u.test(args.sha256)) throw fail("document_request_invalid");
        return beginSave({ ...scope, call_id: args.call_id, expected_revision: args.expected_revision,
          size_bytes: args.size_bytes, sha256: args.sha256 });
      }
      case "documentSaveChunk": {
        exact(args, ["stage_ref", "offset", "bytes"]);
        if (!token(args.stage_ref) || !natural(args.offset) || !localComponentBytes(args.bytes, LOCAL_COMPONENT_TRANSFER_CHUNK_BYTES))
          throw fail("document_request_invalid");
        const stage = stages.get(args.stage_ref);
        if (stage === undefined || stage.attempted || args.offset + args.bytes.length > stage.bytes.length
          || args.bytes.length !== Math.min(LOCAL_COMPONENT_TRANSFER_CHUNK_BYTES, stage.bytes.length - args.offset))
          throw fail("document_stage_invalid");
        if (stage.operation !== undefined && !stage.operation.accepting) throw fail("document_operation_retired");
        if (args.offset === stage.offset) {
          stage.bytes.set(args.bytes, args.offset);
          stage.offset += args.bytes.length;
        } else if (args.offset > stage.offset || args.offset + args.bytes.length > stage.offset
          || !args.bytes.every((byte, index) => stage.bytes[args.offset as number + index] === byte)) throw fail("document_stage_invalid");
        return Object.freeze({ next_offset: args.offset + args.bytes.length });
      }
      case "documentSaveCommit": {
        exact(args, ["stage_ref"]);
        if (!token(args.stage_ref)) throw fail("document_request_invalid");
        return commit(args.stage_ref);
      }
      case "documentSaveRelease": {
        exact(args, ["stage_ref"]);
        if (!token(args.stage_ref)) throw fail("document_request_invalid");
        const stage = stages.get(args.stage_ref);
        if (stage === undefined) return null;
        if (stage.result === undefined || stage.committing !== undefined) throw fail("document_save_unconfirmed");
        stages.delete(args.stage_ref);
        calls.delete(stage.request.call_id);
        return null;
      }
      case "documentOperationBegin": {
        exact(args, ["namespace", "owner"]);
        exact(args.owner, ["owner_ref", "resource_ref", "port_kind"]);
        if (typeof args.namespace !== "string" || !token(args.owner.owner_ref)
          || typeof args.owner.resource_ref !== "string" || args.owner.resource_ref.length < 1 || args.owner.resource_ref.length > 192
          || args.owner.port_kind !== "component" && args.owner.port_kind !== "resource") throw fail("document_request_invalid");
        return beginOperation(args.namespace, { owner_ref: args.owner.owner_ref,
          resource_ref: args.owner.resource_ref, port_kind: args.owner.port_kind });
      }
      case "documentOperationEnd": {
        exact(args, ["operation_ref"]);
        if (!token(args.operation_ref)) throw fail("document_request_invalid");
        const operation = operations.get(args.operation_ref);
        if (operation === undefined) throw fail("document_operation_retired");
        operation.accepting = false;
        operation.stop();
        await operation.completed;
        return null;
      }
      case "documentCollect": {
        exact(args, ["namespace", "operation_ref"]);
        return operate(binding(args), store => collectUserDataDocumentOperationGarbage(store));
      }
      default: throw fail("document_method_unsupported");
    }
  };

  return Object.freeze({
    dispatch,
    /** Only a native-proven original loan interruption may supply this owner. */
    interruptOwner: async (ownerRef: string) => {
      const pending = [...operations.values()].filter(operation => operation.owner.owner_ref === ownerRef);
      for (const operation of pending) {
        operation.accepting = false; operation.stop();
        for (const [ref, owner] of resultOperations) if (owner === operation) { results.delete(ref); resultOperations.delete(ref); }
      }
      await Promise.allSettled(pending.map(operation => operation.completed));
      for (const operation of pending) clearOperationBuffers(operation);
    },
    /** Source/realm retirement only. Hide or a Workbench restart does not retire the broker. */
    retire: async () => {
      retired = true;
      const pending = [...operations.values()];
      for (const operation of pending) { operation.accepting = false; operation.stop(); }
      await Promise.allSettled(pending.map(operation => operation.completed));
      results.clear(); resultOperations.clear(); stages.clear(); calls.clear();
    },
  });
}
