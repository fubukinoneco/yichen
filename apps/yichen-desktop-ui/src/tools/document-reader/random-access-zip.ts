import {
  type Entry,
  type FileEntry,
  Reader,
  terminateWorkers,
  Uint8ArrayWriter,
  Writer,
  ZipReader,
} from "@zip.js/zip.js/index-native.js";

import {
  SYSTEM_FILE_BYTE_SOURCE_MAX_RANGE_BYTES,
  SYSTEM_FILE_PICKER_LARGE_SOURCE_MAX_BYTES,
  type SystemFileByteSource,
} from "../system-file-picker.js";

export const RANDOM_ACCESS_ZIP_MAX_ENTRIES = 4_096;
export const RANDOM_ACCESS_ZIP_MAX_ENTRY_BYTES = 128 * 1024 * 1024;
export const RANDOM_ACCESS_ZIP_MAX_TOTAL_BYTES =
  SYSTEM_FILE_PICKER_LARGE_SOURCE_MAX_BYTES;
export const RANDOM_ACCESS_ZIP_MAX_COMPRESSION_RATIO = 200;
export const RANDOM_ACCESS_ZIP_MAX_CENTRAL_DIRECTORY_BYTES = 16 * 1024 * 1024;
export const RANDOM_ACCESS_ZIP_MAX_PENDING_READS = 8;

export type RandomAccessZipErrorCode =
  | "capacity_reached"
  | "cleanup_failed"
  | "closed"
  | "compression_ratio_exceeded"
  | "encrypted_archive"
  | "entry_limit_exceeded"
  | "entry_not_found"
  | "entry_too_large"
  | "expanded_size_exceeded"
  | "extraction_failed"
  | "invalid_archive"
  | "source_too_large"
  | "unsafe_path";

export class RandomAccessZipError extends Error {
  readonly code: RandomAccessZipErrorCode;

  constructor(
    code: RandomAccessZipErrorCode,
    message: string,
    cause?: unknown,
  ) {
    super(message, { cause });
    this.name = "RandomAccessZipError";
    this.code = code;
  }
}

export type RandomAccessZipEntry = Readonly<{
  id: string;
  path: string;
  directory: boolean;
  compressedBytes: number;
  uncompressedBytes: number;
  compressionMethod: number;
}>;

export type RandomAccessZipArchive = Readonly<{
  sourceSizeBytes: number;
  totalUncompressedBytes: number;
  entries: ReadonlyArray<RandomAccessZipEntry>;
  readEntry(
    entryId: string,
    options?: Readonly<{ signal?: AbortSignal }>,
  ): Promise<Uint8Array>;
  close(): Promise<void>;
}>;

export type RandomAccessZipOpenOptions = Readonly<{
  maxEntries?: number;
  maxEntryBytes?: number;
  maxTotalBytes?: number;
  maxCompressionRatio?: number;
  signal?: AbortSignal;
  /** Disable nested workers only when the caller already owns an isolated worker. */
  useWebWorkers?: boolean;
}>;

type ZipLimits = Readonly<{
  maxEntries: number;
  maxEntryBytes: number;
  maxTotalBytes: number;
  maxCompressionRatio: number;
}>;

type ValidatedEntries = Readonly<{
  entries: ReadonlyArray<RandomAccessZipEntry>;
  entriesById: Map<string, Entry>;
  filesById: Map<string, FileEntry>;
  totalUncompressedBytes: number;
}>;

const ZIP_SUPPORTED_COMPRESSION_METHODS = new Set([0, 8, 9]);
const textEncoder = new TextEncoder();
let zipOperationTail: Promise<void> = Promise.resolve();

