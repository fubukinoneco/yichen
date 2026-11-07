import { DesktopRuntimeError } from "../../platform/ipc-client.js";
import { transferErrorText } from "../../components/transfers/transfer-center-model.js";
import type { LocalFileMutationSubmission, LocalFileEntryView, LocalFileRootView, ServerFileAction } from "../../../../../.tmp/yichen-contracts/index.js";
import { fileDownloadAvailable } from "./local-files-download.js";

export function fileErrorText(cause: unknown): string {
  const code = cause instanceof DesktopRuntimeError ? cause.code : typeof cause === "string" ? cause : cause instanceof Error ? cause.message : "";
  if (code.includes("local_files.denied")) return "当前没有此文件或目录的权限。";
  if (code === "local_files.browse_location_changed") return "位置已变化，已返回入口；请重新选择目录。";
  if (code.includes("local_files.stale_reference")) return "目录或文件已经变化，请刷新后重新选择。";
  if (code.includes("local_files.not_found")) return "文件或目录已不存在。";
  if (code.includes("local_files.limit_exceeded")) return "当前读取已达安全限制，请刷新或返回入口。";
  if (code === "local_files.cursor_not_progressing") return "目录读取游标未前进，请刷新当前目录。";
  if (code === "local_files.browse_binding_invalid") return "目录信息无法核对，请刷新或返回入口。";
  if (code.includes("local_files.conflict")) return "目录内容或权限已变化，请刷新当前目录。";
  if (code.includes("local_files.invalid_request")) return "名称或文件操作不符合要求，请重新核对。";
  if (code.includes("local_files.recovery_reference")) return "待核对操作记录暂不可用；未提交新的文件操作。";
  if (code.includes("local_files.response_binding_invalid")) return "文件操作回执无法核对，请查询原操作，不要重复提交。";
  if (code.includes("local_files.directory_target_pending")) return "文件夹目标尚未确认，未提交授权修改；请查询原操作。";
  if (code === "local_files.shortcut_lookup_unavailable") return "快捷路径保存结果待核对，当前来源暂无法查询原操作；未重复提交。";
  if (code === "remote.request_context_changed") return "文件来源或成员身份已变化，请重新打开文件窗口；原操作须在原来源核对。";
  if (code.includes("local_files.effect_uncertain") || code.includes("local_files.intake_uncertain")) return "文件操作结果尚未确认，请核对原操作，不要重复提交。";
  if (code.includes("local_files.storage_unavailable")) return "文件存储暂时不可用，请稍后刷新。";
  if (code === "local_files.source_unsupported") return "当前目录的身份条件尚不受支持。";
  if (code === "local_files.source_unavailable") return "网络目录暂时无法访问。";
  if (code === "local_files.worker_unavailable") return "文件工作进程暂时不可用，可以返回入口或重新打开窗口。";
  if (code.includes("local_files.unavailable")) return "文件服务暂时不可用，可以返回入口或重新打开窗口。";
  if (code.includes("local_files.")) return "文件读取失败，请刷新或返回入口。";
  return transferErrorText(cause, "文件读取失败，请稍后刷新。");
}

export type LocalFileCommand = "create_file" | "mkdir" | "rename" | "delete" | "cut" | "paste" | "cancel_cut" | "upload" | "download" | "authorization";

export function nativeFileTransferReadiness(root: LocalFileRootView | null, currentView: boolean): Readonly<{ upload: boolean; download: boolean }> {
  const ready = currentView && root?.kind === "local_volume" && root.availability === "available" && root.security_generation > 0;
  return { upload: ready && root.supported_actions.includes("create_file"), download: ready && root.supported_actions.includes("download") };
}

export function fileListShortcut(key: string, editing: boolean, modified: boolean, control = false): LocalFileCommand | null {
  if (editing || modified) return null;
  if (control) return key.toLowerCase() === "x" ? "cut" : key.toLowerCase() === "v" ? "paste" : null;
  return key === "F2" ? "rename" : key === "Delete" ? "delete" : key === "Escape" ? "cancel_cut" : null;
}

