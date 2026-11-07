import type {
  LocalFileEntryView,
  SystemFilePickerRequest,
  SystemFilePickerSelection,
  WorkspaceTransferDownloadDestinationChoice,
  WorkspaceTransferDownloadRequest,
  WorkspaceTransferTaskView,
} from "../../../../../.tmp/yichen-contracts/index.js";
import type { ConfirmationViewModel } from "../../core/confirmation-view.js";
import type { ContextMenuCommand } from "../../ui/context-menu-layer.js";
import type { LocalFilesBrowseState } from "./local-files-controller.js";

export type LocalFileDownloadChoice = WorkspaceTransferDownloadDestinationChoice;
type DownloadEntry = LocalFileEntryView & Readonly<{ kind: "file"; byte_length: number }>;

export function fileDownloadAvailable(entry: LocalFileEntryView | null): entry is DownloadEntry {
  return entry?.kind === "file" && entry.allowed_actions.includes("download") && entry.byte_length !== null &&
    Number.isSafeInteger(entry.byte_length) && entry.byte_length >= 0;
}

export function currentFileDownload(state: LocalFilesBrowseState, target: LocalFileEntryView): DownloadEntry | null {
  if (state.phase !== "idle" || state.error !== null || state.directory === null || state.page === null ||
    state.page.directory_ref !== state.directory.entry_ref) return null;
  const entry = state.page.entries.find(value => value.entry_ref === target.entry_ref);
  return entry !== undefined && fileDownloadAvailable(entry) && entry.revision === target.revision &&
    entry.byte_length === target.byte_length && entry.display_name === target.display_name ? entry : null;
}

export function fileDownloadMenu(run: (choice: LocalFileDownloadChoice) => void): ReadonlyArray<ContextMenuCommand> {
  return [
    { commandId: "download:create_new", label: "下载到本机文件夹", run: () => run("create_new") },
    { commandId: "download:overwrite_existing", label: "下载并替换本机文件", tone: "danger", run: () => run("overwrite_existing") },
  ];
}

export function downloadReplacementConfirmation(sourceName: string, targetName: string): Omit<ConfirmationViewModel, "binding"> {
  return { title: "替换本机文件", summary: `将下载内容写入本机文件“${targetName}”。`,
    details: [`下载来源：${sourceName}`, `本机目标：${targetName}`, "本机目标的现有内容将被替换。"],
    risk: "destructive", confirmLabel: "下载并替换", cancelLabel: "取消" };
}

type DownloadSelectionPort = Readonly<{
  select: (request: SystemFilePickerRequest) => Promise<SystemFilePickerSelection>;
  release: (itemRefs: ReadonlyArray<string>) => Promise<unknown>;
  isCurrent: () => boolean;
  confirmReplacement: (sourceName: string, targetName: string) => Promise<boolean>;
  submit: (request: WorkspaceTransferDownloadRequest) => Promise<WorkspaceTransferTaskView>;
}>;

export async function selectFileDownload(workspaceId: string, operationId: string, source: LocalFileEntryView,
  choice: LocalFileDownloadChoice, port: DownloadSelectionPort): Promise<WorkspaceTransferTaskView | null> {
  if (!fileDownloadAvailable(source) || !port.isCurrent()) return null;
  if (choice !== "create_new" && choice !== "overwrite_existing") throw new Error("local_files.invalid_request");
  const replace = choice === "overwrite_existing";
  const selection = await port.select({ request_id: operationId, purpose: "local_files.download",
    mode: replace ? "files" : "directories", multiple: false, recursive: false, filters: [],
    title: replace ? "选择要替换的本机文件" : "选择下载目标文件夹" });
  const itemRefs = [...new Set(selection.items.map(item => item.item_ref))];
  try {
    if (selection.status === "cancelled") return null;
    const item = selection.items[0];
    if (selection.request_id !== operationId || selection.status !== "selected" || selection.items.length !== 1 ||
      item === undefined || !/^[A-Za-z0-9._:-]{1,128}$/.test(item.item_ref) ||
      item.kind !== (replace ? "file" : "directory")) throw new Error("local_files.invalid_request");
    const name = replace ? item.display_name : source.display_name;
    if (name.length === 0 || new TextEncoder().encode(name).length > 1024 || name === "." || name === ".." ||
      /[\\/\p{Cc}]/u.test(name)) throw new Error("local_files.invalid_request");
    if (!port.isCurrent() || replace && !await port.confirmReplacement(source.display_name, item.display_name)) return null;
    if (!port.isCurrent()) return null;
    const request: WorkspaceTransferDownloadRequest = { workspace_id: workspaceId, operation_id: operationId,
      entry_ref: source.entry_ref, expected_revision: source.revision, expected_total_bytes: source.byte_length,
      destination_item_ref: item.item_ref, name };
    if (replace) request.destination_choice = "overwrite_existing";
    return await port.submit(request);
  } finally {
    // Accepted work belongs to the transfer owner; this releases only picker references.
    if (itemRefs.length > 0) void port.release(itemRefs).catch(() => {});
  }
}