export async function openRandomAccessZip(
  source: SystemFileByteSource,
  options: RandomAccessZipOpenOptions = {},
): Promise<RandomAccessZipArchive> {
  validateSource(source);
  const limits = normalizeLimits(options);
  if (
    options.useWebWorkers !== undefined &&
    typeof options.useWebWorkers !== "boolean"
  )
    throw new TypeError("Invalid ZIP worker strategy.");
  const useWebWorkers = options.useWebWorkers ?? true;
  throwIfAborted(options.signal);
  const sourceReader = new SystemFileByteSourceReader(source);
  const zipReader = new ZipReader(sourceReader, {
    checkAmbiguity: true,
    maxAppendedDataSize: 0,
    strictness: "strict",
    transferStreams: true,
    useCompressionStream: true,
    useWebWorkers,
  });
  try {
    const validated = await enqueueZipOperation(options.signal, () =>
      sourceReader.withSignal(options.signal, async () => {
        const rawEntries = await zipReader.getEntries({
          checkAmbiguity: true,
          maxAppendedDataSize: 0,
          strictness: "strict",
        });
        const result = validateEntries(rawEntries, source.sizeBytes, limits);
        await preflightLocalEntries(result.filesById, options.signal);
        return result;
      }),
    );
    return new RandomAccessZipArchiveImpl(
      source.sizeBytes,
      zipReader,
      sourceReader,
      limits,
      validated,
      useWebWorkers,
    );
  } catch (cause) {
    try {
      await enqueueZipOperation(undefined, () => zipReader.close());
    } catch (cleanupCause) {
      throw new RandomAccessZipError(
        "cleanup_failed",
        "The failed ZIP open could not release its resources.",
        new AggregateError(
          [cause, cleanupCause],
          "random_access_zip.open_cleanup_failed",
        ),
      );
    }
    throw normalizeZipError(
      cause,
      "invalid_archive",
      "The ZIP archive is invalid.",
    );
  }
}

class RandomAccessZipArchiveImpl implements RandomAccessZipArchive {
  readonly sourceSizeBytes: number;
  readonly totalUncompressedBytes: number;
  readonly entries: ReadonlyArray<RandomAccessZipEntry>;
  private readonly entriesById: Map<string, Entry>;
  private readonly filesById: Map<string, FileEntry>;
  private zipReader: ZipReader<SystemFileByteSource> | null;
  private sourceReader: SystemFileByteSourceReader | null;
  private state: "open" | "closing" | "closed" = "open";
  private pendingReads = 0;
  private closePromise: Promise<void> | null = null;

  constructor(
    sourceSizeBytes: number,
    zipReader: ZipReader<SystemFileByteSource>,
    sourceReader: SystemFileByteSourceReader,
    private readonly limits: ZipLimits,
    validated: ValidatedEntries,
    private readonly useWebWorkers: boolean,
  ) {
    this.sourceSizeBytes = sourceSizeBytes;
    this.totalUncompressedBytes = validated.totalUncompressedBytes;
    this.entries = validated.entries;
    this.entriesById = validated.entriesById;
    this.filesById = validated.filesById;
    this.zipReader = zipReader;
    this.sourceReader = sourceReader;
  }

  async readEntry(
    entryId: string,
    options: Readonly<{ signal?: AbortSignal }> = {},
  ): Promise<Uint8Array> {
    if (this.state !== "open") {
      throw new RandomAccessZipError("closed", "The ZIP archive is closed.");
    }
    const metadata = this.entriesById.get(entryId);
    const fileEntry = this.filesById.get(entryId);
    const sourceReader = this.sourceReader;
    if (
      metadata === undefined ||
      fileEntry === undefined ||
      metadata.directory ||
      sourceReader === null
    ) {
      throw new RandomAccessZipError(
        "entry_not_found",
        "The ZIP entry does not identify a readable file.",
      );
    }
    if (this.pendingReads >= RANDOM_ACCESS_ZIP_MAX_PENDING_READS) {
      throw new RandomAccessZipError(
        "capacity_reached",
        "The ZIP entry read queue has reached its limit.",
      );
    }
    throwIfAborted(options.signal);
    this.pendingReads += 1;
    try {
      const writer = new BoundedUint8ArrayWriter(
        metadata.uncompressedSize,
        this.limits.maxEntryBytes,
        options.signal,
      );
      return await enqueueZipOperation(options.signal, () =>
        sourceReader.withSignal(options.signal, () =>
          fileEntry.getData(
            writer,
            extractionOptions(options.signal, false, this.useWebWorkers),
          ),
        ),
      );
    } catch (cause) {
      throw normalizeZipError(
        cause,
        "extraction_failed",
        "The ZIP entry could not be extracted.",
      );
    } finally {
      this.pendingReads -= 1;
    }
  }

