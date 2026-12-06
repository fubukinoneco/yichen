import type {
  FileReadChunk,
  LlmToolboxAssetBinding,
  SystemFilePickerEnumerateResult,
  SystemFilePickerReleaseResult,
  SystemFilePickerRenewResult,
  SystemFilePickerRequest,
  SystemFilePickerSelection,
  SystemSaveFileRequest,
  SystemSaveFileResult,
} from "../../../../.tmp/yichen-contracts/index.js";
import type * as Original from "../../../yichen-desktop-ui/src/tools/system-file-picker.js";
import type { ComponentStagedFileProvider, ComponentToolScope } from "./component-tools/dispatcher.js";

const RANGE_BYTES = 1_048_576;
const READ_BYTES = 33_554_432;
const LARGE_BYTES = 500 * 1024 * 1024 - 1;
const SAVE_CHUNK_BYTES = 32_768;
const identifier = (value: string) => /^[A-Za-z0-9._:-]{1,128}$/u.test(value);

export type ComponentLocalSaveBegin = Readonly<{
  save_id: string | null;
  result: SystemSaveFileResult | null;
}>;

// These callbacks are bound once to the captured raw-Wry port. No renderer
// path, source selection, identity, member, session or generic invoke exists.
export type ComponentNativeFilePort = Readonly<{
  select(request: SystemFilePickerRequest): Promise<SystemFilePickerSelection>;
  enumerate(request: Readonly<{ reference: string; recursive: boolean; extensions: readonly string[]; max_items: number }>): Promise<SystemFilePickerEnumerateResult>;
  read(request: Readonly<{ reference: string; offset: number; max_bytes: number }>): Promise<FileReadChunk>;
  prepareAssetReference?(request: Readonly<{ asset_id: string; reference: string }>): Promise<LlmToolboxAssetBinding>;
  saveBegin(request: Readonly<{ suggested_name: string; format: string; mime_type: string; size_bytes: number }>): Promise<ComponentLocalSaveBegin>;
  saveChunk(request: Readonly<{ save_id: string; offset: number; bytes: readonly number[] }>): Promise<void>;
  saveFinish(request: Readonly<{ save_id: string }>): Promise<SystemSaveFileResult>;
  release(request: Readonly<{ references: readonly string[] }>): Promise<SystemFilePickerReleaseResult>;
  renew(request: Readonly<{ references: readonly string[] }>): Promise<SystemFilePickerRenewResult>;
}>;

function error(code: string): Error { return Object.assign(new Error(code), { code }); }
function abort(signal?: AbortSignal): void {
  if (signal?.aborted === true) throw new DOMException("The file operation was aborted.", "AbortError");
}
function batch(references: readonly string[]): void {
  if (!references.length || references.length > 1_000 || new Set(references).size !== references.length
    || references.some(reference => !identifier(reference))) throw error("file_picker.reference_batch_invalid");
}
function responseBatch(actual: readonly string[], requested: readonly string[]): void {
  if (new Set(actual).size !== actual.length || actual.some(reference => !requested.includes(reference)))
    throw error("file_picker.response_binding_invalid");
}
function saveResult(result: SystemSaveFileResult, sizeBytes: number): void {
  const empty = result.display_name === null && result.size_bytes === null;
  const valid = result.status === "saved"
    ? typeof result.display_name === "string" && result.display_name.length > 0
      && !/[\u0000-\u001f/\\]/u.test(result.display_name)
      && result.size_bytes === sizeBytes && result.failure === null
    : result.status === "cancelled" ? empty && result.failure === null
      : result.status === "failed" && empty && ["target_invalid", "write_failed"].includes(result.failure ?? "");
  if (!valid || typeof result.message_key !== "string" || !result.message_key.length)
    throw error("file_picker.response_binding_invalid");
}

