import type { TransferTaskStatus, UnifiedTransferIdentity } from "../../../../.tmp/yichen-contracts/index.js";

export function transferProjectionKey(identity: UnifiedTransferIdentity): string {
  return JSON.stringify([identity.protocol_version, identity.source_id, identity.transfer_id, identity.idempotency_key]);
}

export function mergeTransferRow(current: TransferTaskStatus | undefined, observed: TransferTaskStatus): TransferTaskStatus {
  if (!current || observed.revision >= current.revision) return observed;
  // An older status cannot replace progress, or restore fields now redacted by the source.
  return { ...current, display_name: observed.display_name === null ? null : current.display_name,
    owner: observed.owner === null ? null : current.owner, can_cancel: current.can_cancel && observed.can_cancel };
}

export function mergeTransferPage(previous: readonly TransferTaskStatus[], observed: readonly TransferTaskStatus[], append: boolean): TransferTaskStatus[] {
  const existing = new Map(previous.map(task => [transferProjectionKey(task.identity), task]));
  const rows = append ? new Map(existing) : new Map<string, TransferTaskStatus>();
  for (const task of observed) {
    const key = transferProjectionKey(task.identity);
    rows.set(key, mergeTransferRow(rows.get(key) ?? existing.get(key), task));
  }
  return [...rows.values()];
}
