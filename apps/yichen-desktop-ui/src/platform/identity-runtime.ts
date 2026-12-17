import { open } from "@tauri-apps/plugin-dialog";

import type {
  IdentityAuthResult,
  IdentityAuthStatus,
  IdentityAuthStatusRequest,
  IdentityBackupConfirmRequest,
  IdentityCreateRequest,
  IdentityImportRequest,
  IdentityLoginRequest,
  IdentityLogoutRequest,
} from "../../../../.tmp/yichen-contracts/index.js";
import { invokeDesktopCommand } from "./ipc-client";

const STATUS_COMMAND = "identity.auth_status";
const CREATE_COMMAND = "identity.create";
const IMPORT_COMMAND = "identity.import";
const LOGIN_COMMAND = "identity.login";
const CONFIRM_BACKUP_COMMAND = "identity.confirm_backup";
const EXPORT_CREDENTIAL_COMMAND = "identity.export_credential";
const LOGOUT_COMMAND = "identity.logout";

export type IdentityCredentialExportStatus = "saved" | "cancelled";

export interface IdentityRuntimePort {
  status(): Promise<IdentityAuthStatus>;
  create(payload: IdentityCreateRequest): Promise<IdentityAuthResult>;
  import(payload: IdentityImportRequest): Promise<IdentityAuthResult>;
  login(payload: IdentityLoginRequest): Promise<IdentityAuthResult>;
  confirmBackup(): Promise<IdentityAuthResult>;
  exportCredential(): Promise<IdentityCredentialExportStatus>;
  logout(): Promise<IdentityAuthStatus>;
  selectFormalPackage(): Promise<string | null>;
}

export const identityRuntime: IdentityRuntimePort = {
  status() {
    return invokeDesktopCommand<IdentityAuthStatusRequest, IdentityAuthStatus>(
      "identity_auth_status",
      STATUS_COMMAND,
      {},
    );
  },

  create(payload) {
    return invokeDesktopCommand<IdentityCreateRequest, IdentityAuthResult>(
      "identity_create",
      CREATE_COMMAND,
      payload,
    );
  },

  import(payload) {
    return invokeDesktopCommand<IdentityImportRequest, IdentityAuthResult>(
      "identity_import",
      IMPORT_COMMAND,
      payload,
    );
  },

  login(payload) {
    return invokeDesktopCommand<IdentityLoginRequest, IdentityAuthResult>(
      "identity_login",
      LOGIN_COMMAND,
      payload,
    );
  },

  confirmBackup() {
    return invokeDesktopCommand<
      IdentityBackupConfirmRequest,
      IdentityAuthResult
    >("identity_confirm_backup", CONFIRM_BACKUP_COMMAND, {});
  },

  exportCredential() {
    return invokeDesktopCommand<Record<string, never>, IdentityCredentialExportStatus>(
      "identity_export_credential",
      EXPORT_CREDENTIAL_COMMAND,
      {},
    );
  },

  logout() {
    return invokeDesktopCommand<IdentityLogoutRequest, IdentityAuthStatus>(
      "identity_logout",
      LOGOUT_COMMAND,
      {},
    );
  },

  async selectFormalPackage() {
    const selected = await open({
      multiple: false,
      directory: false,
      filters: [{ name: "易辰正式身份包", extensions: ["yid"] }],
    });
    return typeof selected === "string" ? selected : null;
  },
};
