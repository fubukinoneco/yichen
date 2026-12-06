import { DesktopRuntimeError, invokeDesktopCommand } from "./ipc-client.js";

const protocol = "yichen.windows-command-sandbox.elevated.v1";
const codexCommit = "092d3acd6bec3e3a14bdc7e7a2810ab628ab759d";
const mxcProtocol = "yichen.windows-command-sandbox.codex-mxc.v1";
const mxcCommit = "4ca5e9756092085ab0e250a8e69598d226446a94";
const statusReasons = {
  not_installed: ["command_helper_not_packaged", "no_machine_installation"],
  authorization_required: ["machine_setup_not_enabled_in_this_artifact"],
  available: ["machine_installation_ready"],
  repair_required: ["machine_installation_not_qualified", "command_runtime_restart_required"],
  failed: ["unsupported_platform", "machine_installation_not_readable", "command_helper_unverified", "command_status_unavailable"],
} as const;
const states = Object.keys(statusReasons) as (keyof typeof statusReasons)[];

type LegacyCommandStatus = Readonly<{
  protocol: typeof protocol;
  codex_commit: typeof codexCommit;
  state: keyof typeof statusReasons;
  reason: (typeof statusReasons)[keyof typeof statusReasons][number];
}>;
type MxcCommandStatus = Readonly<{
  protocol: typeof mxcProtocol;
  codex_commit: typeof mxcCommit;
} & ({ state: "available"; reason: "codex_mxc_ready" } |
  { state: "failed"; reason: "unsupported_platform" | "command_helper_unverified" | "codex_mxc_unavailable" })>;
export type WorkbenchCommandStatus = LegacyCommandStatus | MxcCommandStatus;
export type WorkbenchCommandStatusRuntime = Readonly<{ read: () => Promise<WorkbenchCommandStatus> }>;

export function checkedWorkbenchCommandStatus(value: unknown): WorkbenchCommandStatus {
  const invalid = () => new DesktopRuntimeError("conversation.framework.command_status_unconfirmed", "");
  if (value === null || typeof value !== "object" || Array.isArray(value)) throw invalid();
  const item = value as Record<string, unknown>;
  if (item.protocol === mxcProtocol && item.codex_commit === mxcCommit) {
    const marker = { protocol: mxcProtocol, codex_commit: mxcCommit } as const;
    if (item.state === "available" && item.reason === "codex_mxc_ready") return { ...marker, state: item.state, reason: item.reason };
    if (item.state === "failed" && (item.reason === "unsupported_platform" ||
      item.reason === "command_helper_unverified" || item.reason === "codex_mxc_unavailable")) {
      return { ...marker, state: item.state, reason: item.reason };
    }
    throw invalid();
  }
  const state = states.find((candidate) => candidate === item.state);
  const reason = state === undefined ? undefined : statusReasons[state].find((candidate) => candidate === item.reason);
  if (item.protocol !== protocol || item.codex_commit !== codexCommit || state === undefined || reason === undefined) throw invalid();
  return { protocol, codex_commit: codexCommit, state, reason };
}

type Invoke = <Request>(nativeName: string, protocolName: string, request: Request) => Promise<unknown>;
export function createWorkbenchCommandStatusRuntime(invoke: Invoke): WorkbenchCommandStatusRuntime {
  return { async read() {
    return checkedWorkbenchCommandStatus(await invoke("conversation_framework_engineering_command_status",
      "conversation.framework.engineering.command.status", {}));
  } };
}

export const workbenchCommandStatusRuntime = createWorkbenchCommandStatusRuntime(invokeDesktopCommand);
