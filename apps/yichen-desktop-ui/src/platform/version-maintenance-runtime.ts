import { DesktopRuntimeError, invokeDesktopCommand } from "./ipc-client.js";

export type ReleaseSummary = Readonly<{
  schema_version: number;
  version: string;
  build_id: string | null;
  built_at_utc: string | null;
  model_assets: string | null;
  postgres_major_version: number | null;
}>;

export type PendingMaintenance = Readonly<{
  phase: string;
  error_code: string | null;
  request: Readonly<{ backup_root: string; session_id: string }>;
}>;

export type MaintenanceStatus = Readonly<{
  release: ReleaseSummary | null;
  program_root: string;
  data_root: string;
  candidate_root: string | null;
  backup_root: string | null;
  pending: PendingMaintenance | null;
}>;

export type MaintenanceOperation = "status" | "select_package" | "select_backup" | "prepare" | "validate" | "rollback";
export function versionMaintenance<T>(operation: MaintenanceOperation): Promise<T> {
  return invokeDesktopCommand("desktop_version_maintenance", "desktop.version_maintenance", { operation });
}

export function maintenanceErrorMessage(error: unknown): string {
  const code = error instanceof DesktopRuntimeError ? error.code : String(error);
  if (code.includes("program_extensions")) return "程序目录含有新增或修改的材料。请先明确保留方案，本次不会替换。";
  if (code.includes("roots_overlap") || code.includes("nested_data") || code.includes("ambiguous_data")) return "程序、数据、更新包与备份目录的边界不明确，请重新选择独立目录。";
  if (code.includes("postgres_major")) return "更新包不支持当前 PostgreSQL 数据版本。";
  if (code.includes("previous_update_unresolved")) return "上一轮更新尚未验证或回退，请先处理待确认状态。";
  if (code.includes("owner") || code.includes("formal") || code.includes("beichen")) return "关键数据读取尚未通过。请等待正常登录后的运行恢复，再验证；备份会保留。";
  if (code.includes("link") || code.includes("alias")) return "所选目录包含链接或别名，无法安全执行原地更新。";
  if (code.includes("package") || code.includes("manifest")) return "无法识别完整本地更新包，请选择包含版本清单的解压目录。";
  return `版本维护未完成：${code}`;
}
