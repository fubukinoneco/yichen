export const BOUNDED_RPC_BYTE_CHUNK = 32 * 1024;

export type BoundedRpcBytes = Readonly<{
  result_ref: string;
  size_bytes: number;
  sha256: string;
}>;

export type BoundedRpcWriteInput = Readonly<{
  call_id: string;
  size_bytes: number;
  sha256: string;
}>;

type Write = {
  input: BoundedRpcWriteInput;
  metadata: string;
  bytes: Uint8Array;
  offset: number;
  sink: (bytes: Uint8Array) => Promise<unknown>;
  commit?: Promise<unknown>;
  settled: boolean;
};
const fail = (code: string) => Object.assign(new Error(`component.byte_transfer.${code}`), { code: `component.byte_transfer.${code}` });
const natural = (value: unknown): value is number => Number.isSafeInteger(value) && (value as number) >= 0;
const ref = (value: unknown): value is string => typeof value === "string" && /^[A-Za-z0-9_-]{1,96}$/u.test(value);
export async function boundedRpcBytesSha256(bytes: Uint8Array): Promise<string> {
  const digest = await crypto.subtle.digest("SHA-256", new Uint8Array(bytes).buffer);
  return Array.from(new Uint8Array(digest), value => value.toString(16).padStart(2, "0")).join("");
}

/** Byte transport only. A sink must retain its original capability and writer. */
export function createBoundedRpcByteTransfers(options: Readonly<{
  isCurrent: () => boolean;
  maximumTransfers?: number;
  maximumRetainedBytes?: number;
  nextRef?: () => string;
}>) {
  const maximumTransfers = options.maximumTransfers ?? 4;
  const maximumRetainedBytes = options.maximumRetainedBytes ?? 64 * 1024 * 1024;
  if (!natural(maximumTransfers) || maximumTransfers < 1 || maximumTransfers > 16
    || !natural(maximumRetainedBytes) || maximumRetainedBytes < 1 || maximumRetainedBytes > 128 * 1024 * 1024)
    throw fail("budget_invalid");
  const reads = new Map<string, Uint8Array>();
  const writes = new Map<string, Write>();
  const calls = new Map<string, string>();
  let retired = false;
  const current = () => { if (retired || !options.isCurrent()) throw fail("retired"); };
  const retained = () => [...reads.values()].reduce((sum, bytes) => sum + bytes.length, 0)
    + [...writes.values()].reduce((sum, write) => sum + write.bytes.length, 0);
  const newRef = () => {
    const value = options.nextRef?.() ?? crypto.randomUUID();
    if (!ref(value) || reads.has(value) || writes.has(value)) throw fail("reference_unavailable");
    return value;
  };
  const maximum = (bytes: number) => {
    if (!natural(bytes) || bytes > maximumRetainedBytes) throw fail("budget_invalid");
  };
  return Object.freeze({
    hasRead: (resultRef: string) => reads.has(resultRef),
    hasWrite: (stageRef: string) => writes.has(stageRef),
    hasStartedWrite: (stageRef: string) => writes.get(stageRef)?.commit !== undefined,
    async publishRead(input: Uint8Array, maximumBytes: number): Promise<BoundedRpcBytes> {
      current(); maximum(maximumBytes);
      if (!(input instanceof Uint8Array) || input.length > maximumBytes) throw fail("read_limit");
      if (reads.size >= maximumTransfers || retained() + input.length > maximumRetainedBytes) throw fail("busy");
      const bytes = new Uint8Array(input), resultRef = newRef();
      reads.set(resultRef, bytes);
      return Object.freeze({ result_ref: resultRef, size_bytes: bytes.length, sha256: await boundedRpcBytesSha256(bytes) });
    },
    read(resultRef: string, offset: number): Readonly<{ result_ref: string; offset: number; bytes: readonly number[] }> {
      current();
      if (!ref(resultRef) || !natural(offset)) throw fail("request_invalid");
      const bytes = reads.get(resultRef);
      if (bytes === undefined || offset > bytes.length || offset === bytes.length && bytes.length !== 0) throw fail("read_reference_invalid");
      return Object.freeze({ result_ref: resultRef, offset, bytes: Array.from(bytes.subarray(offset, offset + BOUNDED_RPC_BYTE_CHUNK)) });
    },
    releaseRead(resultRef: string): void {
      current(); if (!ref(resultRef)) throw fail("request_invalid");
      reads.delete(resultRef);
    },
    beginWrite(input: BoundedRpcWriteInput, maximumBytes: number, metadata: string,
      sink: (bytes: Uint8Array) => Promise<unknown>): Readonly<{ stage_ref: string; next_offset: number }> {
      current(); maximum(maximumBytes);
      if (!ref(input.call_id) || !natural(input.size_bytes) || input.size_bytes > maximumBytes
        || !/^[0-9a-f]{64}$/u.test(input.sha256) || typeof metadata !== "string" || metadata.length > 8192)
        throw fail("request_invalid");
      const previousRef = calls.get(input.call_id);
      if (previousRef !== undefined) {
        const previous = writes.get(previousRef)!;
        if (previous.metadata !== metadata || previous.input.size_bytes !== input.size_bytes || previous.input.sha256 !== input.sha256)
          throw fail("write_conflict");
        return Object.freeze({ stage_ref: previousRef, next_offset: 0 });
      }
      for (const [oldRef, old] of writes) {
        if (writes.size < 64) break;
        if (old.settled) { writes.delete(oldRef); calls.delete(old.input.call_id); }
      }
      if ([...writes.values()].filter(write => !write.settled).length >= maximumTransfers
        || retained() + input.size_bytes > maximumRetainedBytes) throw fail("busy");
      const stageRef = newRef();
      writes.set(stageRef, { input: Object.freeze({ ...input }), metadata, bytes: new Uint8Array(input.size_bytes),
        offset: 0, sink, settled: false });
      calls.set(input.call_id, stageRef);
      return Object.freeze({ stage_ref: stageRef, next_offset: 0 });
    },
    appendWrite(stageRef: string, offset: number, bytes: readonly number[]): Readonly<{ next_offset: number }> {
      current();
      if (!ref(stageRef) || !natural(offset) || !Array.isArray(bytes) || bytes.length > BOUNDED_RPC_BYTE_CHUNK
        || !bytes.every(value => Number.isInteger(value) && value >= 0 && value <= 255)) throw fail("request_invalid");
      const write = writes.get(stageRef);
      if (write === undefined || write.commit !== undefined || offset + bytes.length > write.bytes.length) throw fail("stage_invalid");
      if (offset === write.offset) { write.bytes.set(bytes, offset); write.offset += bytes.length; }
      else if (offset > write.offset || offset + bytes.length > write.offset
        || !bytes.every((value, index) => write.bytes[offset + index] === value)) throw fail("stage_invalid");
      return Object.freeze({ next_offset: offset + bytes.length });
    },
    commitWrite(stageRef: string): Promise<unknown> {
      current();
      const write = writes.get(stageRef);
      if (write === undefined) return Promise.reject(fail("stage_invalid"));
      if (write.commit !== undefined) return write.commit;
      if (write.offset !== write.bytes.length) return Promise.reject(fail("stage_invalid"));
      write.commit ??= Promise.resolve().then(async () => {
        current();
        if (await boundedRpcBytesSha256(write.bytes) !== write.input.sha256) throw fail("digest_mismatch");
        current();
        const result = await write.sink(new Uint8Array(write.bytes));
        // A resolved sink result is transport completion, not necessarily saved business data.
        return result;
      }).finally(() => {
        write.settled = true;
        write.bytes = new Uint8Array(0);
      });
      return write.commit;
    },
    releaseWrite(stageRef: string): void {
      current(); if (!ref(stageRef)) throw fail("request_invalid");
      const write = writes.get(stageRef);
      if (write === undefined) return;
      if (write.commit !== undefined && !write.settled) throw fail("write_unconfirmed");
      writes.delete(stageRef); calls.delete(write.input.call_id);
    },
    retire: async () => {
      retired = true;
      await Promise.allSettled([...writes.values()].flatMap(write => write.commit === undefined ? [] : [write.commit]));
      reads.clear(); writes.clear(); calls.clear();
    },
  });
}

