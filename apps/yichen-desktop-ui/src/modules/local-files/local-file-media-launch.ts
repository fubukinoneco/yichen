import type { LocalFileEntryView, WorkspacePageDeclaration } from "../../../../../.tmp/yichen-contracts/index.js";
import type { LocalFileMediaSeed } from "../../platform/local-file-media.js";
import type { LocalFilesFileSelection } from "./local-files-controller.js";

const formats = {
  audio: new Set(["aac", "flac", "m4a", "mp3", "mp4", "oga", "ogg", "opus", "wav"]),
  video: new Set(["m4v", "mkv", "mov", "mp4", "ogv", "webm"]),
};
export type LocalFileMediaCandidate = Readonly<{ moduleId: "system.multimedia"; displayName: string; kind: LocalFileMediaSeed["kind"] }>;

export function localFileMediaCandidates(entry: LocalFileEntryView | null, workspace: WorkspacePageDeclaration,
  available: boolean): ReadonlyArray<LocalFileMediaCandidate> {
  if (!available || workspace.kind !== "local_personal" || entry?.kind !== "file" ||
    !entry.allowed_actions.includes("download") || entry.byte_length === null || entry.byte_length <= 0) return [];
  const extension = entry.display_name.split(".").at(-1)?.toLowerCase() ?? "";
  const module = workspace.fixed_modules.find(value => value.module_id === "system.multimedia" && value.kind === "multimedia" && value.availability === "available");
  const kind = formats.video.has(extension) ? "video" : formats.audio.has(extension) ? "audio" : null;
  return module && kind ? [{ moduleId: "system.multimedia", displayName: module.display_name, kind }] : [];
}

export function localFileMediaSeed(selection: LocalFilesFileSelection, candidate: LocalFileMediaCandidate): LocalFileMediaSeed {
  return Object.freeze({ view: Object.freeze({ ...selection.view }), entry_ref: selection.entry.entry_ref,
    expected_revision: selection.entry.revision, kind: candidate.kind });
}