  close(): Promise<void> {
    if (this.closePromise !== null) return this.closePromise;
    this.state = "closing";
    const zipReader = this.zipReader;
    this.closePromise = enqueueZipOperation(undefined, () =>
      zipReader === null ? Promise.resolve() : zipReader.close(),
    )
      .catch((cause: unknown) => {
        throw new RandomAccessZipError(
          "cleanup_failed",
          "The ZIP archive could not release its resources.",
          cause,
        );
      })
      .finally(() => {
        this.state = "closed";
        this.entriesById.clear();
        this.filesById.clear();
        this.zipReader = null;
        this.sourceReader = null;
      });
    return this.closePromise;
  }
}

class SystemFileByteSourceReader extends Reader<SystemFileByteSource> {
  private active = false;
  private activeSignal: AbortSignal | undefined;

  constructor(private readonly source: SystemFileByteSource) {
    super(source);
    this.size = source.sizeBytes;
  }

  async withSignal<T>(
    signal: AbortSignal | undefined,
    operation: () => Promise<T>,
  ): Promise<T> {
    if (this.active) {
      throw new RandomAccessZipError(
        "capacity_reached",
        "Concurrent ZIP source reads are not supported.",
      );
    }
    this.active = true;
    this.activeSignal = signal;
    try {
      throwIfAborted(signal);
      return await operation();
    } finally {
      this.active = false;
      this.activeSignal = undefined;
    }
  }

  override async readUint8Array(
    index: number,
    length: number,
  ): Promise<Uint8Array> {
    if (
      !Number.isSafeInteger(index) ||
      index < 0 ||
      index > this.size ||
      !Number.isSafeInteger(length) ||
      length < 0
    ) {
      throw new RandomAccessZipError(
        "invalid_archive",
        "The ZIP archive requested an invalid source range.",
      );
    }
    if (length > RANDOM_ACCESS_ZIP_MAX_CENTRAL_DIRECTORY_BYTES) {
      throw new RandomAccessZipError(
        "entry_limit_exceeded",
        "The ZIP central directory exceeds its metadata limit.",
      );
    }
    throwIfAborted(this.activeSignal);
    const effectiveLength = Math.min(length, this.size - index);
    if (effectiveLength === 0) return new Uint8Array(0);
    const result = new Uint8Array(effectiveLength);
    let written = 0;
    while (written < effectiveLength) {
      throwIfAborted(this.activeSignal);
      const chunkLength = Math.min(
        this.source.maxRangeBytes,
        effectiveLength - written,
      );
      const chunk = await this.source.readRange(index + written, chunkLength, {
        ...(this.activeSignal === undefined
          ? {}
          : { signal: this.activeSignal }),
      });
      if (!(chunk instanceof Uint8Array) || chunk.byteLength !== chunkLength) {
        throw new RandomAccessZipError(
          "invalid_archive",
          "The ZIP source returned an incomplete range.",
        );
      }
      result.set(chunk, written);
      written += chunk.byteLength;
    }
    return result;
  }
}

class BoundedUint8ArrayWriter extends Writer<Uint8Array> {
  private data = new Uint8Array(0);
  private offset = 0;

  constructor(
    private readonly expectedBytes: number,
    private readonly maxBytes: number,
    private readonly signal: AbortSignal | undefined,
  ) {
    super();
  }

  override async init(size = 0): Promise<void> {
    throwIfAborted(this.signal);
    if (size !== this.expectedBytes || size > this.maxBytes) {
      throw new RandomAccessZipError(
        "entry_too_large",
        "The ZIP entry declared an unsafe expanded size.",
      );
    }
    this.data = new Uint8Array(size);
    await super.init?.(size);
  }

