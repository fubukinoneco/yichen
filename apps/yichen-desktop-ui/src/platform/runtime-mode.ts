import type {
  RuntimeMode,
  RuntimeModeChangeRequest,
  RuntimeModeChangeResult,
  RuntimeModeStatus,
  RuntimeModeStatusRequest,
} from "../../../../.tmp/yichen-contracts/index.js";
import { invokeDesktopCommand } from "./ipc-client";

const STATUS_COMMAND = "runtime.mode_status";
const CHANGE_COMMAND = "runtime.mode_change";

export const runtimeMode = {
  status(): Promise<RuntimeModeStatus> {
    return invokeDesktopCommand<RuntimeModeStatusRequest, RuntimeModeStatus>(
      "runtime_mode_status",
      STATUS_COMMAND,
      {},
    );
  },

  change(
    mode: RuntimeMode,
    expectedRevision: number,
  ): Promise<RuntimeModeChangeResult> {
    return invokeDesktopCommand<
      RuntimeModeChangeRequest,
      RuntimeModeChangeResult
    >("runtime_mode_change", CHANGE_COMMAND, {
      mode,
      expected_revision: expectedRevision,
    });
  },
};
