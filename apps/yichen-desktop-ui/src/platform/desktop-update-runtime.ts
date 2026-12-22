import type { ConfirmationBinding, DesktopExitConfirmResult } from "../../../../.tmp/yichen-contracts/index.js";
import { invokeDesktopCommand } from "./ipc-client.js";

export type AvailableUpdate = Readonly<{ status: "available"; version: string; build_id: string;
  offer_id: string; notice: string; known_risks: readonly string[]; download_bytes: number | null; repair_current?: true }>;
export type DesktopUpdateCheck = Readonly<{ installed_version: string;
  release: AvailableUpdate | Readonly<{ status: "current" | "no_signed_successor" | "local_repair_only"; version: string }> }>;
export type DesktopUpdateAuthorization = Readonly<{ active: boolean; device_code: string | null }>;
export type UpdateNetworkPolicy =
  | Readonly<{ mode: "direct" | "system" }>
  | Readonly<{ mode: "manual"; proxy_url: string }>;
export type UpdateNetworkSnapshot = UpdateNetworkPolicy | Readonly<{ mode: "system"; inherited: boolean }>;
export type UpgradeBackup = Readonly<{
  backup_id: string | null;
  version: string | null;
  created_at_ms: number | null;
  size_bytes: number | null;
  protection: "deletable" | "latest_recovery_point" | "special_recovery_point" | "retained_warning"
    | "incomplete" | "unrecognized" | "newer_recovery_unproved" | "already_removed";
}>;
export type UpgradeBackupCatalog = Readonly<{ listing_id: string; rows: readonly UpgradeBackup[] }>;
export type UpgradeBackupRemoval = Readonly<{ status: "cancelled" }> | Readonly<{
  status: "deleted";
  receipt: { backup_id: string; removed_size_bytes: number };
}>;

export const desktopUpdateRuntime = {
  listBackups: () => invokeDesktopCommand<{ operation: "backup_list" }, UpgradeBackupCatalog>(
    "desktop_update", "desktop.update", { operation: "backup_list" }),
  deleteBackup: (listingId: string, backupId: string) =>
    invokeDesktopCommand<{ operation: "backup_delete"; listing_id: string; backup_id: string }, UpgradeBackupRemoval>(
      "desktop_update", "desktop.update", { operation: "backup_delete", listing_id: listingId, backup_id: backupId }),
  network: () => invokeDesktopCommand<{ operation: "network_get" }, UpdateNetworkSnapshot>(
    "desktop_update", "desktop.update", { operation: "network_get" }),
  saveNetwork: (policy: UpdateNetworkPolicy, expected: UpdateNetworkSnapshot) =>
    invokeDesktopCommand<{ operation: "network_set"; policy: UpdateNetworkPolicy; expected: UpdateNetworkSnapshot }, UpdateNetworkPolicy>(
      "desktop_update", "desktop.update", { operation: "network_set", policy, expected }),
  check: () => invokeDesktopCommand<{ operation: "check" }, DesktopUpdateCheck>("desktop_update", "desktop.update", { operation: "check" }),
  checkRepair: () => invokeDesktopCommand<{ operation: "check_repair" }, DesktopUpdateCheck>("desktop_update", "desktop.update", { operation: "check_repair" }),
  authorize: () => invokeDesktopCommand("desktop_update", "desktop.update", { operation: "authorize" }),
  authorizationStatus: () => invokeDesktopCommand<{ operation: "authorization_status" }, DesktopUpdateAuthorization>("desktop_update", "desktop.update", { operation: "authorization_status" }),
  openAuthorizationPage: () => invokeDesktopCommand("desktop_update", "desktop.update", { operation: "open_authorization_page" }),
  confirmExit: (confirmation: ConfirmationBinding, buildId: string, offerId: string) =>
    invokeDesktopCommand<{ confirmation: ConfirmationBinding; build_id: string; offer_id: string }, DesktopExitConfirmResult>(
      "desktop_update_exit_confirm", "desktop.update_exit_confirm", { confirmation, build_id: buildId, offer_id: offerId }),
};
