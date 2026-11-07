import { invokeDesktopCommand } from "./ipc-client.js";

export const BACKUP_UI_ACTIONS = ["backup_reference_open", "backup_reference", "repair_owner", "repair_proposals", "repair_confirm"] as const;
export type BackupUiAction = (typeof BACKUP_UI_ACTIONS)[number];
export type BackupUiPayload = Readonly<Record<string, unknown>>;
type Invoker = typeof invokeDesktopCommand;

export type ReferenceSummary = Readonly<{ reference_id: string; package_id: string; inventory_sha256: string;
  opened_at_unix_ms: number; expires_at_unix_ms: number; material_count: number; material_bytes: number }>;
export type RepairProposal = Readonly<{ schema_version?: 1; proposal_id: string; kind: "maintenance" | "restore" | "structure" | "memory_restore";
  candidate_sha256: string; status: string; confirmation_required: boolean; restore_attempt_id?: string | null; repair_attempt_id?: string | null;
  candidate?: Readonly<Record<string, unknown>> | null; receipt?: unknown; error_code?: string | null }>;

export async function invokeBackupUi(action: BackupUiAction, payload: BackupUiPayload, invoke: Invoker = invokeDesktopCommand): Promise<unknown> {
  switch (action) {
    case "backup_reference_open": return invoke("xingshi_backup_reference_open", "xingshi.backup.reference.open", payload);
    case "backup_reference": return invoke("xingshi_backup_reference", "xingshi.backup.reference", payload);
    case "repair_owner": return invoke("xingshi_repair_owner", "xingshi.repair.owner", payload);
    case "repair_proposals": return invoke("xingshi_repair_proposals", "xingshi.repair.proposals", payload);
    case "repair_confirm": return invoke("xingshi_repair_confirm", "xingshi.repair.confirm", payload);
  }
}

const record = (value: unknown): value is Record<string, unknown> => typeof value === "object" && value !== null && !Array.isArray(value);
const text = (value: unknown, max = 160): value is string => typeof value === "string" && value.length > 0 && value.length <= max && !/[\u0000-\u001f]/u.test(value);
const keys = (value: Record<string, unknown>, required: string[], optional: string[] = []) => required.every(key => key in value) && Object.keys(value).every(key => required.includes(key) || optional.includes(key));
const hash = (value: unknown): value is string => typeof value === "string" && /^[a-f0-9]{64}$/u.test(value);

export function validBackupUiPayload(action: BackupUiAction, payload: unknown): payload is BackupUiPayload {
  if (!record(payload)) return false;
  switch (action) {
    case "backup_reference_open": case "repair_proposals": return keys(payload, []);
    case "repair_confirm": return keys(payload, ["proposal_id", "candidate_sha256"], ["actor_person_id", "password"]) && text(payload.proposal_id)
      && hash(payload.candidate_sha256) && (payload.actor_person_id === undefined || payload.actor_person_id === null || text(payload.actor_person_id))
      && (payload.password === undefined || (typeof payload.password === "string" && payload.password.length <= 1024));
    case "repair_owner":
      if (payload.action === "catalog" || payload.action === "probe") return keys(payload, ["action"]);
      if (payload.action === "proposal_status") return keys(payload, ["action", "proposal_id"]) && text(payload.proposal_id);
      if (payload.action === "restore_status") return keys(payload, ["action", "restore_attempt_id"]) && text(payload.restore_attempt_id);
      return false;
    case "backup_reference":
      if (payload.action === "list") return keys(payload, ["action"]);
      if (payload.action === "close") return keys(payload, ["action", "reference_id"]) && text(payload.reference_id);
      if (payload.action === "describe") return keys(payload, ["action", "reference_id"], ["material_id", "offset", "limit"]) && text(payload.reference_id) && (payload.material_id === undefined || text(payload.material_id))
        && (payload.offset === undefined || (Number.isSafeInteger(payload.offset) && Number(payload.offset) >= 0))
        && (payload.limit === undefined || (Number.isInteger(payload.limit) && Number(payload.limit) >= 1 && Number(payload.limit) <= 32));
      if (payload.action === "read_page") return keys(payload, ["action", "reference_id", "material_id", "view", "offset", "limit", "max_output_bytes"], ["table_name"])
        && text(payload.reference_id) && text(payload.material_id) && ["raw", "pg_rows", "sqlite_rows"].includes(String(payload.view))
        && Number.isSafeInteger(payload.offset) && Number(payload.offset) >= 0 && Number.isInteger(payload.limit) && Number(payload.limit) >= 1 && Number(payload.limit) <= 32
        && Number.isInteger(payload.max_output_bytes) && Number(payload.max_output_bytes) >= 2048 && Number(payload.max_output_bytes) <= 65536
        && (payload.table_name === undefined || text(payload.table_name));
      return false;
  }
}

export const backupRepairRuntime = {
  openReference: () => invokeBackupUi("backup_reference_open", {}) as Promise<{ reference: ReferenceSummary; opened_read_only: true; target_writes: false }>,
  references: () => invokeBackupUi("backup_reference", { action: "list" }) as Promise<{ references: ReferenceSummary[] }>,
  closeReference: (reference_id: string) => invokeBackupUi("backup_reference", { action: "close", reference_id }) as Promise<{ closed: boolean; cleanup_complete: boolean }>,
  proposals: () => invokeBackupUi("repair_proposals", {}) as Promise<{ proposals: RepairProposal[] }>,
  proposal: (proposal_id: string) => (invokeBackupUi("repair_owner", { action: "proposal_status", proposal_id }) as Promise<RepairProposal>).then(checkedProposal),
  confirm: (proposal_id: string, candidate_sha256: string, actor_person_id?: string, password?: string) =>
    (invokeBackupUi("repair_confirm", { proposal_id, candidate_sha256, ...(actor_person_id ? { actor_person_id } : {}), ...(password ? { password } : {}) }) as Promise<RepairProposal>).then(checkedProposal),
};
function checkedProposal(value: RepairProposal): RepairProposal {
  return value.status === "completed" && !value.receipt ? { ...value, status: "unknown", error_code: "xingshi.repair.receipt_unavailable" } : value;
}
