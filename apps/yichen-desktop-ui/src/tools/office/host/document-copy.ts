import type { NativeOfficeDocument } from "../contracts/models.js";
import {
  cloneNativeOfficeDocument,
  validateNativeOfficeDocument,
} from "./native-codec.js";

/** Copies settled native data, never a live editor, its history, or an owner receipt. */
export function copyNativeOfficeDocument<T extends NativeOfficeDocument>(
  document: T,
  options: Readonly<{ id?: string; title?: string }> = {},
): T {
  const source = cloneNativeOfficeDocument(document);
  const id = options.id ?? crypto.randomUUID();
  const title = options.title ?? source.title;
  const result = {
    ...source,
    id,
    title,
    ...(source.kind === "workbook"
      ? { model: { ...source.model, id, name: title } }
      : {}),
  };
  validateNativeOfficeDocument(result);
  return result as T;
}
