import { requireStandardFilePickerTool } from "../../tools/standard-tools/system-file-picker.js";
import { loadWorldAssetReferences } from "./world-storage.js";
import { PIXEL_ROOM_IMAGE_MAX_BYTES, PIXEL_ROOM_MEDIA_MAX_BYTES } from "./runtime-contracts.js";
export { PIXEL_ROOM_IMAGE_MAX_BYTES, PIXEL_ROOM_MEDIA_MAX_BYTES } from "./runtime-contracts.js";

export const PIXEL_ROOM_ASSET_DATABASE_NAME = "yichen.pixel-room.assets";

const DATABASE_VERSION = 1;
const DATA_STORE = "asset_data";
const METADATA_STORE = "asset_metadata";
const PERSON_INDEX = "by_person";
const ASSET_REFERENCE_PATTERN = /^pra_[a-f0-9]{32}$/u;
const FILE_REFERENCE_PATTERN = /^[A-Za-z0-9._:-]{1,128}$/u;

export type PixelRoomAssetKind = "image" | "audio" | "video";
export type PixelRoomAssetReference = string;

export type PixelRoomAssetMetadata = Readonly<{
  assetRef: PixelRoomAssetReference;
  kind: PixelRoomAssetKind;
  mimeType: string;
  displayName: string;
  sizeBytes: number;
  createdAtUnixMs: number;
}>;

export type PixelRoomAsset = PixelRoomAssetMetadata &
  Readonly<{
    bytes: Uint8Array;
  }>;

export type PixelRoomAssetSaveRequest = Readonly<{
  kind: PixelRoomAssetKind;
  displayName: string;
  mimeType?: string;
  bytes: Uint8Array;
}>;

export type PixelRoomAssetFileImportRequest = Readonly<{
  kind: PixelRoomAssetKind;
  fileReference: string;
  displayName: string;
  mimeType?: string;
}>;

export type PixelRoomAssetSelectOptions = Readonly<{
  title?: string;
  signal?: AbortSignal;
}>;

/**
 * Keeps a newly saved asset out of reconciliation until its reference has
 * been committed to the room document. Release is idempotent.
 */
export type PixelRoomAssetAttachmentLease = Readonly<{
  asset: PixelRoomAssetMetadata;
  release: () => void;
}>;

export type PixelRoomAssetReconcileResult = Readonly<{
  missingAssetRefs: ReadonlyArray<PixelRoomAssetReference>;
  removedAssetRefs: ReadonlyArray<PixelRoomAssetReference>;
  retainedAssetRefs: ReadonlyArray<PixelRoomAssetReference>;
}>;

export type PixelRoomAssetStoreErrorCode =
  | "asset_empty"
  | "asset_too_large"
  | "file_read_failed"
  | "indexeddb_unavailable"
  | "invalid_asset_reference"
  | "invalid_file_reference"
  | "invalid_person_scope"
  | "storage_corrupt"
  | "storage_failed"
  | "storage_quota_exceeded"
  | "unsupported_asset_type";

export class PixelRoomAssetStoreError extends Error {
  readonly code: PixelRoomAssetStoreErrorCode;
  readonly cause: unknown;

  constructor(
    code: PixelRoomAssetStoreErrorCode,
    message: string,
    cause?: unknown,
  ) {
    super(message);
    this.name = "PixelRoomAssetStoreError";
    this.code = code;
    this.cause = cause;
  }
}

type StoredAssetMetadata = PixelRoomAssetMetadata &
  Readonly<{
    personId: string;
  }>;

type StoredAssetData = Readonly<{
  personId: string;
  assetRef: PixelRoomAssetReference;
  bytes: ArrayBuffer;
}>;

type AssetFormat = Readonly<{
  canonicalMimeType: string;
  acceptedMimeTypes: ReadonlyArray<string>;
}>;

const ASSET_FORMATS: Readonly<
  Record<PixelRoomAssetKind, Readonly<Record<string, AssetFormat>>>
> = Object.freeze({
  image: Object.freeze({
    gif: format("image/gif"),
    jpeg: format("image/jpeg"),
    jpg: format("image/jpeg"),
    png: format("image/png"),
    webp: format("image/webp"),
  }),
  audio: Object.freeze({
    aac: format("audio/aac"),
    flac: format("audio/flac", "audio/x-flac"),
    m4a: format("audio/mp4", "audio/x-m4a"),
    mp3: format("audio/mpeg", "audio/mp3"),
    oga: format("audio/ogg"),
    ogg: format("audio/ogg"),
    wav: format("audio/wav", "audio/x-wav", "audio/wave"),
  }),
  video: Object.freeze({
    m4v: format("video/mp4", "video/x-m4v"),
    mov: format("video/quicktime"),
    mp4: format("video/mp4"),
    ogv: format("video/ogg"),
    webm: format("video/webm"),
  }),
});

