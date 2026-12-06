import type { ConfirmationBinding, DesktopExitConfirmResult } from "../../../../.tmp/yichen-contracts/index.js";
import { invokeDesktopCommand } from "./ipc-client.js";

export type AvailableUpdate = Readonly<{ status: "available"; version: string; build_id: string;
  offer_id: string; notice: string; known_risks: readonly string[]; download_bytes: number | null; repair_current?: true }>;
export type DesktopUpdateCheck = Readonly<{ installed_version: string;
  release: AvailableUpdate | Readonly<{ status: "current"; version: string }> }>;
export type DesktopUpdateAuthorization = Readonly<{ active: boolean; device_code: string | null }>;

export const desktopUpdateRuntime = {
  check: () => invokeDesktopCommand<{ operation: "check" }, DesktopUpdateCheck>("desktop_update", "desktop.update", { operation: "check" }),
  checkRepair: () => invokeDesktopCommand<{ operation: "check_repair" }, DesktopUpdateCheck>("desktop_update", "desktop.update", { operation: "check_repair" }),
  authorize: () => invokeDesktopCommand("desktop_update", "desktop.update", { operation: "authorize" }),
  authorizationStatus: () => invokeDesktopCommand<{ operation: "authorization_status" }, DesktopUpdateAuthorization>("desktop_update", "desktop.update", { operation: "authorization_status" }),
  openAuthorizationPage: () => invokeDesktopCommand("desktop_update", "desktop.update", { operation: "open_authorization_page" }),
  confirmExit: (confirmation: ConfirmationBinding, buildId: string, offerId: string) =>
    invokeDesktopCommand<{ confirmation: ConfirmationBinding; build_id: string; offer_id: string }, DesktopExitConfirmResult>(
      "desktop_update_exit_confirm", "desktop.update_exit_confirm", { confirmation, build_id: buildId, offer_id: offerId }),
};