  override async writeUint8Array(array: Uint8Array): Promise<void> {
    throwIfAborted(this.signal);
    if (
      this.offset + array.byteLength > this.expectedBytes ||
      this.offset + array.byteLength > this.maxBytes
    ) {
      throw new RandomAccessZipError(
        "entry_too_large",
        "The ZIP entry expanded beyond its declared limit.",
      );
    }
    this.data.set(array, this.offset);
    this.offset += array.byteLength;
  }

  override async getData(): Promise<Uint8Array> {
    throwIfAborted(this.signal);
    if (this.offset !== this.expectedBytes) {
      throw new RandomAccessZipError(
        "extraction_failed",
        "The ZIP entry ended before its declared size.",
      );
    }
    return this.data;
  }
}

function validateSource(source: SystemFileByteSource): void {
  if (
    source === null ||
    typeof source !== "object" ||
    !Number.isSafeInteger(source.sizeBytes) ||
    source.sizeBytes < 1 ||
    source.sizeBytes > SYSTEM_FILE_PICKER_LARGE_SOURCE_MAX_BYTES ||
    !Number.isSafeInteger(source.maxRangeBytes) ||
    source.maxRangeBytes < 1 ||
    source.maxRangeBytes > SYSTEM_FILE_BYTE_SOURCE_MAX_RANGE_BYTES ||
    typeof source.readRange !== "function"
  ) {
    throw new RandomAccessZipError(
      "source_too_large",
      "The ZIP source does not satisfy the bounded range contract.",
    );
  }
}

function normalizeLimits(options: RandomAccessZipOpenOptions): ZipLimits {
  return Object.freeze({
    maxEntries: boundedInteger(
      options.maxEntries,
      RANDOM_ACCESS_ZIP_MAX_ENTRIES,
      RANDOM_ACCESS_ZIP_MAX_ENTRIES,
    ),
    maxEntryBytes: boundedInteger(
      options.maxEntryBytes,
      RANDOM_ACCESS_ZIP_MAX_ENTRY_BYTES,
      RANDOM_ACCESS_ZIP_MAX_ENTRY_BYTES,
    ),
    maxTotalBytes: boundedInteger(
      options.maxTotalBytes,
      RANDOM_ACCESS_ZIP_MAX_TOTAL_BYTES,
      RANDOM_ACCESS_ZIP_MAX_TOTAL_BYTES,
    ),
    maxCompressionRatio: boundedNumber(
      options.maxCompressionRatio,
      RANDOM_ACCESS_ZIP_MAX_COMPRESSION_RATIO,
      RANDOM_ACCESS_ZIP_MAX_COMPRESSION_RATIO,
    ),
  });
}

