import { invoke } from "@tauri-apps/api/core";
import { createCommand, invokeDesktopCommand, normalizeInvokeError } from "./ipc-client.js";

export type NotebookImportKind = "image" | "samsung" | "huawei" | "onenote" | "pdf" | "mixed" | "unsupported";
export type NotebookPhotoMode = "auto" | "image" | "photo";
export type NotebookPhotoQuality = "original" | "high" | "balanced" | "preview";
export type NotebookPhotoTrace = "off" | "pixel" | "color";

export interface NotebookImportInput {
  name: string;
  kind: NotebookImportKind;
  supported: boolean;
  reason?: string;
  page_count?: number;
  width?: number;
  height?: number;
}

export interface NotebookImportInspection {
  kind: NotebookImportKind;
  supported: boolean;
  reason?: string;
  inputs: NotebookImportInput[];
  output_formats: string[];
  photo_modes: NotebookPhotoMode[];
  trace_modes: NotebookPhotoTrace[];
}

type Point = [x: number, y: number];
export type NotebookPhotoCorners = [topLeft: Point, topRight: Point, bottomRight: Point, bottomLeft: Point];

export interface NotebookImportOptions {
  format: "docx";
  process_photos?: boolean;
  mode?: NotebookPhotoMode;
  quality?: NotebookPhotoQuality;
  trace?: NotebookPhotoTrace;
  full_page?: boolean;
  corners?: NotebookPhotoCorners;
  pages?: string;
  samsung_order?: "ink-top" | "source";
}

export type NotebookImportPickResult = { cancelled: true } | {
  cancelled: false;
  selection_id?: string;
  names: string[];
  inspection: NotebookImportInspection;
};

export interface NotebookImportSaveRequest {
  selection_id: string;
  options: NotebookImportOptions;
  order?: number[];
}

export type NotebookImportWarning = "native_approximation" | "onenote_layout_approximate" | "image_reencoded_for_docx";

export type NotebookImportSaveResult = { cancelled: true } | {
  cancelled: false;
  display_name: string;
  warnings?: readonly NotebookImportWarning[];
};

interface NotebookImportPhotoRequest {
  selection_id: string;
  index: number;
}

export interface NotebookFileImportPort {
  pick(): Promise<NotebookImportPickResult>;
  save(request: NotebookImportSaveRequest): Promise<NotebookImportSaveResult>;
  cancel(selectionId: string): Promise<void>;
  photo(request: NotebookImportPhotoRequest): Promise<Blob>;
}

const MAX_ORIGINAL_PHOTO_BYTES = 16 * 1024 * 1024;

function originalPhotoMime(bytes: ArrayBuffer) {
  if (!(bytes instanceof ArrayBuffer) || bytes.byteLength > MAX_ORIGINAL_PHOTO_BYTES) return undefined;
  const header = new Uint8Array(bytes, 0, Math.min(bytes.byteLength, 12));
  const startsWith = (...signature: number[]) => signature.every((byte, index) => header[index] === byte);
  if (startsWith(0xff, 0xd8, 0xff)) return "image/jpeg";
  if (startsWith(0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a)) return "image/png";
  const tag = String.fromCharCode(...header);
  if (tag.startsWith("GIF87a") || tag.startsWith("GIF89a")) return "image/gif";
  if (tag.startsWith("RIFF") && tag.slice(8) === "WEBP") return "image/webp";
  if (bytes.byteLength >= 14 && tag.startsWith("BM")) return "image/bmp";
  return undefined;
}

async function readOriginalPhoto(payload: NotebookImportPhotoRequest): Promise<Blob> {
  const request = createCommand("notebook.import_photo", payload);
  let bytes: ArrayBuffer;
  try {
    // Tauri's raw IPC response returns the original bytes, not a JSON response envelope.
    bytes = await invoke<ArrayBuffer>("notebook_import_photo", { request });
  } catch (cause) {
    throw normalizeInvokeError(cause, request.trace.trace_id);
  }
  const mime = originalPhotoMime(bytes);
  if (!mime) throw new Error("notebook.import_photo_unavailable");
  return new Blob([bytes], { type: mime });
}

export function createNotebookFileImportPort(): NotebookFileImportPort {
  return {
    pick: () => invokeDesktopCommand("notebook_import_pick", "notebook.import_pick", {}),
    save: (request) => invokeDesktopCommand("notebook_import_save", "notebook.import_save", request),
    async cancel(selectionId) {
      await invokeDesktopCommand("notebook_import_cancel", "notebook.import_cancel", { selection_id: selectionId });
    },
    photo: readOriginalPhoto,
  };
}
