export const USER_DATA_DOCUMENT_CHUNK_BYTES = 192 * 1024;
export const USER_DATA_DOCUMENT_MAX_BYTES = 16 * 1024 * 1024;
export const USER_DATA_DOCUMENT_FORMAT_VERSION = 1;
const MAX_HEAD_BYTES = 16 * 1024;
const FORMAT = "yichen-user-data-document";

export interface UserDataDocumentPort {
  read(path: string): Promise<Uint8Array | null>;
  atomicReplace(path: string, bytes: ReadonlyArray<number>): Promise<void>;
  list(path: string): Promise<
    ReadonlyArray<{
      name: string;
      kind: "file" | "directory";
      size_bytes: number | null;
    }>
  >;
  delete(path: string): Promise<void>;
}

export interface UserDataDocumentSnapshot {
  revision: number;
  bytes: Uint8Array | null;
  recovered: boolean;
}

export interface UserDataDocumentStore {
  load(): Promise<UserDataDocumentSnapshot>;
  save(
    expectedRevision: number,
    bytes: Uint8Array,
  ): Promise<UserDataDocumentSnapshot>;
}

/** Native-granted operation ports may omit delete; this type grants no authority. */
export type UserDataDocumentOperationPort = Pick<
  UserDataDocumentPort,
  "read" | "atomicReplace" | "list"
> &
  Partial<Pick<UserDataDocumentPort, "delete">>;

type OperationWork<T> = (operation: UserDataDocumentStore) => Promise<T>;
type OperationRunner = <T>(
  port: UserDataDocumentOperationPort,
  work: OperationWork<T>,
) => Promise<T>;
const operationRunners = new WeakMap<UserDataDocumentStore, OperationRunner>();
export type UserDataDocumentGarbageCollection = Readonly<{
  status: "completed" | "deferred";
  deleted: number;
}>;
const operationCollectors = new WeakMap<
  UserDataDocumentStore,
  () => Promise<UserDataDocumentGarbageCollection>
>();

/** Owner-only composition: same operation, same port and queue; this is not a grant. */
export function collectUserDataDocumentOperationGarbage(
  operation: UserDataDocumentStore,
): Promise<UserDataDocumentGarbageCollection> {
  const collect = operationCollectors.get(operation);
  if (collect === undefined)
    return Promise.reject(new Error("user_data.document.operation_required"));
  return collect();
}

/** Host-only composition: use the original store queue, never create a second writer. */
export async function runUserDataDocumentStoreOperation<T>(
  store: UserDataDocumentStore,
  port: UserDataDocumentOperationPort,
  work: OperationWork<T>,
): Promise<T> {
  const runner = operationRunners.get(store);
  if (runner === undefined)
    throw new Error("user_data.document.owner_required");
  const bound: UserDataDocumentOperationPort = Object.freeze({
    read: port.read.bind(port),
    atomicReplace: port.atomicReplace.bind(port),
    list: port.list.bind(port),
    ...(port.delete === undefined ? {} : { delete: port.delete.bind(port) }),
  });
  return runner(bound, work);
}

interface Head {
  format: typeof FORMAT;
  version: typeof USER_DATA_DOCUMENT_FORMAT_VERSION;
  revision: number;
  sizeBytes: number;
  sha256: string;
  chunks: { sha256: string; sizeBytes: number }[];
  checksum: string;
}

export async function userDataDocumentSha256(
  bytes: Uint8Array,
): Promise<string> {
  const digest = await globalThis.crypto.subtle.digest(
    "SHA-256",
    new Uint8Array(bytes).buffer,
  );
  return Array.from(new Uint8Array(digest), (byte) =>
    byte.toString(16).padStart(2, "0"),
  ).join("");
}