function validateEntries(
  rawEntries: ReadonlyArray<Entry>,
  sourceSizeBytes: number,
  limits: ZipLimits,
): ValidatedEntries {
  if (rawEntries.length === 0) {
    throw new RandomAccessZipError(
      "invalid_archive",
      "The ZIP archive contains no entries.",
    );
  }
  if (rawEntries.length > limits.maxEntries) {
    throw new RandomAccessZipError(
      "entry_limit_exceeded",
      "The ZIP archive contains too many entries.",
    );
  }
  const entries: RandomAccessZipEntry[] = [];
  const entriesById = new Map<string, Entry>();
  const filesById = new Map<string, FileEntry>();
  const normalizedPaths = new Set<string>();
  let totalCompressedBytes = 0;
  let totalUncompressedBytes = 0;
  for (const [index, rawEntry] of rawEntries.entries()) {
    const path = safeArchivePath(rawEntry.filename, rawEntry.directory);
    if (!normalizedPaths.add(path)) {
      throw new RandomAccessZipError(
        "unsafe_path",
        "The ZIP archive contains duplicate normalized paths.",
      );
    }
    const compressedBytes = safeSize(rawEntry.compressedSize);
    const uncompressedBytes = safeSize(rawEntry.uncompressedSize);
    if (rawEntry.encrypted) {
      throw new RandomAccessZipError(
        "encrypted_archive",
        "Encrypted ZIP entries are not supported.",
      );
    }
    if (isSymbolicLink(rawEntry)) {
      throw new RandomAccessZipError(
        "unsafe_path",
        "Symbolic links are not permitted in ZIP archives.",
      );
    }
    if (
      !rawEntry.directory &&
      !ZIP_SUPPORTED_COMPRESSION_METHODS.has(rawEntry.compressionMethod)
    ) {
      throw new RandomAccessZipError(
        "invalid_archive",
        "The ZIP entry uses an unsupported compression method.",
      );
    }
    if (uncompressedBytes > limits.maxEntryBytes) {
      throw new RandomAccessZipError(
        "entry_too_large",
        "A ZIP entry exceeds the expanded entry limit.",
      );
    }
    if (
      uncompressedBytes > 0 &&
      uncompressedBytes / Math.max(compressedBytes, 1) >
        limits.maxCompressionRatio
    ) {
      throw new RandomAccessZipError(
        "compression_ratio_exceeded",
        "A ZIP entry exceeds the compression ratio limit.",
      );
    }
    totalCompressedBytes = safeTotal(
      totalCompressedBytes,
      compressedBytes,
      sourceSizeBytes,
      "invalid_archive",
    );
    totalUncompressedBytes = safeTotal(
      totalUncompressedBytes,
      uncompressedBytes,
      limits.maxTotalBytes,
      "expanded_size_exceeded",
    );
    const id = `zip-entry-${index}`;
    const metadata = Object.freeze({
      id,
      path,
      directory: rawEntry.directory,
      compressedBytes,
      uncompressedBytes,
      compressionMethod: rawEntry.compressionMethod,
    });
    entries.push(metadata);
    entriesById.set(id, rawEntry);
    if (!rawEntry.directory && "getData" in rawEntry) {
      filesById.set(id, rawEntry);
    }
  }
  return Object.freeze({
    entries: Object.freeze(entries),
    entriesById,
    filesById,
    totalUncompressedBytes,
  });
}

async function preflightLocalEntries(
  filesById: ReadonlyMap<string, FileEntry>,
  signal: AbortSignal | undefined,
): Promise<void> {
  for (const entry of filesById.values()) {
    throwIfAborted(signal);
    await entry.getData(
      new Uint8ArrayWriter(),
      extractionOptions(signal, true),
    );
  }
}

function extractionOptions(
  signal: AbortSignal | undefined,
  checkOnly = false,
  useWebWorkers = true,
) {
  return {
    checkAmbiguity: true,
    checkOverlappingEntry: true,
    checkOverlappingEntryOnly: checkOnly,
    checkSignature: !checkOnly,
    preventClose: true,
    strictness: "strict" as const,
    transferStreams: true,
    useCompressionStream: true,
    useWebWorkers: !checkOnly && useWebWorkers,
    ...(signal === undefined ? {} : { signal }),
  };
}

function safeArchivePath(filename: string, directory: boolean): string {
  if (
    filename.length === 0 ||
    filename.includes("\0") ||
    filename.includes("\\") ||
    filename.startsWith("/") ||
    /^[A-Za-z]:/u.test(filename) ||
    filename.split("").some((character) => character.charCodeAt(0) < 32)
  ) {
    throw new RandomAccessZipError(
      "unsafe_path",
      "The ZIP archive contains an unsafe path.",
    );
  }
  const candidate =
    directory && filename.endsWith("/") ? filename.slice(0, -1) : filename;
  const components = candidate.split("/");
  if (
    candidate.length === 0 ||
    components.length > 128 ||
    components.some(
      (component) =>
        component.length === 0 || component === "." || component === "..",
    )
  ) {
    throw new RandomAccessZipError(
      "unsafe_path",
      "The ZIP archive contains a traversing path.",
    );
  }
  const normalized = components
    .map((component) => component.normalize("NFC"))
    .join("/");
  if (textEncoder.encode(normalized).byteLength > 1_024) {
    throw new RandomAccessZipError(
      "unsafe_path",
      "The ZIP archive path exceeds its length limit.",
    );
  }
  return normalized;
}