export function fileCommands(directory: LocalFileEntryView | null, selected: LocalFileEntryView | null,
  source: "native_owner" | "remote", mutationsReady: boolean,
  moves?: Readonly<{ cut: boolean; paste: boolean; cancel: boolean }>,
  nativeTransfers?: Readonly<{ upload: boolean; download: boolean }>): ReadonlyArray<LocalFileCommand> {
  if (directory === null) return moves?.cancel ? ["cancel_cut"] : [];
  const commands: LocalFileCommand[] = [];
  if (mutationsReady) {
    if (fileMutationSupported(directory, "mkdir")) commands.push("mkdir");
    if (fileMutationSupported(directory, "create_file")) commands.push("create_file");
    if (fileMutationSupported(selected, "move_rename") && directory.allowed_actions.includes("move_rename") &&
      (source === "native_owner" || selected?.kind === "file")) commands.push("rename");
    if (fileMutationSupported(selected, "delete")) commands.push("delete");
  }
  if (mutationsReady && moves?.cut) commands.push("cut");
  if (mutationsReady && moves?.paste) commands.push("paste");
  if (moves?.cancel) commands.push("cancel_cut");
  if (source === "remote") {
    if (directory.allowed_actions.includes("create_file")) commands.push("upload");
    if (fileDownloadAvailable(selected)) commands.push("download");
  }
  if (source === "native_owner") {
    if (nativeTransfers?.upload && fileMutationSupported(directory, "create_file")) commands.push("upload");
    if (nativeTransfers?.download && fileDownloadAvailable(selected)) commands.push("download");
  }
  if (source === "native_owner" && (selected === null || selected.kind === "directory")) commands.push("authorization");
  return commands;
}

export function fileMutationSupported(entry: LocalFileEntryView | null, action: ServerFileAction): boolean {
  return entry?.allowed_actions.includes(action) === true && entry.mutation_actions?.includes(action) === true;
}

export function fileEffectText(receipt: LocalFileMutationSubmission): string {
  if (receipt.state === "applied") return receipt.recycle_id === null ? "文件操作已完成。" : "已移入应用回收区。";
  if (receipt.state === "partial") return "操作未全部完成；目标已成立，源仍保留。请核对文件和任务结果，不要重复提交原操作。";
  if (receipt.state === "rejected" || receipt.state === "restored") return fileErrorText(`local_files.${receipt.failure ?? "unavailable"}`);
  if (receipt.accepted_transfer !== undefined && receipt.accepted_transfer !== null) return "移动任务已受理，尚未完成。";
  return "文件操作结果待核对，请查询原操作，不要重复提交。";
}

export function fileRowWindow(count: number, scrollTop: number) {
  const rowHeight = 36;
  const start = Math.max(0, Math.min(count, Math.floor(Math.max(0, scrollTop - rowHeight) / rowHeight) - 8));
  const end = Math.min(count, start + 64);
  return { start, end, before: start * rowHeight, after: (count - end) * rowHeight };
}

export function fileGridWindow(count: number, scrollTop: number, width: number, height: number) {
  const columns = Math.max(1, Math.min(8, Math.floor((Math.max(0, width) + 8) / 168)));
  const rowHeight = 104;
  const rows = Math.ceil(count / columns);
  const startRow = Math.max(0, Math.min(rows - 1, Math.floor(Math.max(0, scrollTop) / rowHeight)) - 2);
  const visibleRows = Math.ceil(Math.max(0, Math.min(1800, height)) / rowHeight) + 4;
  const endRow = Math.min(rows, startRow + visibleRows);
  return { columns, start: Math.min(count, startRow * columns), end: Math.min(count, endRow * columns),
    before: startRow * rowHeight, after: (rows - endRow) * rowHeight };
}
