import type { LocalFileListPage, LocalFilePublishedEntry, TransferTaskStatus, UnifiedTransferIdentity } from "../../../../.tmp/yichen-contracts/index.js";

export function publishedEntryKey(entry: LocalFilePublishedEntry): string {
  return entry.selector.kind === "root" ? `root:${entry.selector.root_id}:${entry.selector.security_generation}`
    : `directory:${entry.selector.directory_anchor}`;
}

export function appendDirectoryPage(previous: LocalFileListPage, next: LocalFileListPage): LocalFileListPage {
  if (previous.directory_ref !== next.directory_ref || previous.revision !== next.revision) throw "local_files.conflict";
  return { ...next, entries: [...new Map([...previous.entries, ...next.entries].map((entry) => [entry.entry_ref, entry])).values()] };
}

export function transferRowKey(identity: UnifiedTransferIdentity): string {
  return JSON.stringify([identity.protocol_version, identity.source_id, identity.transfer_id, identity.idempotency_key]);
}

export function appendTransferRows(previous: readonly TransferTaskStatus[], next: readonly TransferTaskStatus[]): TransferTaskStatus[] {
  const rows = new Map(previous.map((task) => [transferRowKey(task.identity), task]));
  for (const task of next) {
    const key = transferRowKey(task.identity), old = rows.get(key);
    if (!old || task.revision >= old.revision) rows.set(key, task);
  }
  return [...rows.values()];
}

export function fileSize(bytes: number | null): string {
  if (bytes === null) return "未提供";
  if (bytes < 1024) return `${bytes} B`;
  const units = ["KiB", "MiB", "GiB", "TiB"];
  let value = bytes / 1024, index = 0;
  while (value >= 1024 && index < units.length - 1) { value /= 1024; index += 1; }
  return `${value.toLocaleString(undefined, { maximumFractionDigits: 1 })} ${units[index]}`;
}

export const transferStateLabels: Record<TransferTaskStatus["state"], string> = {
  queued: "排队中", admitted: "已就绪", transferring: "传输中", verifying: "校验中", committing: "保存中",
  completed: "回执待读取", paused: "已暂停", disconnected: "连接中断", failed: "失败", cancelled: "已取消",
  revoked: "资格已撤销", effect_uncertain: "结果待确认",
};