export function createComponentNativeFileProvider(
  captured: ComponentToolScope,
  port: ComponentNativeFilePort,
  isCurrent: () => boolean,
): ComponentStagedFileProvider {
  const scope = Object.freeze({ component_id: captured.componentId, instance_id: captured.instanceId });
  const check = (candidate: Original.ComponentFilePickerScope) => {
    if (!isCurrent()) throw error("component.tool_port_retired");
    if (candidate.component_id !== scope.component_id || candidate.instance_id !== scope.instance_id)
      throw error("component.tool_scope_invalid");
  };
  const settle = async <T>(operation: Promise<T>): Promise<T> => {
    const result = await operation;
    check(scope);
    return result;
  };
  const readChunk = async (reference: string, offset: number, length: number, signal?: AbortSignal) => {
    check(scope); abort(signal);
    const chunk = await settle(port.read({ reference, offset, max_bytes: length }));
    abort(signal);
    if (chunk.reference_id !== reference || chunk.offset !== offset || !Array.isArray(chunk.bytes)
      || chunk.bytes.length > length || chunk.bytes.some(byte => !Number.isInteger(byte) || byte < 0 || byte > 255)
      || typeof chunk.end_of_file !== "boolean") throw error("file_picker.response_binding_invalid");
    if (!chunk.end_of_file && chunk.bytes.length === 0) throw error("file_picker.read_no_progress");
    return chunk;
  };

  const provider: ComponentStagedFileProvider = {
    async selectComponentSystemFiles(request, candidate) {
      check(candidate);
      if (request.mode !== "files" && request.mode !== "directories") throw error("file_picker.request_invalid");
      const selection = await settle(port.select(request));
      if (selection.request_id !== request.request_id || selection.items.length > (request.multiple ? 64 : 1)
        || new Set(selection.items.map(item => item.item_ref)).size !== selection.items.length
        || selection.items.some(item => !identifier(item.item_ref) || !item.display_name.length
          || item.kind !== (request.mode === "files" ? "file" : "directory"))
        || (selection.status === "cancelled" && (selection.items.length !== 0 || selection.selection_id !== null || selection.expires_at_unix_ms !== null))
        || (selection.status === "selected" && (!selection.items.length || !selection.selection_id
          || !identifier(selection.selection_id) || !Number.isSafeInteger(selection.expires_at_unix_ms)
          || (selection.expires_at_unix_ms ?? 0) <= 0))
        || !["selected", "cancelled"].includes(selection.status)) throw error("file_picker.response_binding_invalid");
      return selection;
    },
    async enumerateComponentSystemDirectory(reference, candidate, options) {
      check(candidate); abort(options.signal);
      const maxItems = options.maxItems ?? 1_000;
      const extensions = options.extensions.map(value => value.toLowerCase());
      if (!identifier(reference) || !Number.isSafeInteger(maxItems) || maxItems < 1 || maxItems > 1_000
        || !extensions.length || extensions.length > 32 || extensions.some((extension, index) =>
          !/^[a-z0-9]{1,24}$/u.test(extension) || (index > 0 && extensions[index - 1]! >= extension)))
        throw error("file_picker.enumeration_invalid");
      const result = await settle(port.enumerate({ reference, recursive: options.recursive, extensions, max_items: maxItems }));
      abort(options.signal);
      if (result.directory_ref !== reference || result.items.length > maxItems
        || result.items.some(item => item.kind !== "file" || !identifier(item.item_ref) || !item.display_name.length
          || !Number.isSafeInteger(item.size_bytes) || item.size_bytes < 0 || item.relative_display_path.includes("\\")
          || item.relative_display_path.split("/").some(part => !part.length || part === "." || part === "..")))
        throw error("file_picker.response_binding_invalid");
      return result;
    },
    async readComponentSystemFile(reference, candidate, options = {}) {
      check(candidate);
      const maxBytes = options.maxBytes ?? READ_BYTES;
      if (!identifier(reference) || !Number.isSafeInteger(maxBytes) || maxBytes < 1 || maxBytes > READ_BYTES)
        throw error("file_picker.read_invalid");
      const parts: Uint8Array[] = [];
      let offset = 0;
      while (true) {
        const remaining = maxBytes - offset;
        if (remaining <= 0) throw error("file_picker.read_limit_exceeded");
        const chunk = await readChunk(reference, offset, Math.min(RANGE_BYTES, remaining), options.signal);
        const bytes = Uint8Array.from(chunk.bytes);
        parts.push(bytes); offset += bytes.length;
        if (chunk.end_of_file) {
          const result = new Uint8Array(offset);
          let start = 0;
          for (const part of parts) { result.set(part, start); start += part.length; }
          return result;
        }
      }
    },
    createComponentSystemFileByteSource(reference, sizeBytes, candidate, options = {}) {
      check(candidate);
      const maxBytes = options.maxBytes ?? READ_BYTES;
      if (!identifier(reference) || !Number.isSafeInteger(sizeBytes) || sizeBytes < 1
        || !Number.isSafeInteger(maxBytes) || maxBytes < 1 || maxBytes > LARGE_BYTES || sizeBytes > maxBytes)
        throw error("file_picker.byte_source_invalid");
      return Object.freeze<Original.SystemFileByteSource>({
        sizeBytes, maxRangeBytes: RANGE_BYTES,
        async readRange(offset, length, rangeOptions = {}) {
          check(scope); abort(rangeOptions.signal);
          if (!Number.isSafeInteger(offset) || offset < 0 || offset > sizeBytes || !Number.isSafeInteger(length)
            || length < 1 || length > RANGE_BYTES) throw error("file_picker.byte_range_invalid");
          const expected = Math.min(length, sizeBytes - offset);
          const result = new Uint8Array(expected);
          let written = 0;
          while (written < expected) {
            const chunk = await readChunk(reference, offset + written, expected - written, rangeOptions.signal);
            if (!chunk.bytes.length) throw error("file_picker.read_no_progress");
            result.set(chunk.bytes, written); written += chunk.bytes.length;
            if (chunk.end_of_file !== (offset + written === sizeBytes))
              throw error("file_picker.selected_file_changed");
          }
          return result;
        },
      });
    },
    async saveComponentSystemFile(request: SystemSaveFileRequest, candidate) {
      check(candidate);
      if (request.bytes.length > READ_BYTES
        || request.bytes.some(byte => !Number.isInteger(byte) || byte < 0 || byte > 255))
        throw error("file_picker.save_invalid");
      const begin = await settle(port.saveBegin({ suggested_name: request.suggested_name, format: request.format,
        mime_type: request.mime_type, size_bytes: request.bytes.length }));
      if (begin.result !== null) {
        if (begin.save_id !== null || begin.result.status === "saved") throw error("file_picker.response_binding_invalid");
        saveResult(begin.result, request.bytes.length);
        return begin.result;
      }
      if (begin.save_id === null || !identifier(begin.save_id)) throw error("file_picker.response_binding_invalid");
      for (let offset = 0; offset < request.bytes.length; offset += SAVE_CHUNK_BYTES) {
        check(scope);
        await settle(port.saveChunk({ save_id: begin.save_id, offset, bytes: request.bytes.slice(offset, offset + SAVE_CHUNK_BYTES) }));
      }
      const result = await port.saveFinish({ save_id: begin.save_id });
      try { check(scope); saveResult(result, request.bytes.length); }
      catch { throw error("file_picker.effect_uncertain"); }
      return result;
    },
    async releaseComponentSystemFileReferences(references, candidate) {
      check(candidate); batch(references);
      const result = await settle(port.release({ references: [...references] }));
      responseBatch(result.released_item_refs, references);
      return result;
    },
    async renewComponentSystemFileReferences(references, candidate) {
      check(candidate); batch(references);
      const result = await settle(port.renew({ references: [...references] }));
      responseBatch(result.renewed_item_refs, references);
      if (!Number.isSafeInteger(result.expires_at_unix_ms) || result.expires_at_unix_ms <= 0)
        throw error("file_picker.response_binding_invalid");
      return result;
    },
  };
  if (port.prepareAssetReference !== undefined) {
    const prepare = port.prepareAssetReference;
    provider.prepareComponentSystemFileAssetReference = async (assetId, reference, candidate) => {
      check(candidate);
      if (!identifier(assetId) || !identifier(reference)) throw error("file_picker.asset_reference_invalid");
      const binding = await prepare({ asset_id: assetId, reference });
      try {
        check(scope);
        if (binding.asset_id !== assetId || !identifier(binding.handle.handle_id) || binding.handle.size_bytes < 1
          || !Number.isSafeInteger(binding.handle.size_bytes)
          || !["file", "image", "audio", "video"].includes(binding.handle.kind)
          || !Number.isSafeInteger(binding.handle.expires_at_unix_ms) || binding.handle.expires_at_unix_ms <= 0
          || !/^[a-f0-9]{64}$/u.test(binding.handle.sha256)) throw error("file_picker.response_binding_invalid");
      } catch { throw error("remote.mutation_effect_uncertain"); }
      return binding;
    };
  }
  return Object.freeze(provider);
}
