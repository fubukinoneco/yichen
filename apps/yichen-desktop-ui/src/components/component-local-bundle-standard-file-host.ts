import type { SystemFilePickerRequest, SystemSaveFileRequest, SystemSaveFileResult } from "../../../../.tmp/yichen-contracts/index.js";
import type { ComponentStandardFilePickerTool } from "./component-standard-tools/system-file-picker.js";

const MAX_FILE_BYTES = 33_554_432;
const CHUNK_BYTES = 32_768;
const methods = new Set(["fileSelect", "fileEnumerate", "fileRead", "filePrepareAsset", "fileRelease", "fileRenew",
  "fileSaveBegin", "fileSaveChunk", "fileSaveFinish"]);
const fail = (code = "component.port_request_invalid") => Object.assign(new Error(code), { code });
const natural = (value: unknown): value is number => Number.isSafeInteger(value) && (value as number) >= 0;
const ref = (value: unknown): value is string => typeof value === "string" && /^[A-Za-z0-9._:-]{1,128}$/u.test(value);
function exact(value: unknown, keys: readonly string[]): asserts value is Record<string, unknown> {
  if (!value || typeof value !== "object" || Array.isArray(value) || Object.keys(value).length !== keys.length
    || keys.some(key => !Object.hasOwn(value, key))) throw fail();
}
type Save = { metadata: Omit<SystemSaveFileRequest, "bytes">; bytes: Uint8Array; size: number; offset: number;
  commit?: Promise<SystemSaveFileResult>; settled?: boolean };

