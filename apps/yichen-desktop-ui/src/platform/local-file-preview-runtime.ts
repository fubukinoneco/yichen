import { invoke } from "@tauri-apps/api/core";
import type { LocalFileEntryView, LocalFileViewLease } from "../../../../.tmp/yichen-contracts/index.js";

const PREVIEW_BYTES = 65_536;
type Selection = Readonly<{ view: LocalFileViewLease; entry: LocalFileEntryView }>;
type Read = (command: string, args: Record<string, unknown>) => Promise<ArrayBuffer | number[]>;

// A local-owner display lease is not an attachment or a grant to an agent.
export async function readNativeLocalFilePreview(selection: Selection, call: Read = invoke) {
  if (selection.entry.kind !== "file" || !selection.entry.allowed_actions.includes("read_preview")) {
    throw new Error("local_files.denied");
  }
  const result = await call("local_files_read_preview", {
    view: selection.view, entryRef: selection.entry.entry_ref,
    expectedRevision: selection.entry.revision, maxBytes: PREVIEW_BYTES,
  });
  if (!(result instanceof ArrayBuffer) && (!Array.isArray(result) || result.length > PREVIEW_BYTES ||
    result.some(byte => !Number.isInteger(byte) || byte < 0 || byte > 255))) {
    throw new Error("local_files.preview_invalid");
  }
  const bytes = new Uint8Array(result);
  if (bytes.length > PREVIEW_BYTES) throw new Error("local_files.preview_invalid");
  return { bytes, truncated: selection.entry.byte_length === null
    ? bytes.length === PREVIEW_BYTES : selection.entry.byte_length > bytes.length };
}
