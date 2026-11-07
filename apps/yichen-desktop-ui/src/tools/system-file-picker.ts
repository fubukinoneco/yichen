import type {
  FileReadChunk,
  LlmToolboxAssetBinding,
  SystemFilePickerComponentScope,
  SystemFilePickerEnumerateRequest,
  SystemFilePickerEnumerateResult,
  SystemFilePickerReadRequest,
  SystemFilePickerRegisterRequest,
  SystemFilePickerReleaseRequest,
  SystemFilePickerReleaseResult,
  SystemFilePickerRenewRequest,
  SystemFilePickerRenewResult,
  SystemFilePickerRequest,
  SystemFilePickerSelection,
  SystemSaveFileCommandRequest,
  SystemSaveFileRequest,
  SystemSaveFileResult,
  SystemResourceSaveResult,
} from "../../../../.tmp/yichen-contracts/index.js";
import { invokeDesktopCommand } from "../platform/ipc-client.js";
import { openSystemDialog } from "../platform/system-file-picker-runtime.js";

const REGISTER_COMMAND = "system_file_picker.register";
const SAVE_FILE_COMMAND = "system_file_picker.save_file";
const READ_COMMAND = "system_file_picker.read";
const ENUMERATE_COMMAND = "system_file_picker.enumerate";
const RELEASE_COMMAND = "system_file_picker.release";
const RENEW_COMMAND = "system_file_picker.renew";
const PREPARE_ASSET_REFERENCE_COMMAND =
  "component.file_picker.prepare_asset_reference";
const READ_CHUNK_BYTES = 1_048_576;
export const SYSTEM_FILE_PICKER_READ_MAX_BYTES = 33_554_432;
export const SYSTEM_FILE_PICKER_LARGE_SOURCE_MAX_BYTES = 500 * 1024 * 1024 - 1;
export const SYSTEM_FILE_BYTE_SOURCE_MAX_RANGE_BYTES = READ_CHUNK_BYTES;

export type SystemDialogOptions = {
  directory: boolean;
  multiple: boolean;
  recursive: boolean;
  title?: string;
  filters?: Array<{ name: string; extensions: string[] }>;
};

export type SystemDialogOpenPort = (
  options: SystemDialogOptions,
) => Promise<string | string[] | null>;

export type SystemFilePickerRegisterPort = (
  request: SystemFilePickerRegisterRequest,
) => Promise<SystemFilePickerSelection>;

export type SystemFileReadPort = (
  request: SystemFilePickerReadRequest,
) => Promise<FileReadChunk>;

export type SystemFileByteSource = Readonly<{
  sizeBytes: number;
  maxRangeBytes: number;
  readRange(
    offset: number,
    length: number,
    options?: Readonly<{ signal?: AbortSignal }>,
  ): Promise<Uint8Array>;
}>;

export type ComponentFilePickerScope = SystemFilePickerComponentScope;

export function prepareComponentSystemFileAssetReference(
  assetId: string,
  itemRef: string,
  componentScope: ComponentFilePickerScope,
): Promise<LlmToolboxAssetBinding> {
  if (!isValidReferenceId(assetId) || !isValidReferenceId(itemRef)) {
    throw new Error("invalid Workbench asset reference request");
  }
  return invokeDesktopCommand<
    Readonly<{
      contract_version: number;
      component_id: string;
      instance_id: string;
      asset_id: string;
      item_ref: string;
    }>,
    LlmToolboxAssetBinding
  >(
    "component_file_picker_prepare_asset_reference",
    PREPARE_ASSET_REFERENCE_COMMAND,
    {
      contract_version: 1,
      component_id: componentScope.component_id,
      instance_id: componentScope.instance_id,
      asset_id: assetId,
      item_ref: itemRef,
    },
  );
}

let activeSystemDialog: Promise<unknown> | null = null;

function withSystemDialogSingleFlight<T>(open: () => Promise<T>): Promise<T> {
  if (activeSystemDialog !== null) {
    return Promise.reject(
      new Error("system_file_picker.busy: another system dialog is open"),
    );
  }
  const operation = Promise.resolve()
    .then(open)
    .finally(() => {
      activeSystemDialog = null;
    });
  activeSystemDialog = operation;
  return operation;
}