let databaseCache: Readonly<{
  factory: IDBFactory;
  promise: Promise<IDBDatabase>;
}> | null = null;

type PixelRoomAssetRetentionLease = Readonly<{
  release: () => void;
}>;

type PixelRoomAssetReconciliationGuard = Readonly<{
  protects: (assetRef: PixelRoomAssetReference) => boolean;
  release: () => void;
}>;

/** @internal Exported only so the lease/reconciliation race can be tested. */
export class PixelRoomAssetRetentionRegistry {
  readonly #activeReconciliations = new Map<string, Set<Set<string>>>();
  readonly #holders = new Map<string, Map<string, Set<symbol>>>();

  acquire(
    personId: string,
    assetRef: PixelRoomAssetReference,
  ): PixelRoomAssetRetentionLease {
    const token = Symbol(assetRef);
    const personHolders = this.#holders.get(personId) ?? new Map();
    const assetHolders = personHolders.get(assetRef) ?? new Set();
    assetHolders.add(token);
    personHolders.set(assetRef, assetHolders);
    this.#holders.set(personId, personHolders);

    for (const protectedRefs of this.#activeReconciliations.get(personId) ??
      []) {
      protectedRefs.add(assetRef);
    }

    let released = false;
    return {
      release: () => {
        if (released) return;
        released = true;
        const currentPersonHolders = this.#holders.get(personId);
        const currentAssetHolders = currentPersonHolders?.get(assetRef);
        currentAssetHolders?.delete(token);
        if (currentAssetHolders?.size === 0) {
          currentPersonHolders?.delete(assetRef);
        }
        if (currentPersonHolders?.size === 0) {
          this.#holders.delete(personId);
        }
      },
    };
  }

