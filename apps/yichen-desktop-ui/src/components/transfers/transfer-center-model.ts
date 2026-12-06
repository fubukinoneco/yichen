import type { TransferTaskStatus, UnifiedTransferState, WorkspaceTransferCancelDownloadRequest,
  WorkspaceTransferTaskView, WorkspaceListResult, WorkspacePageDeclaration, JobRecord } from "../../../../../.tmp/yichen-contracts/index.js";
import { DesktopRuntimeError } from "../../platform/ipc-client.js";
import { sameTransferIdentity, type WorkspaceTransferRuntimePort } from "../../platform/workspace-transfer-runtime.js";

export type TransferCenterSourceChoice = Readonly<{
  key: string;
  workspace_id: string;
  display_name: string;
  kind: "local_personal" | "server";
  legacy: boolean;
}>;

export function transferCenterSources(workspace: Pick<WorkspacePageDeclaration, "workspace_id" | "display_name" | "kind">,
  personalWorkspaceId: string | null, workspaces?: WorkspaceListResult,
  host?: Readonly<{ initialized: boolean; workspace_id?: string | null; display_name?: string | null }> | null): ReadonlyArray<TransferCenterSourceChoice> {
  const sources: TransferCenterSourceChoice[] = [];
  if (personalWorkspaceId !== null) sources.push({ key: `canonical:${personalWorkspaceId}`, workspace_id: personalWorkspaceId,
    display_name: "本机传输", kind: "local_personal", legacy: false });
  if (host?.initialized && host.workspace_id) sources.push({ key: `canonical:${host.workspace_id}`, workspace_id: host.workspace_id,
    display_name: host.display_name ? `本机发布源 · ${host.display_name}` : "本机发布源", kind: "local_personal", legacy: false });
  for (const entry of workspaces?.entries ?? []) {
    if (entry.kind !== "server" || entry.connection_state !== "connected") continue;
    sources.push({ key: `canonical:${entry.workspace_id}`, workspace_id: entry.workspace_id,
      display_name: entry.display_name, kind: "server", legacy: false });
  }
  if (workspaces === undefined && workspace.kind === "server") sources.push({ key: `canonical:${workspace.workspace_id}`,
    workspace_id: workspace.workspace_id, display_name: workspace.display_name, kind: "server", legacy: false });
  const unique = [...new Map(sources.map(source => [source.key, source])).values()];
  if (personalWorkspaceId !== null) unique.push({ key: "legacy", workspace_id: personalWorkspaceId,
    display_name: "早期传输记录", kind: "local_personal", legacy: true });
  return unique;
}

export function legacyTransferJobs(jobs: ReadonlyArray<JobRecord>): ReadonlyArray<JobRecord> {
  return jobs.filter(job => job.job_type.startsWith("transfer."));
}

export function transferIdentityKey(task: TransferTaskStatus): string {
  const { protocol_version, source_id, transfer_id, idempotency_key } = task.identity;
  return JSON.stringify([protocol_version, source_id, transfer_id, idempotency_key]);
}

export const transferStateLabels: Readonly<Record<UnifiedTransferState, string>> = {
  queued: "排队中",
  admitted: "已受理",
  transferring: "传输中",
  verifying: "校验中",
  committing: "保存中",
  completed: "已完成",
  paused: "已暂停",
  disconnected: "连接中断",
  failed: "失败",
  cancelled: "已取消",
  revoked: "权限已撤销",
  effect_uncertain: "等待核实保存结果",
};

export function transferIsActive(task: TransferTaskStatus): boolean {
  return ["queued", "admitted", "transferring", "verifying", "committing", "disconnected", "effect_uncertain"].includes(task.state);
}

export function transferName(task: TransferTaskStatus): string {
  return task.display_name ?? (task.category === "appearance" ? "形象素材" : "文件");
}

export function byteSize(value: number): string {
  if (value < 1024) return `${value} B`;
  const units = ["KiB", "MiB", "GiB", "TiB"];
  let size = value / 1024;
  let unit = 0;
  while (size >= 1024 && unit < units.length - 1) { size /= 1024; unit += 1; }
  return `${size.toFixed(size < 10 ? 1 : 0)} ${units[unit]}`;
}

export function replaceTask(
  rows: ReadonlyArray<TransferTaskStatus>,
  actual: TransferTaskStatus,
): ReadonlyArray<TransferTaskStatus> {
  return rows.map((row) => sameTransferIdentity(row.identity, actual.identity) && actual.revision >= row.revision ? actual : row);
}

export async function cancelDownloadAndReadOriginal(
  runtime: WorkspaceTransferRuntimePort,
  request: WorkspaceTransferCancelDownloadRequest,
): Promise<Readonly<{ view: WorkspaceTransferTaskView; error: unknown | null }>> {
  try {
    return { view: await runtime.cancelDownload(request), error: null };
  } catch (cause) {
    try {
      const view = await runtime.query({ workspace_id: request.workspace_id, identity: request.identity });
      return { view, error: view.task.state === "cancelled" ? null : cause };
    } catch {
      throw cause;
    }
  }
}

const errorText: Readonly<Record<string, string>> = {
  "transfer.conflict": "任务状态已经变化，请刷新后再操作。",
  "transfer.denied": "当前成员或设备没有这项任务权限。",
  "transfer.revoked": "任务权限已撤销，未继续传输。",
  "transfer.paused": "任务已暂停。",
  "transfer.expired": "传输资格已过期，请重新连接当前来源后读取原任务。",
  "transfer.source_unavailable": "原传输来源暂不可用，请重新连接后读取原任务。",
  "transfer.storage_unavailable": "传输记录暂不可用，请稍后刷新。",
  "transfer.effect_uncertain": "保存结果尚未确认，请读取原任务，勿重复提交。",
  "transfer.integrity": "文件校验不一致，未确认完成。",
  "transfer.limited": "传输达到当前预算，请稍后再试。",
  "remote.mutation_effect_uncertain": "操作结果尚未确认，请刷新原任务，勿重复提交。",
  "remote.request_context_changed": "工作区来源已变化，请重新读取当前来源。",
  "workspace.client_unavailable": "当前模式无法读取远端传输。",
  "server.account_login_required": "请先登录当前服务器账户。",
  "identity.authentication_required": "请先完成本机身份认证。",
};

export function transferErrorText(error: unknown, fallback = "无法读取传输任务，请稍后刷新。"): string {
  return error instanceof DesktopRuntimeError ? errorText[error.code] ?? fallback : fallback;
}