export async function selectSystemFiles(
  request: SystemFilePickerRequest,
  dialogOpen: SystemDialogOpenPort = openSystemDialog,
  register: SystemFilePickerRegisterPort = registerSelection,
): Promise<SystemFilePickerSelection> {
  return selectSystemFilesWithScope(request, null, dialogOpen, register);
}

export function selectComponentSystemFiles(
  request: SystemFilePickerRequest,
  componentScope: ComponentFilePickerScope,
): Promise<SystemFilePickerSelection> {
  return selectSystemFilesWithScope(
    request,
    componentScope,
    openSystemDialog,
    registerSelection,
  );
}

async function selectSystemFilesWithScope(
  request: SystemFilePickerRequest,
  componentScope: ComponentFilePickerScope | null,
  dialogOpen: SystemDialogOpenPort,
  register: SystemFilePickerRegisterPort,
): Promise<SystemFilePickerSelection> {
  validateRequest(request);
  const options: SystemDialogOptions = {
    directory: request.mode === "directories",
    multiple: request.multiple,
    recursive: request.mode === "directories" ? request.recursive : false,
  };
  if (request.title !== null) options.title = request.title;
  if (request.mode === "files" && request.filters.length > 0) {
    options.filters = request.filters.map((filter) => ({
      name: filter.name,
      extensions: [...filter.extensions],
    }));
  }
  const selected = await withSystemDialogSingleFlight(() =>
    dialogOpen(options),
  );
  if (selected === null) {
    return {
      request_id: request.request_id,
      status: "cancelled",
      selection_id: null,
      items: [],
      expires_at_unix_ms: null,
    };
  }
  const selectedPaths = Array.isArray(selected) ? selected : [selected];
  return register({
    component_scope: componentScope,
    request,
    selected_paths: selectedPaths,
  });
}

export async function registerDroppedSystemFiles(
  request: SystemFilePickerRequest,
  selectedPaths: ReadonlyArray<string>,
  register: SystemFilePickerRegisterPort = registerSelection,
): Promise<SystemFilePickerSelection> {
  validateRequest(request);
  if (
    request.mode !== "files" ||
    selectedPaths.length === 0 ||
    selectedPaths.length > 64 ||
    selectedPaths.some((path) => path.trim().length === 0)
  ) {
    throw new Error("invalid dropped system file selection");
  }
  return register({
    component_scope: null,
    request,
    selected_paths: [...selectedPaths],
  });
}

export function saveSystemFile(
  request: SystemSaveFileRequest,
): Promise<SystemSaveFileResult> {
  return saveSystemFileWithScope(request, null);
}

export function saveComponentSystemFile(
  request: SystemSaveFileRequest,
  componentScope: ComponentFilePickerScope,
): Promise<SystemSaveFileResult> {
  return saveSystemFileWithScope(request, componentScope);
}

export function saveSystemResourceFile(
  request: SystemSaveFileRequest,
): Promise<SystemResourceSaveResult> {
  return saveComponentSystemResourceFile(request, null);
}

export function saveComponentSystemResourceFile(
  request: SystemSaveFileRequest,
  componentScope: ComponentFilePickerScope | null,
): Promise<SystemResourceSaveResult> {
  return invokeDesktopCommand<SystemSaveFileCommandRequest, SystemResourceSaveResult>(
    "system_file_picker_save_resource_file", "system_file_picker.save_resource_file", {
      component_scope: componentScope, file: request,
    },
  );
}

function saveSystemFileWithScope(
  request: SystemSaveFileRequest,
  componentScope: ComponentFilePickerScope | null,
): Promise<SystemSaveFileResult> {
  return invokeDesktopCommand<
    SystemSaveFileCommandRequest,
    SystemSaveFileResult
  >("system_file_picker_save_file", SAVE_FILE_COMMAND, {
    component_scope: componentScope,
    file: request,
  });
}

export async function readSystemFile(
  referenceId: string,
  options: Readonly<{
    maxBytes?: number;
    signal?: AbortSignal;
  }> = {},
  readChunk: SystemFileReadPort = readSelectionChunk,
): Promise<Uint8Array> {
  return readSystemFileWithScope(referenceId, options, readChunk, null);
}

export function createSystemFileByteSource(
  referenceId: string,
  sizeBytes: number,
  options: Readonly<{ maxBytes?: number }> = {},
  readChunk: SystemFileReadPort = readSelectionChunk,
): SystemFileByteSource {
  return createSystemFileByteSourceWithScope(
    referenceId,
    sizeBytes,
    options,
    readChunk,
    null,
  );
}

