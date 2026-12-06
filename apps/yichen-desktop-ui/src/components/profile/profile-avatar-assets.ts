import {
  deleteVisualImageAsset,
  importVisualImageAsset,
  type VisualImageAssetDescriptor,
  type VisualImageAssetOwner,
  visualImageAssetUrl,
  visualImageExtensions,
} from "../../platform/visual-image-assets.js";
import {
  createSystemFileByteSource,
  releaseSystemFileReferences,
  selectSystemFiles,
} from "../../tools/system-file-picker.js";
import { openAvatarCrop } from "../../platform/avatar-crop.js";
import { validateProfilePersonId } from "./profile-store.js";

export const PROFILE_AVATAR_OWNER_PREFIX = "profile.avatar:";

type PickerRequest = Parameters<typeof selectSystemFiles>[0];

export type ProfileAvatarAssetPorts = Readonly<{
  select: typeof selectSystemFiles;
  source: typeof createSystemFileByteSource;
  crop: typeof openAvatarCrop;
  release: typeof releaseSystemFileReferences;
  import: typeof importVisualImageAsset;
  remove: typeof deleteVisualImageAsset;
}>;

export type ProfileAvatarSelection = Readonly<{
  descriptor: VisualImageAssetDescriptor;
  owner: VisualImageAssetOwner;
}>;

const defaultPorts: ProfileAvatarAssetPorts = {
  select: selectSystemFiles,
  source: createSystemFileByteSource,
  crop: openAvatarCrop,
  release: releaseSystemFileReferences,
  import: importVisualImageAsset,
  remove: deleteVisualImageAsset,
};

let pickerSequence = 0;

export function profileAvatarOwner(personId: string): VisualImageAssetOwner {
  const validatedPersonId = validateProfilePersonId(personId);
  return {
    kind: "global",
    id: `${PROFILE_AVATAR_OWNER_PREFIX}${validatedPersonId}`,
  };
}

export function profileAvatarPickerRequest(
  nowUnixMs = Date.now(),
): PickerRequest {
  if (!Number.isSafeInteger(nowUnixMs) || nowUnixMs < 0) {
    throw new Error("profile.avatar_picker_time_invalid");
  }
  pickerSequence = (pickerSequence + 1) % 1_679_616;
  return {
    request_id: `profile-avatar-${nowUnixMs.toString(36)}-${pickerSequence.toString(36)}`,
    mode: "files",
    multiple: false,
    recursive: false,
    title: "选择个人头像（裁剪动图将使用第一帧静态图）",
    filters: [{ name: "图片", extensions: [...visualImageExtensions] }],
    purpose: "profile.avatar.select",
  };
}

export async function selectProfileAvatar(
  personId: string,
  ports: ProfileAvatarAssetPorts = defaultPorts,
  options: Readonly<{ signal?: AbortSignal; isCurrent?: () => boolean }> = {},
): Promise<ProfileAvatarSelection | null> {
  const owner = profileAvatarOwner(personId);
  const current = () => !options.signal?.aborted && (options.isCurrent?.() ?? true);
  if (!current()) return null;
  const selection = await ports.select(profileAvatarPickerRequest());
  try {
    if (selection.status === "cancelled" || !current()) return null;
    const item = selection.items[0];
    if (item === undefined || item.kind !== "file" || selection.items.length !== 1) {
      throw new Error("profile.avatar_selection_invalid");
    }
    const source = ports.source(item.item_ref, item.size_bytes ?? 0, { maxBytes: 64 * 1024 * 1024 });
    const parts: ArrayBuffer[] = [];
    for (let offset = 0; offset < source.sizeBytes;) {
      if (!current()) return null;
      const length = Math.min(1_048_576, source.maxRangeBytes, source.sizeBytes - offset);
      const bytes = await source.readRange(offset, length, options.signal === undefined ? {} : { signal: options.signal });
      if (!current()) return null;
      if (bytes.length !== length) throw new Error("profile.avatar_source_changed");
      parts.push(bytes.slice().buffer);
      offset += length;
    }
    const cropped = await ports.crop(new Blob(parts), options);
    if (cropped === null || !current()) return null;
    const descriptor = await ports.import(owner, item.item_ref, cropped.crop);
    return { descriptor, owner };
  } finally {
    if (selection.items.length > 0) {
      try { await ports.release(selection.items.map(item => item.item_ref)); }
      catch { /* Reference cleanup cannot replace the import outcome. */ }
    }
  }
}

export function deleteProfileAvatarAsset(
  personId: string,
  assetId: string,
  ports: ProfileAvatarAssetPorts = defaultPorts,
): Promise<void> {
  return ports.remove(assetId, profileAvatarOwner(personId));
}

export function profileAvatarUrl(assetId: string): string {
  return visualImageAssetUrl(assetId);
}