/** Composes the existing bounded file API. It is not a cross-process CAS service. */
export function createUserDataDocumentStore(
  port: UserDataDocumentPort,
): UserDataDocumentStore {
  let tail: Promise<unknown> = Promise.resolve();
  const knownChunks = new Set<string>();
  // A later equal body is not confirmation of an earlier candidate revision.
  const unconfirmedHeads = new Map<string, ReadonlySet<string>>();
  const exclusive = <T>(work: () => Promise<T>): Promise<T> => {
    const operation = tail.then(work);
    tail = operation.catch(() => undefined);
    return operation;
  };
  const heads = async (operationPort: UserDataDocumentOperationPort) => {
    const entries: { slot: number; head: Head }[] = [];
    let invalid = false;
    for (const slot of [0, 1]) {
      const raw = await operationPort.read(`head-${slot}.json`);
      if (raw === null) continue;
      try {
        entries.push({ slot, head: await decodeHead(raw) });
      } catch (cause) {
        if (
          cause instanceof Error &&
          cause.message === "user_data.document.version_unsupported"
        )
          throw cause;
        invalid = true;
      }
    }
    entries.sort((a, b) => b.head.revision - a.head.revision);
    const current = entries[0];
    if (
      entries.length === 2 &&
      entries[0]?.head.revision === entries[1]?.head.revision &&
      entries[0]?.head.checksum !== entries[1]?.head.checksum
    ) {
      throw new Error("user_data.document.head_conflict");
    }
    if (!current && invalid) throw new Error("user_data.document.head_corrupt");
    return { entries, current, invalid };
  };
  const readBody = async (
    operationPort: UserDataDocumentOperationPort,
    head: Head,
  ): Promise<Uint8Array> => {
    const result = new Uint8Array(head.sizeBytes);
    let offset = 0;
    for (const chunk of head.chunks) {
      const bytes = await operationPort.read(`chunks/${chunk.sha256}.bin`);
      if (
        bytes === null ||
        bytes.byteLength !== chunk.sizeBytes ||
        (await userDataDocumentSha256(bytes)) !== chunk.sha256
      ) {
        throw new Error("user_data.document.chunk_corrupt");
      }
      result.set(bytes, offset);
      offset += bytes.byteLength;
    }
    if (
      offset !== head.sizeBytes ||
      (await userDataDocumentSha256(result)) !== head.sha256
    )
      throw new Error("user_data.document.body_corrupt");
    for (const chunk of head.chunks) knownChunks.add(chunk.sha256);
    return result;
  };
  const cleanup = async (
    operationPort: UserDataDocumentOperationPort,
  ): Promise<UserDataDocumentGarbageCollection> => {
    const deleteFile = operationPort.delete;
    if (deleteFile === undefined) return { status: "deferred", deleted: 0 };
    const state = await heads(operationPort);
    if (state.invalid) return { status: "deferred", deleted: 0 };
    let deleted = 0;
    const retained = new Set(
      state.entries.flatMap((entry) =>
        entry.head.chunks.map((chunk) => chunk.sha256),
      ),
    );
    const unresolved = new Set(
      [...unconfirmedHeads.values()].flatMap((chunks) => [...chunks]),
    );
    for (const file of await operationPort.list("chunks")) {
      if (file.kind !== "file" || !/^[0-9a-f]{64}\.bin$/u.test(file.name))
        continue;
      const digest = file.name.slice(0, -4);
      if (
        knownChunks.has(digest) &&
        !retained.has(digest) &&
        !unresolved.has(digest)
      ) {
        const bytes = await operationPort.read(`chunks/${file.name}`);
        if (bytes === null || (await userDataDocumentSha256(bytes)) !== digest)
          continue;
        await deleteFile.call(operationPort, `chunks/${file.name}`);
        knownChunks.delete(digest);
        deleted += 1;
      }
    }
    return { status: "completed", deleted };
  };
  const loadUsing = async (operationPort: UserDataDocumentOperationPort) => {
    const state = await heads(operationPort);
    if (!state.current) return { revision: 0, bytes: null, recovered: false };
    return {
      revision: state.current.head.revision,
      bytes: await readBody(operationPort, state.current.head),
      recovered: state.invalid,
    };
  };
  const saveUsing = async (
    operationPort: UserDataDocumentOperationPort,
    expectedRevision: number,
    bytes: Uint8Array,
  ) => {
    if (
      !Number.isSafeInteger(expectedRevision) ||
      expectedRevision < 0 ||
      bytes.byteLength === 0 ||
      bytes.byteLength > USER_DATA_DOCUMENT_MAX_BYTES
    )
      throw new Error("user_data.document.invalid_input");
    const digest = await userDataDocumentSha256(bytes);
    const state = await heads(operationPort);
    const actualRevision = state.current?.head.revision ?? 0;
    if (actualRevision !== expectedRevision) {
      if (
        !state.invalid &&
        state.current?.head.sha256 === digest &&
        state.current.head.sizeBytes === bytes.byteLength
      ) {
        await readBody(operationPort, state.current.head);
        unconfirmedHeads.delete(state.current.head.checksum);
        return { revision: actualRevision, bytes, recovered: false };
      }
      throw new Error("user_data.document.revision_conflict");
    }
    if (state.invalid) throw new Error("user_data.document.recovery_required");
    if (actualRevision >= Number.MAX_SAFE_INTEGER)
      throw new Error("user_data.document.revision_exhausted");
    const files = await operationPort.list("chunks");
    if (
      files.length > 512 ||
      files.reduce((sum, file) => sum + (file.size_bytes ?? 0), 0) >
        64 * 1024 * 1024
    )
      throw new Error("user_data.document.capacity_reached");
    const chunks: Head["chunks"] = [];
    for (
      let offset = 0;
      offset < bytes.byteLength;
      offset += USER_DATA_DOCUMENT_CHUNK_BYTES
    ) {
      const chunk = bytes.subarray(
        offset,
        offset + USER_DATA_DOCUMENT_CHUNK_BYTES,
      );
      const sha256 = await userDataDocumentSha256(chunk);
      chunks.push({ sha256, sizeBytes: chunk.byteLength });
    }
    const unsigned: Omit<Head, "checksum"> = {
      format: FORMAT,
      version: USER_DATA_DOCUMENT_FORMAT_VERSION,
      revision: actualRevision + 1,
      sizeBytes: bytes.byteLength,
      sha256: digest,
      chunks,
    };
    const head: Head = {
      ...unsigned,
      checksum: await userDataDocumentSha256(encode(unsigned)),
    };
    unconfirmedHeads.set(
      head.checksum,
      new Set(chunks.map((chunk) => chunk.sha256)),
    );
    for (const [index, metadata] of chunks.entries()) {
      const chunk = bytes.subarray(
        index * USER_DATA_DOCUMENT_CHUNK_BYTES,
        index * USER_DATA_DOCUMENT_CHUNK_BYTES + metadata.sizeBytes,
      );
      const sha256 = metadata.sha256;
      // Revalidate reused bytes before a new head can reference them.
      const path = `chunks/${sha256}.bin`;
      const existing = await operationPort.read(path);
      if (
        existing !== null &&
        (existing.byteLength !== chunk.byteLength ||
          (await userDataDocumentSha256(existing)) !== sha256)
      )
        throw new Error("user_data.document.chunk_corrupt");
      if (existing === null)
        await operationPort.atomicReplace(path, Array.from(chunk));
      const written = await operationPort.read(path);
      if (
        written === null ||
        written.byteLength !== chunk.byteLength ||
        (await userDataDocumentSha256(written)) !== sha256
      )
        throw new Error("user_data.document.chunk_unconfirmed");
    }
    const beforeCommit = await heads(operationPort);
    if (
      beforeCommit.invalid ||
      beforeCommit.current?.head.checksum !== state.current?.head.checksum
    )
      throw new Error("user_data.document.revision_conflict");
    // Only fully validated, previously committed bodies may later be reclaimed.
    for (const entry of beforeCommit.entries)
      await readBody(operationPort, entry.head).catch(() => undefined);
    const slot = state.current ? 1 - state.current.slot : 0;
    await operationPort.atomicReplace(
      `head-${slot}.json`,
      Array.from(encode(head)),
    );
    const confirmed = await heads(operationPort);
    if (confirmed.current?.head.checksum !== head.checksum)
      throw new Error("user_data.document.commit_unconfirmed");
    unconfirmedHeads.delete(head.checksum);
    for (const chunk of chunks) knownChunks.add(chunk.sha256);
    // Cleanup is never allowed to turn a confirmed commit into an unknown write.
    await cleanup(operationPort).catch(() => undefined);
    return { revision: head.revision, bytes, recovered: false };
  };
  const store: UserDataDocumentStore = Object.freeze({
    load: () => exclusive(() => loadUsing(port)),
    save: (expectedRevision: number, input: Uint8Array) => {
      const bytes = input.slice();
      return exclusive(() => saveUsing(port, expectedRevision, bytes));
    },
  });
  const runOperation: OperationRunner = <T>(
    operationPort: UserDataDocumentOperationPort,
    work: OperationWork<T>,
  ) =>
    exclusive(async () => {
      let accepting = true;
      let selectedPort: UserDataDocumentOperationPort | null = operationPort;
      let localTail: Promise<void> = Promise.resolve();
      let operationFailed = false;
      let operationError: unknown;
      const run = <R>(
        action: (selected: UserDataDocumentOperationPort) => Promise<R>,
      ): Promise<R> => {
        if (!accepting || selectedPort === null)
          return Promise.reject(
            new Error("user_data.document.operation_closed"),
          );
        const selected = selectedPort;
        const next = localTail.then(() => action(selected));
        localTail = next.then(
          () => undefined,
          (error: unknown) => {
            if (!operationFailed) operationError = error;
            operationFailed = true;
          },
        );
        return next;
      };
      const operation: UserDataDocumentStore = Object.freeze({
        load: () => run(loadUsing),
        save: (expectedRevision: number, input: Uint8Array) => {
          if (!accepting || selectedPort === null)
            return Promise.reject(
              new Error("user_data.document.operation_closed"),
            );
          const bytes = input.slice();
          return run((selected) =>
            saveUsing(selected, expectedRevision, bytes),
          );
        },
      });
      operationCollectors.set(operation, () => run(cleanup));
      let outcome: { ok: true; value: T } | { ok: false; error: unknown };
      try {
        outcome = { ok: true, value: await work(operation) };
      } catch (error) {
        outcome = { ok: false, error };
      } finally {
        // Close admission first, then drain work accepted before callback return.
        accepting = false;
        await localTail;
        selectedPort = null;
      }
      if (!outcome.ok) throw outcome.error;
      if (operationFailed) throw operationError;
      return outcome.value;
    });
  operationRunners.set(store, runOperation);
  return store;
}