export function readComponentSystemFile(
  referenceId: string,
  componentScope: ComponentFilePickerScope,
  options: Readonly<{
    maxBytes?: number;
    signal?: AbortSignal;
  }> = {},
): Promise<Uint8Array> {
  return readSystemFileWithScope(
    referenceId,
    options,
    readSelectionChunk,
    componentScope,
  );
}

export function createComponentSystemFileByteSource(
  referenceId: string,
  sizeBytes: number,
  componentScope: ComponentFilePickerScope,
  options: Readonly<{ maxBytes?: number }> = {},
): SystemFileByteSource {
  return createSystemFileByteSourceWithScope(
    referenceId,
    sizeBytes,
    options,
    readSelectionChunk,
    componentScope,
  );
}

function createSystemFileByteSourceWithScope(
  referenceId: string,
  sizeBytes: number,
  options: Readonly<{ maxBytes?: number }>,
  readChunk: SystemFileReadPort,
  componentScope: ComponentFilePickerScope | null,
): SystemFileByteSource {
  const maxBytes = options.maxBytes ?? SYSTEM_FILE_PICKER_READ_MAX_BYTES;
  if (
    !isValidReferenceId(referenceId) ||
    !Number.isSafeInteger(sizeBytes) ||
    sizeBytes < 1 ||
    !Number.isSafeInteger(maxBytes) ||
    maxBytes < 1 ||
    maxBytes > SYSTEM_FILE_PICKER_LARGE_SOURCE_MAX_BYTES ||
    sizeBytes > maxBytes
  ) {
    throw new Error("invalid system file byte source request");
  }
  return Object.freeze({
    sizeBytes,
    maxRangeBytes: SYSTEM_FILE_BYTE_SOURCE_MAX_RANGE_BYTES,
    readRange: async (
      offset: number,
      length: number,
      rangeOptions: Readonly<{ signal?: AbortSignal }> = {},
    ): Promise<Uint8Array> => {
      if (
        !Number.isSafeInteger(offset) ||
        offset < 0 ||
        offset > sizeBytes ||
        !Number.isSafeInteger(length) ||
        length < 1 ||
        length > SYSTEM_FILE_BYTE_SOURCE_MAX_RANGE_BYTES
      ) {
        throw new Error("invalid system file byte range request");
      }
      throwReadIfAborted(rangeOptions.signal);
      if (offset === sizeBytes) return new Uint8Array(0);
      const expectedLength = Math.min(length, sizeBytes - offset);
      const range = new Uint8Array(expectedLength);
      let written = 0;
      while (written < expectedLength) {
        const chunkOffset = offset + written;
        const chunk = await readChunk({
          component_scope: componentScope,
          read: {
            reference_id: referenceId,
            offset: chunkOffset,
            max_bytes: expectedLength - written,
          },
        });
        throwReadIfAborted(rangeOptions.signal);
        if (
          chunk.reference_id !== referenceId ||
          chunk.offset !== chunkOffset
        ) {
          throw new Error("system file byte range response mismatch");
        }
        const bytes = Uint8Array.from(chunk.bytes);
        if (
          bytes.byteLength === 0 ||
          bytes.byteLength > expectedLength - written
        ) {
          throw new Error("system file byte range made invalid progress");
        }
        range.set(bytes, written);
        written += bytes.byteLength;
        const nextOffset = offset + written;
        if (
          chunk.end_of_file !== (nextOffset === sizeBytes) &&
          (chunk.end_of_file || nextOffset === sizeBytes)
        ) {
          throw new Error("selected file changed while it was being read");
        }
      }
      return range;
    },
  });
}

