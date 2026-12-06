import type {
  ConfirmationBinding,
  DesktopAutostartChangeRequest,
  DesktopAutostartStatus,
  DesktopAutostartStatusRequest,
  DesktopCloseBehavior,
  DesktopCloseDecision,
  DesktopCloseDecisionRequest,
  DesktopCloseDecisionResult,
  DesktopClosePreference,
  DesktopClosePreferenceChangeRequest,
  DesktopClosePreferenceStatusRequest,
  DesktopExitConfirmRequest,
  DesktopExitConfirmResult,
  DesktopExitPlan,
  DesktopExitPlanRequest,
} from "../../../../.tmp/yichen-contracts/index.js";
import { invokeDesktopCommand } from "./ipc-client";

const AUTOSTART_STATUS_COMMAND = "desktop.autostart_status";
const AUTOSTART_CHANGE_COMMAND = "desktop.autostart_change";
const CLOSE_PREFERENCE_STATUS_COMMAND = "desktop.close_preference_status";
const CLOSE_PREFERENCE_CHANGE_COMMAND = "desktop.close_preference_change";
const CLOSE_DECIDE_COMMAND = "desktop.close_decide";
const EXIT_PLAN_COMMAND = "desktop.exit_plan";
const EXIT_CONFIRM_COMMAND = "desktop.exit_confirm";

export const desktopLifecycle = {
  autostartStatus(): Promise<DesktopAutostartStatus> {
    return invokeDesktopCommand<
      DesktopAutostartStatusRequest,
      DesktopAutostartStatus
    >("desktop_autostart_status", AUTOSTART_STATUS_COMMAND, {});
  },

  changeAutostart(enabled: boolean): Promise<DesktopAutostartStatus> {
    return invokeDesktopCommand<
      DesktopAutostartChangeRequest,
      DesktopAutostartStatus
    >("desktop_autostart_change", AUTOSTART_CHANGE_COMMAND, { enabled });
  },

  closePreference(): Promise<DesktopClosePreference> {
    return invokeDesktopCommand<
      DesktopClosePreferenceStatusRequest,
      DesktopClosePreference
    >("desktop_close_preference_status", CLOSE_PREFERENCE_STATUS_COMMAND, {});
  },

  changeClosePreference(
    behavior: DesktopCloseBehavior,
  ): Promise<DesktopClosePreference> {
    return invokeDesktopCommand<
      DesktopClosePreferenceChangeRequest,
      DesktopClosePreference
    >("desktop_close_preference_change", CLOSE_PREFERENCE_CHANGE_COMMAND, {
      behavior,
    });
  },

  decideClose(
    decision: DesktopCloseDecision,
    remember: boolean,
  ): Promise<DesktopCloseDecisionResult> {
    return invokeDesktopCommand<
      DesktopCloseDecisionRequest,
      DesktopCloseDecisionResult
    >("desktop_close_decide", CLOSE_DECIDE_COMMAND, { decision, remember });
  },

  exitPlan(): Promise<DesktopExitPlan> {
    return invokeDesktopCommand<DesktopExitPlanRequest, DesktopExitPlan>(
      "desktop_exit_plan",
      EXIT_PLAN_COMMAND,
      {},
    );
  },

  confirmExit(
    confirmation: ConfirmationBinding,
  ): Promise<DesktopExitConfirmResult> {
    return invokeDesktopCommand<
      DesktopExitConfirmRequest,
      DesktopExitConfirmResult
    >("desktop_exit_confirm", EXIT_CONFIRM_COMMAND, { confirmation });
  },
};
