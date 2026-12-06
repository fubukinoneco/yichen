import type { Selection } from "./native.js";

export type FilePickPurpose = "upload_source" | "download_destination";
export interface NativeFileChoice {
  readonly reference: string;
  readonly purpose: FilePickPurpose;
  readonly displayName: string;
  readonly sizeBytes: number | null;
}

export interface LocalFilePickerBroker {
  filePick(selection: Selection, purpose: FilePickPurpose): Promise<NativeFileChoice | null>;
  fileDiscardUnusedChoices(selection: Selection): Promise<void>;
}

// Trusted shell controls only. This port is deliberately not part of the
// remote component's metadata/queue port and accepts no selected path.
export function createLocalFilePickerPort(selected: Selection, broker: LocalFilePickerBroker) {
  const selection = Object.freeze({ ...selected });
  let active = true;
  let pending = false;

  async function discard(): Promise<void> {
    await broker.fileDiscardUnusedChoices(selection);
  }

  return Object.freeze({
    async pick(purpose: FilePickPurpose): Promise<NativeFileChoice | null> {
      if (!active) throw "remote.request_context_changed";
      if (purpose !== "upload_source" && purpose !== "download_destination") throw "client.selection_invalid";
      if (pending) throw "remote.control_busy";
      pending = true;
      try {
        const choice = await broker.filePick(selection, purpose);
        if (!active) {
          // A dialog can outlive its view. Only unused native handles are
          // released; accepted/unknown tasks are owned elsewhere.
          await discard();
          throw "remote.request_context_changed";
        }
        if (choice === null) return null;
        if (!validChoice(choice, purpose)) {
          await discard();
          throw "client.selection_invalid";
        }
        return Object.freeze({ ...choice });
      } finally {
        pending = false;
      }
    },
    async dispose(): Promise<void> {
      if (!active) return;
      active = false;
      await discard();
    },
  });
}

function validChoice(choice: NativeFileChoice, purpose: FilePickPurpose): boolean {
  if (!choice || typeof choice !== "object" || Object.keys(choice).sort().join(",") !== "displayName,purpose,reference,sizeBytes"
    || choice.purpose !== purpose || typeof choice.reference !== "string" || !/^[0-9a-f]{64}$/.test(choice.reference)
    || typeof choice.displayName !== "string" || choice.displayName.length === 0 || choice.displayName.length > 255
    || /[\x00-\x1f/\\]/.test(choice.displayName)) return false;
  return purpose === "download_destination" ? choice.sizeBytes === null
    : typeof choice.sizeBytes === "number" && Number.isSafeInteger(choice.sizeBytes)
      && choice.sizeBytes >= 0 && choice.sizeBytes <= 64 * 1024 ** 3;
}
