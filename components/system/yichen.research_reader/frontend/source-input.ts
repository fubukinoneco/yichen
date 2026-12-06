import type { ComponentWorkbenchAssetBinding } from "../../../../apps/yichen-desktop-ui/src/components/component-standard-tools/llm-workbench.js";
import type { ComponentStandardFilePickerTool } from "../../../../apps/yichen-desktop-ui/src/components/component-standard-tools/system-file-picker.js";
import type { StandardDocumentReaderTool } from "../../../../apps/yichen-desktop-ui/src/components/component-standard-tools/document-reader.js";
import { readPreparedSource, type PreparedReadingSource, type SourceReadingControl } from "./source-reader.js";

type SourcePicker = Pick<ComponentStandardFilePickerTool, "select" | "readFile" | "prepareAssetReference" | "releaseReferences">;

export interface PreparedReadingTaskSource {
  source: PreparedReadingSource;
  binding: ComponentWorkbenchAssetBinding;
}

export function validateReadingSourceBinding(
  source: PreparedReadingSource,
  binding: ComponentWorkbenchAssetBinding,
  nowUnixMs = Date.now(),
): void {
  if (binding.asset_id !== source.source.id || binding.handle.kind !== "file" ||
    binding.handle.sha256 !== source.fingerprint || binding.handle.size_bytes !== source.sourceBytes ||
    !binding.handle.handle_id || !Number.isSafeInteger(binding.handle.expires_at_unix_ms) || binding.handle.expires_at_unix_ms <= nowUnixMs) {
    throw new Error("reader.source.input_binding_mismatch");
  }
}

export async function prepareReadingTaskSource(
  picker: SourcePicker,
  reader: StandardDocumentReaderTool,
  control: SourceReadingControl,
  requestId: () => string,
): Promise<PreparedReadingTaskSource | null> {
  const checkCancellation = () => { if (control.signal.aborted) throw new Error("reader.source.cancelled"); };
  checkCancellation();
  const formats = reader.selectFormats(reader.formats().filter((entry) => entry.renderKind !== "image").map((entry) => entry.id));
  const result = await picker.select({
    request_id: requestId(), mode: "files", multiple: false, recursive: false,
    title: "选择研读原文", filters: [{ name: "文档和文本表格", extensions: [...reader.pickerExtensions(formats)] }],
    purpose: "research_reader.source.prepare",
  });
  const refs = result.items.map((item) => item.item_ref);
  try {
    checkCancellation();
    if (result.status === "cancelled") return null;
    if (result.items.length !== 1) throw new Error("reader.source.select_one");
    const item = result.items[0]!;
    if (item.size_bytes != null && item.size_bytes > 32 * 1024 * 1024) throw new Error("reader.source.file_too_large");
    const bytes = await picker.readFile(item.item_ref, { maxBytes: 32 * 1024 * 1024 });
    const source = await readPreparedSource(reader, item.display_name, bytes, control);
    checkCancellation();
    // The native owner freezes its own bytes; compare with the exact bytes parsed above.
    const binding = await picker.prepareAssetReference(source.source.id, item.item_ref);
    checkCancellation();
    validateReadingSourceBinding(source, binding);
    return { source, binding: structuredClone(binding) };
  } finally {
    // Releasing the picker does not revoke the independently frozen native input.
    if (refs.length) await picker.releaseReferences(refs);
  }
}