function isSymbolicLink(entry: Entry): boolean {
  return (
    typeof entry.unixMode === "number" &&
    (entry.unixMode & 0o170000) === 0o120000
  );
}

function safeSize(value: number): number {
  if (!Number.isSafeInteger(value) || value < 0) {
    throw new RandomAccessZipError(
      "invalid_archive",
      "The ZIP archive contains an invalid entry size.",
    );
  }
  return value;
}

function safeTotal(
  current: number,
  increment: number,
  maximum: number,
  code: "expanded_size_exceeded" | "invalid_archive",
): number {
  const next = current + increment;
  if (!Number.isSafeInteger(next) || next > maximum) {
    throw new RandomAccessZipError(
      code,
      code === "expanded_size_exceeded"
        ? "The ZIP archive exceeds the total expanded size limit."
        : "The ZIP archive contains impossible compressed sizes.",
    );
  }
  return next;
}

function boundedInteger(
  value: number | undefined,
  fallback: number,
  maximum: number,
): number {
  const normalized = value ?? fallback;
  if (
    !Number.isSafeInteger(normalized) ||
    normalized < 1 ||
    normalized > maximum
  ) {
    throw new RandomAccessZipError(
      "invalid_archive",
      "The ZIP safety limits are invalid.",
    );
  }
  return normalized;
}

function boundedNumber(
  value: number | undefined,
  fallback: number,
  maximum: number,
): number {
  const normalized = value ?? fallback;
  if (!Number.isFinite(normalized) || normalized < 1 || normalized > maximum) {
    throw new RandomAccessZipError(
      "invalid_archive",
      "The ZIP safety limits are invalid.",
    );
  }
  return normalized;
}

function enqueueZipOperation<T>(
  signal: AbortSignal | undefined,
  operation: () => Promise<T>,
): Promise<T> {
  const run = async (): Promise<T> => {
    throwIfAborted(signal);
    let outcome:
      | Readonly<{ ok: true; value: T }>
      | Readonly<{ ok: false; error: unknown }>;
    try {
      outcome = { ok: true, value: await operation() };
    } catch (cause) {
      outcome = { ok: false, error: cause };
    }
    let cleanupFailure: unknown;
    try {
      await terminateWorkers();
    } catch (cause) {
      cleanupFailure = cause;
    }
    if (!outcome.ok) {
      if (cleanupFailure !== undefined) {
        throw new AggregateError(
          [outcome.error, cleanupFailure],
          "random_access_zip.worker_cleanup_failed",
        );
      }
      throw outcome.error;
    }
    if (cleanupFailure !== undefined) throw cleanupFailure;
    return outcome.value;
  };
  const task = zipOperationTail.then(run, run);
  zipOperationTail = task.then(
    () => undefined,
    () => undefined,
  );
  return task;
}

function throwIfAborted(signal: AbortSignal | undefined): void {
  if (signal?.aborted === true) {
    throw new DOMException("The ZIP operation was aborted.", "AbortError");
  }
}

function normalizeZipError(
  cause: unknown,
  fallbackCode: RandomAccessZipErrorCode,
  fallbackMessage: string,
): Error {
  if (
    cause instanceof RandomAccessZipError ||
    (cause instanceof DOMException && cause.name === "AbortError")
  ) {
    return cause;
  }
  const message = cause instanceof Error ? cause.message : "";
  if (/encrypted|password/iu.test(message)) {
    return new RandomAccessZipError(
      "encrypted_archive",
      "Encrypted ZIP entries are not supported.",
      cause,
    );
  }
  if (/overlapping|ambiguous/iu.test(message)) {
    return new RandomAccessZipError(
      "invalid_archive",
      "The ZIP archive contains overlapping or ambiguous entries.",
      cause,
    );
  }
  return new RandomAccessZipError(fallbackCode, fallbackMessage, cause);
}
