import type { LocalFileEntryView } from "../../../../../.tmp/yichen-contracts/index.js";
import type { WorkspaceItemKind } from "../../components/workspace-item-icon.js";

export type LocalFilesSort = "name" | "type" | "size";
const collator = new Intl.Collator("zh-CN", { numeric: true, sensitivity: "base" });
const displayKinds: ReadonlyArray<readonly [ReadonlySet<string>, WorkspaceItemKind, string]> = [
  [new Set(["ycnote", "doc", "docx", "odt", "rtf", "txt", "md", "pdf", "epub"]), "document", "文档"],
  [new Set(["xls", "xlsx", "ods", "csv", "tsv"]), "workbook", "工作簿"],
  [new Set(["ppt", "pptx", "odp"]), "presentation", "演示文件"],
  [new Set(["png", "jpg", "jpeg", "gif", "webp", "bmp", "avif", "svg"]), "image", "图片"],
  [new Set(["mp3", "flac", "wav", "m4a", "aac", "ogg", "opus"]), "audio", "音频"],
  [new Set(["mp4", "mkv", "webm", "mov", "m4v", "ogv"]), "video", "视频"],
  [new Set(["zip", "7z", "rar", "tar", "gz"]), "archive", "压缩文件"],
];

// Filename-derived labels are presentation only, never open or permission decisions.
export function localFileDisplay(entry: LocalFileEntryView): Readonly<{ kind: WorkspaceItemKind; label: string }> {
  if (entry.kind === "directory") return { kind: "folder", label: "文件夹" };
  const extension = entry.display_name.includes(".") ? entry.display_name.split(".").at(-1)?.toLowerCase() ?? "" : "";
  const known = displayKinds.find(([extensions]) => extensions.has(extension));
  return known ? { kind: known[1], label: known[2] } : { kind: "file", label: "文件" };
}

export function localFilesDisplayEntries(entries: readonly LocalFileEntryView[], query: string,
  sort: LocalFilesSort, descending: boolean): LocalFileEntryView[] {
  const needle = query.normalize("NFKC").trim().toLocaleLowerCase();
  return entries.filter(entry => !needle || entry.display_name.normalize("NFKC").toLocaleLowerCase().includes(needle)
    || localFileDisplay(entry).label.includes(needle)).sort((left, right) => {
    if (left.kind !== right.kind) return left.kind === "directory" ? -1 : 1;
    const direction = descending ? -1 : 1;
    if (sort === "size") {
      if (left.byte_length === null && right.byte_length !== null) return 1;
      if (right.byte_length === null && left.byte_length !== null) return -1;
      const size = (left.byte_length ?? 0) - (right.byte_length ?? 0);
      if (size !== 0) return direction * size;
    }
    if (sort === "type") {
      const type = collator.compare(localFileDisplay(left).label, localFileDisplay(right).label);
      if (type !== 0) return direction * type;
    }
    return direction * collator.compare(left.display_name, right.display_name) || collator.compare(left.entry_ref, right.entry_ref);
  });
}
