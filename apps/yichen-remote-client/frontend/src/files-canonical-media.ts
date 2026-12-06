import type { LocalFileEntryView, LocalFileListPage, WorkspaceComponentSlot } from "../../../../.tmp/yichen-contracts/index.js";
import type { CanonicalFileMediaSeed } from "../../../yichen-desktop-ui/src/components/component-authoring-api.js";
import { RemoteMutationKeyLease } from "../../../yichen-desktop-ui/src/platform/remote-mutation-key-lease.js";

export interface FilePageLocator { readonly directory_ref: string; readonly cursor: string | null }
export interface CanonicalMediaLaunch { readonly component: WorkspaceComponentSlot; readonly seed: CanonicalFileMediaSeed }
export function recordFilePageLocators(previous: Readonly<Record<string, FilePageLocator>>, page: LocalFileListPage, cursor: string | null) {
  return { ...previous, ...Object.fromEntries(page.entries.map((entry) => [entry.entry_ref, Object.freeze({ directory_ref: page.directory_ref, cursor })])) };
}
const formats = {
  audio: new Set(["aac", "flac", "m4a", "mp3", "mp4", "oga", "ogg", "opus", "wav"]),
  video: new Set(["m4v", "mkv", "mov", "mp4", "ogv", "webm"]),
};
const componentIds = { audio: "yichen.music_player", video: "yichen.video_player" };

export function canonicalMediaCandidates(entry: LocalFileEntryView, components: readonly WorkspaceComponentSlot[], available: boolean) {
  if (!available || entry.kind !== "file" || !entry.allowed_actions.includes("download") || entry.byte_length === null || entry.byte_length <= 0) return [];
  const extension = entry.display_name.split(".").at(-1)?.toLowerCase() ?? "";
  return (["video", "audio"] as const).flatMap((kind) => {
    const component = components.find((slot) => slot.component_id === componentIds[kind] && slot.availability === "available" && slot.service_mode === "workspace_service");
    return component && formats[kind].has(extension) ? [{ component, kind }] : [];
  });
}

export function canonicalMediaLaunch(entry: LocalFileEntryView, locator: FilePageLocator, candidate: ReturnType<typeof canonicalMediaCandidates>[number]): CanonicalMediaLaunch {
  const seed = Object.freeze({ call_id: new RemoteMutationKeyLease().keyFor("canonical_file_media"),
    directory_ref: locator.directory_ref, cursor: locator.cursor, entry_ref: entry.entry_ref, expected_revision: entry.revision, kind: candidate.kind });
  return Object.freeze({ component: candidate.component, seed });
}