  beginReconciliation(personId: string): PixelRoomAssetReconciliationGuard {
    const protectedRefs = new Set(this.#holders.get(personId)?.keys() ?? []);
    const active = this.#activeReconciliations.get(personId) ?? new Set();
    active.add(protectedRefs);
    this.#activeReconciliations.set(personId, active);

    let released = false;
    return {
      protects: (assetRef) => protectedRefs.has(assetRef),
      release: () => {
        if (released) return;
        released = true;
        const current = this.#activeReconciliations.get(personId);
        current?.delete(protectedRefs);
        if (current?.size === 0) {
          this.#activeReconciliations.delete(personId);
        }
      },
    };
  }
}

const assetRetentionRegistry = new PixelRoomAssetRetentionRegistry();

/**
 * Opens the standard file picker, imports one bounded file, and releases the
 * short-lived picker reference after its bytes have been copied into IndexedDB.
 */
export async function selectPixelRoomAssetForAttachment(
  personId: string,
  kind: PixelRoomAssetKind,
  options: PixelRoomAssetSelectOptions = {},
): Promise<PixelRoomAssetAttachmentLease | null> {
  const scope = validatePersonId(personId);
  validateKind(kind);
  throwIfAborted(options.signal);
  resolveIndexedDbFactory();

  const picker = requireStandardFilePickerTool();
  const selection = await picker.select({
    request_id: createPickerRequestId(),
    mode: "files",
    multiple: false,
    recursive: false,
    title: options.title ?? null,
    filters: [
      {
        name: pickerFilterName(kind),
        extensions: Object.keys(ASSET_FORMATS[kind]).sort(),
      },
    ],
    purpose: `pixel_room.asset.${kind}`,
  });
  if (options.signal?.aborted === true) {
    await releaseFileReferences(selection.items.map((item) => item.item_ref));
    throwIfAborted(options.signal);
  }

  if (selection.status === "cancelled") return null;
  if (
    selection.status !== "selected" ||
    selection.items.length !== 1 ||
    selection.items[0]?.kind !== "file"
  ) {
    await releaseFileReferences(selection.items.map((item) => item.item_ref));
    throw new PixelRoomAssetStoreError(
      "file_read_failed",
      "The file picker did not return exactly one readable file.",
    );
  }

  const selected = selection.items[0];
  return importPixelRoomAssetFromFileReferenceForAttachment(
    scope,
    {
      kind,
      fileReference: selected.item_ref,
      displayName: selected.display_name,
    },
    options.signal === undefined ? {} : { signal: options.signal },
  );
}

/** Reads one picker reference through the registered standard file tool. */
export async function importPixelRoomAssetFromFileReferenceForAttachment(
  personId: string,
  request: PixelRoomAssetFileImportRequest,
  options: Readonly<{ signal?: AbortSignal }> = {},
): Promise<PixelRoomAssetAttachmentLease> {
  if (!FILE_REFERENCE_PATTERN.test(request.fileReference)) {
    throw new PixelRoomAssetStoreError(
      "invalid_file_reference",
      "The selected file reference is invalid or has expired.",
    );
  }
  const picker = requireStandardFilePickerTool();
  try {
    const scope = validatePersonId(personId);
    const descriptor = validateAssetDescriptor(request);
    throwIfAborted(options.signal);
    await openAssetDatabase();
    let bytes: Uint8Array;
    try {
      bytes = await picker.readFile(request.fileReference, {
        maxBytes: assetByteLimit(request.kind),
        ...(options.signal === undefined ? {} : { signal: options.signal }),
      });
    } catch (error) {
      if (isAbortError(error)) throw error;
      if (
        error instanceof Error &&
        error.message.includes("exceeds read limit")
      ) {
        throw new PixelRoomAssetStoreError(
          "asset_too_large",
          assetSizeErrorMessage(request.kind),
          error,
        );
      }
      throw new PixelRoomAssetStoreError(
        "file_read_failed",
        "The selected file could not be read.",
        error,
      );
    }

    throwIfAborted(options.signal);
    const saved = await savePixelRoomAssetForAttachment(scope, {
      kind: request.kind,
      displayName: descriptor.displayName,
      mimeType: descriptor.mimeType,
      bytes,
    });
    if (options.signal?.aborted === true) {
      try {
        await deletePixelRoomAsset(scope, saved.asset.assetRef).catch(
          () => false,
        );
      } finally {
        saved.release();
      }
      throwIfAborted(options.signal);
    }
    return saved;
  } finally {
    await releaseFileReferences([request.fileReference]);
  }
}

/**
 * Saves already-owned bytes without an attachment lease. Use the retained
 * variant when the returned reference will be committed to room JSON.
 */
export async function savePixelRoomAsset(
  personId: string,
  request: PixelRoomAssetSaveRequest,
): Promise<PixelRoomAssetMetadata> {
  const scope = validatePersonId(personId);
  return persistPixelRoomAsset(scope, request, createAssetReference());
}

/** Saves bytes while leasing the new reference for an imminent document commit. */
export async function savePixelRoomAssetForAttachment(
  personId: string,
  request: PixelRoomAssetSaveRequest,
): Promise<PixelRoomAssetAttachmentLease> {
  const scope = validatePersonId(personId);
  const assetRef = createAssetReference();
  const retention = assetRetentionRegistry.acquire(scope, assetRef);
  try {
    const asset = await persistPixelRoomAsset(scope, request, assetRef);
    return Object.freeze({ asset, release: retention.release });
  } catch (error) {
    retention.release();
    throw error;
  }
}

async function persistPixelRoomAsset(
  scope: string,
  request: PixelRoomAssetSaveRequest,
  assetRef: PixelRoomAssetReference,
): Promise<PixelRoomAssetMetadata> {
  const descriptor = validateAssetDescriptor(request);
  if (!(request.bytes instanceof Uint8Array)) {
    throw new PixelRoomAssetStoreError(
      "unsupported_asset_type",
      "Pixel room assets must be provided as Uint8Array bytes.",
    );
  }
  validateAssetSize(request.kind, request.bytes.byteLength);

  const metadata: StoredAssetMetadata = {
    personId: scope,
    assetRef,
    kind: request.kind,
    mimeType: descriptor.mimeType,
    displayName: descriptor.displayName,
    sizeBytes: request.bytes.byteLength,
    createdAtUnixMs: safeNow(),
  };
  const data: StoredAssetData = {
    personId: scope,
    assetRef,
    bytes: Uint8Array.from(request.bytes).buffer,
  };

  const database = await openAssetDatabase();
  try {
    const transaction = database.transaction(
      [DATA_STORE, METADATA_STORE],
      "readwrite",
    );
    const completed = transactionCompleted(transaction);
    transaction.objectStore(DATA_STORE).add(data);
    transaction.objectStore(METADATA_STORE).add(metadata);
    await completed;
  } catch (error) {
    throw storageError("The pixel room asset could not be saved.", error);
  }
  return publicMetadata(metadata);
}

export async function loadPixelRoomAsset(
  personId: string,
  assetRef: PixelRoomAssetReference,
): Promise<PixelRoomAsset | null> {
  const scope = validatePersonId(personId);
  validateAssetReference(assetRef);
  const database = await openAssetDatabase();

  try {
    const transaction = database.transaction(
      [DATA_STORE, METADATA_STORE],
      "readonly",
    );
    const completed = transactionCompleted(transaction);
    const key: IDBValidKey = [scope, assetRef];
    const metadataRequest = transaction.objectStore(METADATA_STORE).get(key);
    const dataRequest = transaction.objectStore(DATA_STORE).get(key);
    const [metadataValue, dataValue] = await Promise.all([
      requestResult<unknown>(metadataRequest),
      requestResult<unknown>(dataRequest),
    ]);
    await completed;

    if (metadataValue === undefined && dataValue === undefined) return null;
    const metadata = storedMetadata(metadataValue);
    const data = storedData(dataValue);
    if (
      metadata === null ||
      data === null ||
      metadata.personId !== scope ||
      data.personId !== scope ||
      metadata.assetRef !== assetRef ||
      data.assetRef !== assetRef ||
      data.bytes.byteLength !== metadata.sizeBytes
    ) {
      throw corruptStorageError();
    }
    return {
      ...publicMetadata(metadata),
      bytes: new Uint8Array(data.bytes.slice(0)),
    };
  } catch (error) {
    if (error instanceof PixelRoomAssetStoreError) throw error;
    throw storageError("The pixel room asset could not be loaded.", error);
  }
}

export async function deletePixelRoomAsset(
  personId: string,
  assetRef: PixelRoomAssetReference,
): Promise<boolean> {
  const scope = validatePersonId(personId);
  validateAssetReference(assetRef);
  const database = await openAssetDatabase();

  try {
    const transaction = database.transaction(
      [DATA_STORE, METADATA_STORE],
      "readwrite",
    );
    const completed = transactionCompleted(transaction);
    const key: IDBValidKey = [scope, assetRef];
    const existingRequest = transaction.objectStore(METADATA_STORE).getKey(key);
    const existing = await requestResult<IDBValidKey | undefined>(
      existingRequest,
    );
    transaction.objectStore(DATA_STORE).delete(key);
    transaction.objectStore(METADATA_STORE).delete(key);
    await completed;
    return existing !== undefined;
  } catch (error) {
    throw storageError("The pixel room asset could not be deleted.", error);
  }
}

export async function listPixelRoomAssets(
  personId: string,
): Promise<ReadonlyArray<PixelRoomAssetMetadata>> {
  const scope = validatePersonId(personId);
  const database = await openAssetDatabase();
  try {
    const transaction = database.transaction(METADATA_STORE, "readonly");
    const completed = transactionCompleted(transaction);
    const request = transaction
      .objectStore(METADATA_STORE)
      .index(PERSON_INDEX)
      .getAll(scope);
    const values = await requestResult<unknown[]>(request);
    await completed;
    const metadata = values.map((value) => {
      const stored = storedMetadata(value);
      if (stored === null || stored.personId !== scope) {
        throw corruptStorageError();
      }
      return publicMetadata(stored);
    });
    return metadata.sort(
      (left, right) =>
        right.createdAtUnixMs - left.createdAtUnixMs ||
        left.assetRef.localeCompare(right.assetRef),
    );
  } catch (error) {
    if (error instanceof PixelRoomAssetStoreError) throw error;
    throw storageError("The pixel room asset list could not be loaded.", error);
  }
}

/** Deletes assets not referenced by the current person's normalized room. */
export async function reconcilePixelRoomAssets(
  personId: string,
  liveAssetRefs: Iterable<PixelRoomAssetReference>,
): Promise<PixelRoomAssetReconcileResult> {
  const scope = validatePersonId(personId);
  const live = new Set<PixelRoomAssetReference>();
  for (const assetRef of liveAssetRefs) {
    validateAssetReference(assetRef);
    live.add(assetRef);
    if (live.size > 4_096) {
      throw new PixelRoomAssetStoreError(
        "invalid_asset_reference",
        "A pixel room cannot reconcile more than 4096 asset references.",
      );
    }
  }

  const retentionGuard = assetRetentionRegistry.beginReconciliation(scope);
  const deletionWatermarkUnixMs = safeNow();
  try {
    const database = await openAssetDatabase();
    const stored = await readStoredAssetInventory(database, scope);
    const complete = new Set(
      [...stored.metadata]
        .filter(
          ([assetRef, metadata]) =>
            metadata !== null && stored.data.has(assetRef),
        )
        .map(([assetRef]) => assetRef),
    );
    const allStored = new Set([...stored.metadata.keys(), ...stored.data]);
    // Protect both formal-world channels; unreadable or future data forbids deletion.
    const worldAssetRefs = loadWorldAssetReferences(scope);
    if (worldAssetRefs !== null) {
      for (const assetRef of worldAssetRefs) {
        if (isPixelRoomAssetReference(assetRef)) live.add(assetRef);
      }
    }
    const missing = [...live].filter((assetRef) => !complete.has(assetRef));
    const removed = [...allStored].filter((assetRef) => {
      if (worldAssetRefs === null) return false;
      const metadata = stored.metadata.get(assetRef) ?? null;
      const isComplete = metadata !== null && stored.data.has(assetRef);
      if (!isComplete) return true;
      return (
        !live.has(assetRef) &&
        !retentionGuard.protects(assetRef) &&
        metadata.createdAtUnixMs < deletionWatermarkUnixMs
      );
    });
    const retained = [...(worldAssetRefs === null ? complete : live)].filter(
      (assetRef) => complete.has(assetRef),
    );

    if (removed.length > 0) {
      const transaction = database.transaction(
        [DATA_STORE, METADATA_STORE],
        "readwrite",
      );
      const completed = transactionCompleted(transaction);
      for (const assetRef of removed) {
        const key: IDBValidKey = [scope, assetRef];
        transaction.objectStore(DATA_STORE).delete(key);
        transaction.objectStore(METADATA_STORE).delete(key);
      }
      await completed;
    }

    return {
      missingAssetRefs: missing.sort(),
      removedAssetRefs: removed.sort(),
      retainedAssetRefs: retained.sort(),
    };
  } catch (error) {
    if (error instanceof PixelRoomAssetStoreError) throw error;
    throw storageError("Pixel room asset reconciliation failed.", error);
  } finally {
    retentionGuard.release();
  }
}

export function isPixelRoomAssetReference(
  value: unknown,
): value is PixelRoomAssetReference {
  return typeof value === "string" && ASSET_REFERENCE_PATTERN.test(value);
}

export function closePixelRoomAssetDatabase(): void {
  const cached = databaseCache;
  databaseCache = null;
  if (cached === null) return;
  void cached.promise.then(
    (database) => database.close(),
    () => undefined,
  );
}

async function readStoredAssetInventory(
  database: IDBDatabase,
  personId: string,
): Promise<
  Readonly<{
    data: Set<string>;
    metadata: Map<string, StoredAssetMetadata | null>;
  }>
> {
  const transaction = database.transaction(
    [DATA_STORE, METADATA_STORE],
    "readonly",
  );
  const completed = transactionCompleted(transaction);
  const dataRequest = transaction
    .objectStore(DATA_STORE)
    .index(PERSON_INDEX)
    .getAllKeys(personId);
  const metadataIndex = transaction
    .objectStore(METADATA_STORE)
    .index(PERSON_INDEX);
  const metadataKeysRequest = metadataIndex.getAllKeys(personId);
  const metadataValuesRequest = metadataIndex.getAll(personId);
  const [dataKeys, metadataKeys, metadataValues] = await Promise.all([
    requestResult<IDBValidKey[]>(dataRequest),
    requestResult<IDBValidKey[]>(metadataKeysRequest),
    requestResult<unknown[]>(metadataValuesRequest),
  ]);
  await completed;
  return {
    data: referenceSetFromKeys(personId, dataKeys),
    metadata: metadataMapFromRecords(personId, metadataKeys, metadataValues),
  };
}

function metadataMapFromRecords(
  personId: string,
  keys: ReadonlyArray<IDBValidKey>,
  values: ReadonlyArray<unknown>,
): Map<string, StoredAssetMetadata | null> {
  if (keys.length !== values.length) throw corruptStorageError();
  const metadataByReference = new Map<string, StoredAssetMetadata | null>();
  for (let index = 0; index < keys.length; index += 1) {
    const assetRef = assetReferenceFromKey(personId, keys[index]);
    if (metadataByReference.has(assetRef)) throw corruptStorageError();
    const metadata = storedMetadata(values[index]);
    metadataByReference.set(
      assetRef,
      metadata?.personId === personId && metadata.assetRef === assetRef
        ? metadata
        : null,
    );
  }
  return metadataByReference;
}

function referenceSetFromKeys(
  personId: string,
  keys: ReadonlyArray<IDBValidKey>,
): Set<string> {
  const references = new Set<string>();
  for (const key of keys) {
    const assetRef = assetReferenceFromKey(personId, key);
    if (references.has(assetRef)) throw corruptStorageError();
    references.add(assetRef);
  }
  return references;
}

function assetReferenceFromKey(
  personId: string,
  key: IDBValidKey | undefined,
): string {
  if (
    !Array.isArray(key) ||
    key.length !== 2 ||
    key[0] !== personId ||
    !isPixelRoomAssetReference(key[1])
  ) {
    throw corruptStorageError();
  }
  return key[1];
}

function format(
  canonicalMimeType: string,
  ...aliases: ReadonlyArray<string>
): AssetFormat {
  return Object.freeze({
    canonicalMimeType,
    acceptedMimeTypes: Object.freeze([canonicalMimeType, ...aliases]),
  });
}

function pickerFilterName(kind: PixelRoomAssetKind): string {
  switch (kind) {
    case "image":
      return "Images";
    case "audio":
      return "Audio";
    case "video":
      return "Video";
  }
}

function assetByteLimit(kind: PixelRoomAssetKind): number {
  return kind === "image"
    ? PIXEL_ROOM_IMAGE_MAX_BYTES
    : PIXEL_ROOM_MEDIA_MAX_BYTES;
}

function validateAssetSize(kind: PixelRoomAssetKind, size: number): void {
  if (!Number.isSafeInteger(size) || size <= 0) {
    throw new PixelRoomAssetStoreError(
      "asset_empty",
      "Pixel room assets must not be empty.",
    );
  }
  if (size > assetByteLimit(kind)) {
    throw new PixelRoomAssetStoreError(
      "asset_too_large",
      assetSizeErrorMessage(kind),
    );
  }
}

function assetSizeErrorMessage(kind: PixelRoomAssetKind): string {
  return kind === "image"
    ? "Pixel room images may not exceed 16 MiB."
    : "Pixel room audio and video may not exceed 32 MiB.";
}

function validateAssetDescriptor(
  request: Readonly<{
    kind: PixelRoomAssetKind;
    displayName: string;
    mimeType?: string;
  }>,
): Readonly<{ displayName: string; mimeType: string }> {
  validateKind(request.kind);
  const displayName = request.displayName.trim();
  if (
    displayName.length === 0 ||
    Array.from(displayName).length > 256 ||
    hasControlCharacter(displayName) ||
    displayName.includes("/") ||
    displayName.includes("\\")
  ) {
    throw new PixelRoomAssetStoreError(
      "unsupported_asset_type",
      "Asset display names must be bounded file names without path separators.",
    );
  }
  const separator = displayName.lastIndexOf(".");
  const extension =
    separator > 0 && separator < displayName.length - 1
      ? displayName.slice(separator + 1).toLowerCase()
      : "";
  const assetFormat = ASSET_FORMATS[request.kind][extension];
  if (assetFormat === undefined) {
    throw new PixelRoomAssetStoreError(
      "unsupported_asset_type",
      `The .${extension || "unknown"} extension is not supported for ${request.kind} assets.`,
    );
  }

  if (request.mimeType !== undefined) {
    const suppliedMimeType = request.mimeType.trim().toLowerCase();
    if (!assetFormat.acceptedMimeTypes.includes(suppliedMimeType)) {
      throw new PixelRoomAssetStoreError(
        "unsupported_asset_type",
        `The MIME type ${request.mimeType} does not match ${displayName}.`,
      );
    }
  }
  return {
    displayName,
    mimeType: assetFormat.canonicalMimeType,
  };
}

function validateKind(kind: unknown): asserts kind is PixelRoomAssetKind {
  if (kind !== "image" && kind !== "audio" && kind !== "video") {
    throw new PixelRoomAssetStoreError(
      "unsupported_asset_type",
      "Pixel room binary assets must be images, audio, or video.",
    );
  }
}

function validatePersonId(personId: string): string {
  const scope = typeof personId === "string" ? personId.trim() : "";
  if (scope.length === 0 || scope.length > 256 || hasControlCharacter(scope)) {
    throw new PixelRoomAssetStoreError(
      "invalid_person_scope",
      "Pixel room assets require one valid person scope.",
    );
  }
  return scope;
}

function validateAssetReference(assetRef: string): void {
  if (!isPixelRoomAssetReference(assetRef)) {
    throw new PixelRoomAssetStoreError(
      "invalid_asset_reference",
      "The pixel room asset reference is invalid.",
    );
  }
}

function hasControlCharacter(value: string): boolean {
  return Array.from(value).some((character) => {
    const codePoint = character.codePointAt(0) ?? 0;
    return codePoint <= 31 || codePoint === 127;
  });
}

function createAssetReference(): PixelRoomAssetReference {
  const crypto = globalThis.crypto;
  if (crypto === undefined || typeof crypto.getRandomValues !== "function") {
    throw new PixelRoomAssetStoreError(
      "storage_failed",
      "Secure random values are unavailable, so an opaque asset reference cannot be created.",
    );
  }
  const bytes = new Uint8Array(16);
  crypto.getRandomValues(bytes);
  return `pra_${[...bytes]
    .map((value) => value.toString(16).padStart(2, "0"))
    .join("")}`;
}

function createPickerRequestId(): string {
  const suffix = createAssetReference().slice(4);
  return `pixel-room-asset-${suffix}`;
}

function safeNow(): number {
  const value = Date.now();
  return Number.isSafeInteger(value) && value >= 0 ? value : 0;
}

function storedMetadata(value: unknown): StoredAssetMetadata | null {
  if (typeof value !== "object" || value === null) return null;
  const record = value as Partial<StoredAssetMetadata>;
  if (
    typeof record.personId !== "string" ||
    typeof record.assetRef !== "string" ||
    !isPixelRoomAssetReference(record.assetRef) ||
    (record.kind !== "image" &&
      record.kind !== "audio" &&
      record.kind !== "video") ||
    typeof record.mimeType !== "string" ||
    typeof record.displayName !== "string" ||
    typeof record.sizeBytes !== "number" ||
    !Number.isSafeInteger(record.sizeBytes) ||
    record.sizeBytes <= 0 ||
    typeof record.createdAtUnixMs !== "number" ||
    !Number.isSafeInteger(record.createdAtUnixMs) ||
    record.createdAtUnixMs < 0
  ) {
    return null;
  }
  try {
    const descriptor = validateAssetDescriptor({
      kind: record.kind,
      displayName: record.displayName,
      mimeType: record.mimeType,
    });
    validateAssetSize(record.kind, record.sizeBytes);
    return {
      personId: record.personId,
      assetRef: record.assetRef,
      kind: record.kind,
      mimeType: descriptor.mimeType,
      displayName: descriptor.displayName,
      sizeBytes: record.sizeBytes,
      createdAtUnixMs: record.createdAtUnixMs,
    };
  } catch {
    return null;
  }
}

function storedData(value: unknown): StoredAssetData | null {
  if (typeof value !== "object" || value === null) return null;
  const record = value as Partial<StoredAssetData>;
  return typeof record.personId === "string" &&
    typeof record.assetRef === "string" &&
    isPixelRoomAssetReference(record.assetRef) &&
    record.bytes instanceof ArrayBuffer
    ? {
        personId: record.personId,
        assetRef: record.assetRef,
        bytes: record.bytes,
      }
    : null;
}

function publicMetadata(metadata: StoredAssetMetadata): PixelRoomAssetMetadata {
  return {
    assetRef: metadata.assetRef,
    kind: metadata.kind,
    mimeType: metadata.mimeType,
    displayName: metadata.displayName,
    sizeBytes: metadata.sizeBytes,
    createdAtUnixMs: metadata.createdAtUnixMs,
  };
}

function resolveIndexedDbFactory(): IDBFactory {
  let factory: IDBFactory | undefined;
  try {
    factory = globalThis.indexedDB;
  } catch (error) {
    throw new PixelRoomAssetStoreError(
      "indexeddb_unavailable",
      "IndexedDB is blocked, so pixel room binary assets are unavailable.",
      error,
    );
  }
  if (factory === undefined || factory === null) {
    throw new PixelRoomAssetStoreError(
      "indexeddb_unavailable",
      "This environment does not provide IndexedDB, so pixel room binary assets are unavailable.",
    );
  }
  return factory;
}

function openAssetDatabase(): Promise<IDBDatabase> {
  const factory = resolveIndexedDbFactory();
  if (databaseCache?.factory === factory) return databaseCache.promise;

  const promise = new Promise<IDBDatabase>((resolve, reject) => {
    let request: IDBOpenDBRequest;
    try {
      request = factory.open(PIXEL_ROOM_ASSET_DATABASE_NAME, DATABASE_VERSION);
    } catch (error) {
      reject(
        new PixelRoomAssetStoreError(
          "indexeddb_unavailable",
          "The pixel room asset database could not be opened.",
          error,
        ),
      );
      return;
    }

    let settled = false;
    request.onupgradeneeded = () => {
      const database = request.result;
      if (!database.objectStoreNames.contains(DATA_STORE)) {
        const data = database.createObjectStore(DATA_STORE, {
          keyPath: ["personId", "assetRef"],
        });
        data.createIndex(PERSON_INDEX, "personId", { unique: false });
      }
      if (!database.objectStoreNames.contains(METADATA_STORE)) {
        const metadata = database.createObjectStore(METADATA_STORE, {
          keyPath: ["personId", "assetRef"],
        });
        metadata.createIndex(PERSON_INDEX, "personId", { unique: false });
      }
    };
    request.onerror = () => {
      if (settled) return;
      settled = true;
      reject(
        storageError(
          "The pixel room asset database could not be opened.",
          request.error,
        ),
      );
    };
    request.onblocked = () => {
      if (settled) return;
      settled = true;
      reject(
        new PixelRoomAssetStoreError(
          "storage_failed",
          "The pixel room asset database upgrade is blocked by another open window.",
        ),
      );
    };
    request.onsuccess = () => {
      const database = request.result;
      if (settled) {
        database.close();
        return;
      }
      if (
        !database.objectStoreNames.contains(DATA_STORE) ||
        !database.objectStoreNames.contains(METADATA_STORE)
      ) {
        settled = true;
        database.close();
        reject(corruptStorageError());
        return;
      }
      settled = true;
      database.onversionchange = () => {
        database.close();
        if (databaseCache?.factory === factory) databaseCache = null;
      };
      resolve(database);
    };
  });

  databaseCache = { factory, promise };
  void promise.catch(() => {
    if (databaseCache?.promise === promise) databaseCache = null;
  });
  return promise;
}

function transactionCompleted(transaction: IDBTransaction): Promise<void> {
  const promise = new Promise<void>((resolve, reject) => {
    transaction.oncomplete = () => resolve();
    transaction.onerror = () => reject(transaction.error);
    transaction.onabort = () => reject(transaction.error);
  });
  void promise.catch(() => undefined);
  return promise;
}

function requestResult<T>(request: IDBRequest<T>): Promise<T> {
  return new Promise((resolve, reject) => {
    request.onsuccess = () => resolve(request.result);
    request.onerror = () => reject(request.error);
  });
}

async function releaseFileReferences(
  references: ReadonlyArray<string>,
): Promise<void> {
  const valid = references.filter((reference) =>
    FILE_REFERENCE_PATTERN.test(reference),
  );
  const unique = [...new Set(valid)];
  if (unique.length === 0) return;
  try {
    await requireStandardFilePickerTool().releaseReferences(unique);
  } catch {
    // Picker references expire independently; cleanup failure must not discard
    // an asset whose bytes were already copied into the private store.
  }
}

function throwIfAborted(signal: AbortSignal | undefined): void {
  if (signal?.aborted === true) {
    throw new DOMException(
      "The pixel room asset operation was aborted.",
      "AbortError",
    );
  }
}

function isAbortError(error: unknown): boolean {
  return (
    (error instanceof DOMException && error.name === "AbortError") ||
    (error instanceof Error && error.name === "AbortError")
  );
}

function corruptStorageError(): PixelRoomAssetStoreError {
  return new PixelRoomAssetStoreError(
    "storage_corrupt",
    "The pixel room asset database contains an incomplete or invalid record.",
  );
}

function storageError(
  message: string,
  cause: unknown,
): PixelRoomAssetStoreError {
  if (cause instanceof PixelRoomAssetStoreError) return cause;
  const name =
    typeof cause === "object" && cause !== null && "name" in cause
      ? String((cause as { name: unknown }).name)
      : "";
  return new PixelRoomAssetStoreError(
    name === "QuotaExceededError" ? "storage_quota_exceeded" : "storage_failed",
    name === "QuotaExceededError"
      ? "There is not enough local storage space for this pixel room asset."
      : message,
    cause,
  );
}