export async function receiveBoundedRpcBytes(
  reference: BoundedRpcBytes,
  maximumBytes: number,
  read: (resultRef: string, offset: number) => Promise<Readonly<{ result_ref: string; offset: number; bytes: readonly number[] }>>,
  release: (resultRef: string) => Promise<void>,
): Promise<Uint8Array> {
  if (!ref(reference.result_ref) || !natural(reference.size_bytes) || reference.size_bytes > maximumBytes
    || !/^[0-9a-f]{64}$/u.test(reference.sha256)) throw fail("response_invalid");
  const bytes = new Uint8Array(reference.size_bytes);
  for (let offset = 0; offset < bytes.length; offset += BOUNDED_RPC_BYTE_CHUNK) {
    const chunk = await read(reference.result_ref, offset);
    if (chunk.result_ref !== reference.result_ref || chunk.offset !== offset || !Array.isArray(chunk.bytes)
      || chunk.bytes.length !== Math.min(BOUNDED_RPC_BYTE_CHUNK, bytes.length - offset)
      || !chunk.bytes.every(value => Number.isInteger(value) && value >= 0 && value <= 255)) throw fail("response_invalid");
    bytes.set(chunk.bytes, offset);
  }
  if (await boundedRpcBytesSha256(bytes) !== reference.sha256) throw fail("response_invalid");
  await release(reference.result_ref).catch(() => undefined);
  return bytes;
}

/** One invocation, one staged body and at most one original sink invocation. */
export async function sendBoundedRpcBytes<T>(bytes: Uint8Array, maximumBytes: number, ports: Readonly<{
  begin(input: BoundedRpcWriteInput): Promise<Readonly<{ stage_ref: string; next_offset: number }>>;
  append(stageRef: string, offset: number, bytes: readonly number[]): Promise<Readonly<{ next_offset: number }>>;
  commit(stageRef: string): Promise<T>;
  release(stageRef: string): Promise<void>;
}>): Promise<T> {
  if (!(bytes instanceof Uint8Array) || bytes.length > maximumBytes) throw fail("write_limit");
  const body = new Uint8Array(bytes);
  const input = { call_id: crypto.randomUUID(), size_bytes: body.length, sha256: await boundedRpcBytesSha256(body) };
  const stage = await ports.begin(input);
  if (!ref(stage.stage_ref) || stage.next_offset !== 0) throw fail("response_invalid");
  for (let offset = 0; offset < body.length; offset += BOUNDED_RPC_BYTE_CHUNK) {
    const end = Math.min(offset + BOUNDED_RPC_BYTE_CHUNK, body.length);
    const result = await ports.append(stage.stage_ref, offset, Array.from(body.subarray(offset, end)));
    if (result.next_offset !== end) throw fail("response_invalid");
  }
  const result = await ports.commit(stage.stage_ref);
  await ports.release(stage.stage_ref).catch(() => undefined);
  return result;
}