const encode = (value: unknown): Uint8Array =>
  new TextEncoder().encode(JSON.stringify(value));
const isRecord = (value: unknown): value is Record<string, unknown> =>
  value !== null && typeof value === "object" && !Array.isArray(value);
const digestPattern = /^[0-9a-f]{64}$/u;

async function decodeHead(bytes: Uint8Array): Promise<Head> {
  if (bytes.byteLength > MAX_HEAD_BYTES)
    throw new Error("user_data.document.head_corrupt");
  const value: unknown = JSON.parse(
    new TextDecoder("utf-8", { fatal: true }).decode(bytes),
  );
  if (
    isRecord(value) &&
    value.format === FORMAT &&
    value.version !== USER_DATA_DOCUMENT_FORMAT_VERSION
  )
    throw new Error("user_data.document.version_unsupported");
  if (
    !isRecord(value) ||
    Object.keys(value).sort().join(",") !==
      "checksum,chunks,format,revision,sha256,sizeBytes,version" ||
    value.format !== FORMAT ||
    value.version !== USER_DATA_DOCUMENT_FORMAT_VERSION ||
    typeof value.revision !== "number" ||
    !Number.isSafeInteger(value.revision) ||
    value.revision < 1 ||
    typeof value.sizeBytes !== "number" ||
    !Number.isSafeInteger(value.sizeBytes) ||
    value.sizeBytes < 1 ||
    value.sizeBytes > USER_DATA_DOCUMENT_MAX_BYTES ||
    typeof value.sha256 !== "string" ||
    !digestPattern.test(value.sha256) ||
    typeof value.checksum !== "string" ||
    !digestPattern.test(value.checksum) ||
    !Array.isArray(value.chunks) ||
    value.chunks.length < 1 ||
    value.chunks.length >
      Math.ceil(USER_DATA_DOCUMENT_MAX_BYTES / USER_DATA_DOCUMENT_CHUNK_BYTES)
  )
    throw new Error("user_data.document.head_corrupt");
  let total = 0;
  for (const chunk of value.chunks) {
    if (
      !isRecord(chunk) ||
      Object.keys(chunk).sort().join(",") !== "sha256,sizeBytes" ||
      typeof chunk.sha256 !== "string" ||
      !digestPattern.test(chunk.sha256) ||
      typeof chunk.sizeBytes !== "number" ||
      !Number.isSafeInteger(chunk.sizeBytes) ||
      chunk.sizeBytes < 1 ||
      chunk.sizeBytes > USER_DATA_DOCUMENT_CHUNK_BYTES
    )
      throw new Error("user_data.document.head_corrupt");
    total += chunk.sizeBytes;
  }
  if (total !== value.sizeBytes)
    throw new Error("user_data.document.head_corrupt");
  const head = value as unknown as Head;
  const { checksum, ...unsigned } = head;
  if ((await userDataDocumentSha256(encode(unsigned))) !== checksum)
    throw new Error("user_data.document.head_corrupt");
  return head;
}