async function readSystemFileWithScope(
  referenceId: string,
  options: Readonly<{ maxBytes?: number; signal?: AbortSignal }>,
  readChunk: SystemFileReadPort,
  componentScope: ComponentFilePickerScope | null,
): Promise<Uint8Array> {
  const maxBytes = options.maxBytes ?? SYSTEM_FILE_PICKER_READ_MAX_BYTES;
  if (
    !isValidReferenceId(referenceId) ||
    !Number.isSafeInteger(maxBytes) ||
    maxBytes < 1 ||
    maxBytes > SYSTEM_FILE_PICKER_READ_MAX_BYTES
  ) {
    throw new Error("invalid system file read request");
  }
  const chunks: Uint8Array[] = [];
  let offset = 0;
  while (true) {
    if (options.signal?.aborted === true) {
      throw new DOMException("The file read was aborted.", "AbortError");
    }
    const remaining = maxBytes - offset;
    if (remaining <= 0) throw new Error("selected file exceeds read limit");
    const chunk = await readChunk({
      component_scope: componentScope,
      read: {
        reference_id: referenceId,
        offset,
        max_bytes: Math.min(READ_CHUNK_BYTES, remaining),
      },
    });
    if (chunk.reference_id !== referenceId || chunk.offset !== offset) {
      throw new Error("system file read response mismatch");
    }
    const bytes = Uint8Array.from(chunk.bytes);
    chunks.push(bytes);
    offset += bytes.byteLength;
    if (chunk.end_of_file) return joinChunks(chunks, offset);
    if (bytes.byteLength === 0)
      throw new Error("system file read made no progress");
  }
}

export async function enumerateSystemDirectory(
  referenceId: string,
  options: Readonly<{
    recursive: boolean;
    extensions: ReadonlyArray<string>;
    maxItems?: number;
    signal?: AbortSignal;
  }>,
): Promise<SystemFilePickerEnumerateResult> {
  return enumerateSystemDirectoryWithScope(referenceId, options, null);
}

export function enumerateComponentSystemDirectory(
  referenceId: string,
  componentScope: ComponentFilePickerScope,
  options: Readonly<{
    recursive: boolean;
    extensions: ReadonlyArray<string>;
    maxItems?: number;
    signal?: AbortSignal;
  }>,
): Promise<SystemFilePickerEnumerateResult> {
  return enumerateSystemDirectoryWithScope(
    referenceId,
    options,
    componentScope,
  );
}

async function enumerateSystemDirectoryWithScope(
  referenceId: string,
  options: Readonly<{
    recursive: boolean;
    extensions: ReadonlyArray<string>;
    maxItems?: number;
    signal?: AbortSignal;
  }>,
  componentScope: ComponentFilePickerScope | null,
): Promise<SystemFilePickerEnumerateResult> {
  const maxItems = options.maxItems ?? 1_000;
  const extensions = [...options.extensions].map((value) =>
    value.toLowerCase(),
  );
  if (
    !/^[A-Za-z0-9._:-]{1,128}$/.test(referenceId) ||
    !Number.isSafeInteger(maxItems) ||
    maxItems < 1 ||
    maxItems > 1_000 ||
    extensions.length === 0 ||
    extensions.length > 32 ||
    extensions.some((value) => !/^[a-z0-9]{1,24}$/.test(value)) ||
    extensions.some(
      (value, index) => index > 0 && (extensions[index - 1] ?? "") >= value,
    )
  ) {
    throw new Error("invalid system directory enumeration request");
  }
  throwIfAborted(options.signal);
  const result = await invokeDesktopCommand<
    SystemFilePickerEnumerateRequest,
    SystemFilePickerEnumerateResult
  >("system_file_picker_enumerate", ENUMERATE_COMMAND, {
    component_scope: componentScope,
    directory_ref: referenceId,
    recursive: options.recursive,
    extensions,
    max_items: maxItems,
  });
  throwIfAborted(options.signal);
  if (
    result.directory_ref !== referenceId ||
    result.items.length > maxItems ||
    result.items.some(
      (item) =>
        item.kind !== "file" ||
        !/^[A-Za-z0-9._:-]{1,128}$/.test(item.item_ref) ||
        item.display_name.length === 0 ||
        item.relative_display_path.length === 0 ||
        item.relative_display_path.includes("\\") ||
        item.relative_display_path
          .split("/")
          .some(
            (component) =>
              component.length === 0 || component === "." || component === "..",
          ),
    )
  ) {
    throw new Error("system directory enumeration response mismatch");
  }
  return result;
}

export function releaseSystemFileReferences(
  itemRefs: ReadonlyArray<string>,
): Promise<SystemFilePickerReleaseResult> {
  return releaseSystemFileReferencesWithScope(itemRefs, null);
}

export function releaseComponentSystemFileReferences(
  itemRefs: ReadonlyArray<string>,
  componentScope: ComponentFilePickerScope,
): Promise<SystemFilePickerReleaseResult> {
  return releaseSystemFileReferencesWithScope(itemRefs, componentScope);
}

