import { invoke } from "@tauri-apps/api/core";

export type MigrationUiAction = "migration_export" | "migration_import" | "migration_status" | "migration_confirm" | "migration_save";
export type MigrationUiPayload = Readonly<{ click_key: string }> | Readonly<{ operation_id: string }> |
  Readonly<{ operation_id: string; candidate_sha256: string; password: string }>;
export async function invokeMigrationUi(action: MigrationUiAction, payload: MigrationUiPayload,
  invokeCommand: (command: string, arguments_: Record<string, unknown>) => Promise<unknown> = invoke): Promise<unknown> {
  const command = action.replace("migration_", "xingshi_migration_");
  const fields = payload as Record<string, unknown>;
  return invokeCommand(command, action === "migration_export" || action === "migration_import"
    ? { clickKey: fields.click_key }
    : action === "migration_confirm"
      ? { operationId: fields.operation_id, expectedCandidateSha256: fields.candidate_sha256, password: fields.password }
      : { operationId: fields.operation_id });
}