/** Finite raw-realm file adapter. Native references and the original saver own all I/O. */
export function createLocalComponentStandardFileHost(ports: Readonly<{
  file: () => ComponentStandardFilePickerTool; isCurrent: () => boolean;
}>) {
  const references = new Map<string, { kind: "file" | "directory"; size: number | null; expiresAt: number | null }>();
  const saves = new Map<string, Save>();
  let retired = false;
  const current = () => { if (retired || !ports.isCurrent()) throw fail("component.port_retired"); };
  const settle = async <T>(operation: Promise<T>) => { const result = await operation; current(); return result; };
  const known = (value: unknown) => {
    if (!ref(value) || !references.has(value)) throw fail("file_picker.reference_scope_mismatch");
    return references.get(value)!;
  };
  const capture = (items: readonly { item_ref: string; kind: "file" | "directory"; size_bytes?: number | null }[], expiresAt: number | null = null) => {
    if (references.size + items.filter(item => !references.has(item.item_ref)).length > 4096)
      throw fail("component.local_bundle.file_reference_capacity");
    for (const item of items) references.set(item.item_ref, { kind: item.kind, size: item.size_bytes ?? null, expiresAt });
  };
  return Object.freeze({
    handles: (method: string) => methods.has(method),
    createReaderByteSource: (reference: string, sizeBytes: number, maxRangeBytes: number, maxBytes: number, renewBeforeRead: boolean) => {
      current();
      const held = known(reference);
      if (held.kind !== "file" || held.size !== sizeBytes || !natural(maxRangeBytes) || maxRangeBytes < 1
        || maxRangeBytes > 1_048_576 || !natural(maxBytes) || maxBytes < 1 || maxBytes >= 500 * 1024 * 1024
        || sizeBytes > maxBytes || typeof renewBeforeRead !== "boolean") throw fail("file_picker.byte_source_invalid");
      const source = ports.file().createByteSource(reference, sizeBytes, { maxBytes });
      let closed = false, renewFirst = renewBeforeRead;
      let renewal: Promise<void> | undefined;
      return Object.freeze({
        sizeBytes, maxRangeBytes: Math.min(source.maxRangeBytes, maxRangeBytes),
        async readRange(offset: number, length: number, options: Readonly<{ signal?: AbortSignal }> = {}) {
          current(); known(reference);
          if (closed) throw fail("component.reader.byte_source_closed");
          if (renewFirst || held.expiresAt !== null && Date.now() + 5 * 60 * 1000 >= held.expiresAt) {
            renewal ??= ports.file().renewReferences([reference]).then(result => {
              if (!result.renewed_item_refs.includes(reference)) throw fail("file_picker.reference_scope_mismatch");
              held.expiresAt = result.expires_at_unix_ms; renewFirst = false;
            }).finally(() => { renewal = undefined; });
            await renewal; current();
          }
          if (closed) throw fail("component.reader.byte_source_closed");
          return source.readRange(offset, length, options);
        },
        async close() {
          closed = true;
          await renewal?.catch(() => undefined);
          // The original author source.close remains the sole picker-reference owner.
        },
      });
    },
    dispatch: async (method: string, input: unknown): Promise<unknown> => {
      current();
      switch (method) {
        case "fileSelect": {
          exact(input, ["request"]);
          exact(input.request, ["request_id", "mode", "multiple", "recursive", "title", "filters", "purpose"]);
          const result = await settle(ports.file().select(input.request as unknown as SystemFilePickerRequest));
          capture(result.items, result.expires_at_unix_ms); return result;
        }
        case "fileEnumerate": {
          exact(input, ["reference", "recursive", "extensions", "max_items"]);
          if (known(input.reference).kind !== "directory" || typeof input.recursive !== "boolean" || !Array.isArray(input.extensions)
            || input.extensions.length < 1 || input.extensions.length > 32 || !input.extensions.every(value => typeof value === "string" && /^[a-z0-9]{1,24}$/u.test(value))
            || !natural(input.max_items) || input.max_items < 1 || input.max_items > 1000) throw fail();
          const result = await settle(ports.file().enumerateDirectory(input.reference as string, {
            recursive: input.recursive, extensions: input.extensions, maxItems: input.max_items }));
          capture(result.items); return result;
        }
        case "fileRead": {
          exact(input, ["reference", "offset", "max_bytes"]);
          const held = known(input.reference);
          if (!ports.file().featureSlices.includes("file_picker.read_bytes")) throw fail("component.standard_tool_feature_not_authorized");
          if (held.kind !== "file" || held.size === null || !natural(held.size) || held.size >= 500 * 1024 * 1024
            || !natural(input.offset) || input.offset > held.size || !natural(input.max_bytes)
            || input.max_bytes < 1 || input.max_bytes > 1_048_576) throw fail("file_picker.read_invalid");
          const length = Math.min(input.max_bytes, CHUNK_BYTES, held.size - input.offset);
          const bytes = length === 0 ? new Uint8Array(0) : await settle(ports.file().createByteSource(input.reference as string,
            held.size, { maxBytes: 500 * 1024 * 1024 - 1 }).readRange(input.offset, length));
          return { reference_id: input.reference, offset: input.offset, bytes: Array.from(bytes), end_of_file: input.offset + bytes.length === held.size };
        }
        case "filePrepareAsset": {
          exact(input, ["asset_id", "reference"]); known(input.reference);
          if (!ref(input.asset_id)) throw fail();
          return settle(ports.file().prepareAssetReference(input.asset_id, input.reference as string));
        }
        case "fileRelease": case "fileRenew": {
          exact(input, ["references"]);
          if (!Array.isArray(input.references) || input.references.length < 1 || input.references.length > 1000
            || new Set(input.references).size !== input.references.length) throw fail();
          input.references.forEach(known);
          if (method === "fileRenew") {
            const result = await settle(ports.file().renewReferences(input.references));
            for (const reference of result.renewed_item_refs) known(reference).expiresAt = result.expires_at_unix_ms;
            return result;
          }
          const result = await settle(ports.file().releaseReferences(input.references));
          for (const reference of result.released_item_refs) references.delete(reference);
          return result;
        }
        case "fileSaveBegin": {
          exact(input, ["suggested_name", "format", "mime_type", "size_bytes"]);
          if (!ports.file().featureSlices.includes("file_picker.save_destination")) throw fail("component.standard_tool_feature_not_authorized");
          if (!natural(input.size_bytes) || input.size_bytes > MAX_FILE_BYTES || typeof input.suggested_name !== "string"
            || input.suggested_name.length < 1 || input.suggested_name.length > 240 || /[\u0000-\u001f/\\]/u.test(input.suggested_name)
            || typeof input.format !== "string" || !/^[a-z0-9]{1,24}$/u.test(input.format)
            || typeof input.mime_type !== "string" || !/^[\x21-\x7e]{1,128}$/u.test(input.mime_type)) throw fail("file_picker.save_invalid");
          // One bounded transport body, not another destination, store or writer.
          if (saves.size >= 64 || [...saves.values()].some(value => !value.settled)) throw fail("remote.control_busy");
          const id = crypto.randomUUID();
          saves.set(id, { metadata: { suggested_name: input.suggested_name, format: input.format, mime_type: input.mime_type },
            bytes: new Uint8Array(input.size_bytes), size: input.size_bytes, offset: 0 });
          return { save_id: id, result: null };
        }
        case "fileSaveChunk": {
          exact(input, ["save_id", "offset", "bytes"]);
          const save = saves.get(input.save_id as string);
          if (!save || save.commit || !natural(input.offset) || !Array.isArray(input.bytes) || input.bytes.length < 1
            || input.bytes.length > CHUNK_BYTES || !input.bytes.every(value => Number.isInteger(value) && value >= 0 && value <= 255)
            || input.offset + input.bytes.length > save.size) throw fail("file_picker.save_invalid");
          if (input.offset === save.offset) { save.bytes.set(input.bytes, input.offset); save.offset += input.bytes.length; }
          else if (input.offset + input.bytes.length > save.offset || !input.bytes.every((value, index) => save.bytes[(input.offset as number) + index] === value))
            throw fail("file_picker.save_invalid");
          return null;
        }
        case "fileSaveFinish": {
          exact(input, ["save_id"]);
          const save = saves.get(input.save_id as string);
          if (!save || save.offset !== save.size) throw fail("file_picker.save_invalid");
          // Register the original Promise before entering the only real sink. Unknown never repeats it.
          return save.commit ??= Promise.resolve().then(() => {
            current(); return ports.file().saveFile({ ...save.metadata, bytes: Array.from(save.bytes) });
          }).finally(() => { save.bytes = new Uint8Array(0); save.settled = true; });
        }
        default: throw fail("component.tool_unsupported");
      }
    },
    retire: async () => {
      retired = true;
      await Promise.allSettled([...saves.values()].flatMap(value => value.commit ? [value.commit] : []));
      references.clear(); saves.clear();
    },
  });
}