function releaseSystemFileReferencesWithScope(
  itemRefs: ReadonlyArray<string>,
  componentScope: ComponentFilePickerScope | null,
): Promise<SystemFilePickerReleaseResult> {
  validateReferenceBatch(itemRefs);
  const request: SystemFilePickerReleaseRequest = {
    component_scope: componentScope,
    item_refs: [...itemRefs],
  };
  return invokeDesktopCommand<
    SystemFilePickerReleaseRequest,
    SystemFilePickerReleaseResult
  >("system_file_picker_release", RELEASE_COMMAND, request);
}

export function renewSystemFileReferences(
  itemRefs: ReadonlyArray<string>,
): Promise<SystemFilePickerRenewResult> {
  return renewSystemFileReferencesWithScope(itemRefs, null);
}

export function renewComponentSystemFileReferences(
  itemRefs: ReadonlyArray<string>,
  componentScope: ComponentFilePickerScope,
): Promise<SystemFilePickerRenewResult> {
  return renewSystemFileReferencesWithScope(itemRefs, componentScope);
}

function renewSystemFileReferencesWithScope(
  itemRefs: ReadonlyArray<string>,
  componentScope: ComponentFilePickerScope | null,
): Promise<SystemFilePickerRenewResult> {
  validateReferenceBatch(itemRefs);
  const request: SystemFilePickerRenewRequest = {
    component_scope: componentScope,
    item_refs: [...itemRefs],
  };
  return invokeDesktopCommand<
    SystemFilePickerRenewRequest,
    SystemFilePickerRenewResult
  >("system_file_picker_renew", RENEW_COMMAND, request);
}

function validateReferenceBatch(itemRefs: ReadonlyArray<string>): void {
  if (
    itemRefs.length === 0 ||
    itemRefs.length > 1_000 ||
    new Set(itemRefs).size !== itemRefs.length ||
    itemRefs.some((itemRef) => !/^[A-Za-z0-9._:-]{1,128}$/.test(itemRef))
  ) {
    throw new Error("invalid system file reference batch");
  }
}

function throwIfAborted(signal: AbortSignal | undefined): void {
  if (signal?.aborted === true) {
    throw new DOMException(
      "The directory enumeration was aborted.",
      "AbortError",
    );
  }
}

function throwReadIfAborted(signal: AbortSignal | undefined): void {
  if (signal?.aborted === true) {
    throw new DOMException("The file read was aborted.", "AbortError");
  }
}

function isValidReferenceId(referenceId: string): boolean {
  return /^[A-Za-z0-9._:-]{1,128}$/.test(referenceId);
}

function readSelectionChunk(
  payload: SystemFilePickerReadRequest,
): Promise<FileReadChunk> {
  return invokeDesktopCommand<SystemFilePickerReadRequest, FileReadChunk>(
    "system_file_picker_read",
    READ_COMMAND,
    payload,
  );
}

function joinChunks(
  chunks: ReadonlyArray<Uint8Array>,
  size: number,
): Uint8Array {
  const value = new Uint8Array(size);
  let offset = 0;
  for (const chunk of chunks) {
    value.set(chunk, offset);
    offset += chunk.byteLength;
  }
  return value;
}

function registerSelection(
  payload: SystemFilePickerRegisterRequest,
): Promise<SystemFilePickerSelection> {
  return invokeDesktopCommand<
    SystemFilePickerRegisterRequest,
    SystemFilePickerSelection
  >("system_file_picker_register", REGISTER_COMMAND, payload);
}

function validateRequest(request: SystemFilePickerRequest): void {
  if (
    request.request_id.length === 0 ||
    /\s/.test(request.request_id) ||
    !/^[a-z0-9_]+(?:\.[a-z0-9_]+)+$/.test(request.purpose) ||
    request.filters.length > 16 ||
    (request.mode === "directories" && request.filters.length > 0) ||
    (request.mode === "files" && request.recursive)
  ) {
    throw new Error("invalid system file picker request");
  }
  for (const filter of request.filters) {
    if (
      filter.name.trim().length === 0 ||
      filter.extensions.length === 0 ||
      filter.extensions.length > 32 ||
      new Set(filter.extensions).size !== filter.extensions.length ||
      [...filter.extensions]
        .sort()
        .some((extension, index) => extension !== filter.extensions[index]) ||
      filter.extensions.some(
        (extension) => !/^[A-Za-z0-9]{1,24}$/.test(extension),
      )
    ) {
      throw new Error("invalid system file picker filter");
    }
  }
}
