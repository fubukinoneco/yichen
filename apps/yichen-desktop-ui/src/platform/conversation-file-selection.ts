import type { SystemFilePickerRequest } from "../../../../.tmp/yichen-contracts/index.js";
import { releaseSystemFileReferences, selectSystemFiles } from "../tools/system-file-picker.js";

type ConversationFilePicker = Readonly<{
  select: typeof selectSystemFiles;
  release: typeof releaseSystemFileReferences;
}>;

const nativePicker: ConversationFilePicker = {
  select: selectSystemFiles,
  release: releaseSystemFileReferences,
};

export async function withConversationFileSelection<T>(
  request: SystemFilePickerRequest,
  policy: Readonly<{ remaining: number; maxFileBytes?: number; invalidSelectionText: string }>,
  prepare: (itemRefs: readonly string[]) => Promise<readonly T[]>,
  picker: ConversationFilePicker = nativePicker,
): Promise<readonly T[]> {
  const selection = await picker.select(request);
  const itemRefs = selection.items.map((item) => item.item_ref);
  try {
    if (selection.status === "cancelled") return [];
    if (
      selection.request_id !== request.request_id ||
      selection.status !== "selected" ||
      itemRefs.length === 0 ||
      itemRefs.length > policy.remaining ||
      selection.items.some((item) => item.kind !== "file" ||
        (policy.maxFileBytes !== undefined && item.size_bytes != null && item.size_bytes > policy.maxFileBytes))
    ) {
      throw new Error(policy.invalidSelectionText);
    }
    // Only the target adapter decides how to take ownership of a selected item.
    return await prepare(itemRefs);
  } finally {
    if (itemRefs.length > 0) await picker.release(itemRefs).catch(() => undefined);
  }
}
