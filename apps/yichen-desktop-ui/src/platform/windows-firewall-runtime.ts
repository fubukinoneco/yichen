import type {
  WindowsFirewallServiceEnabledSetRequest,
  WindowsFirewallServiceScope,
  WindowsFirewallStatus as WindowsFirewallStatusContract,
  WindowsFirewallStatusRequest,
} from "../../../../.tmp/yichen-contracts/index.js";
import { invokeDesktopCommand } from "./ipc-client.js";

const STATUS_COMMAND = "windows.firewall.status";
const SET_SERVICE_ENABLED_COMMAND = "windows.firewall.service_enabled_set";
const STATUS_DEADLINE_MS = 15_000;
const RULE_UPDATE_DEADLINE_MS = 60_000;

export type { WindowsFirewallServiceScope };
export type WindowsFirewallStatus = Readonly<WindowsFirewallStatusContract>;

export interface WindowsFirewallRuntimePort {
  status(
    serviceScope: WindowsFirewallServiceScope,
  ): Promise<WindowsFirewallStatus>;
  refresh(
    serviceScope: WindowsFirewallServiceScope,
  ): Promise<WindowsFirewallStatus>;
  setServiceEnabled(
    serviceScope: WindowsFirewallServiceScope,
    enabled: boolean,
  ): Promise<WindowsFirewallStatus>;
}

export type WindowsFirewallCommandInvoker = <TRequest, TResponse>(
  tauriCommand: string,
  protocolCommand: string,
  payload: TRequest,
) => Promise<TResponse>;

export function createWindowsFirewallRuntime(
  invokeCommand: WindowsFirewallCommandInvoker = invokeDesktopCommand,
): WindowsFirewallRuntimePort {
  function status(
    serviceScope: WindowsFirewallServiceScope,
    refresh: boolean,
  ): Promise<WindowsFirewallStatus> {
    return withDeadline(
      invokeCommand<WindowsFirewallStatusRequest, WindowsFirewallStatus>(
        "windows_firewall_status",
        STATUS_COMMAND,
        { service_scope: serviceScope, refresh },
      ),
      STATUS_DEADLINE_MS,
    );
  }

  return {
    status(serviceScope) {
      return status(serviceScope, false);
    },

    refresh(serviceScope) {
      return status(serviceScope, true);
    },

    setServiceEnabled(serviceScope, enabled) {
      return withDeadline(
        invokeCommand<
          WindowsFirewallServiceEnabledSetRequest,
          WindowsFirewallStatus
        >("windows_firewall_set_service_enabled", SET_SERVICE_ENABLED_COMMAND, {
          service_scope: serviceScope,
          enabled,
        }),
        RULE_UPDATE_DEADLINE_MS,
      );
    },
  };
}

export const windowsFirewallRuntime = createWindowsFirewallRuntime();

function withDeadline<T>(operation: Promise<T>, timeoutMs: number): Promise<T> {
  return new Promise<T>((resolve, reject) => {
    const timer = globalThis.setTimeout(() => {
      reject(new Error("windows.firewall.timeout"));
    }, timeoutMs);
    void operation.then(
      (value) => {
        globalThis.clearTimeout(timer);
        resolve(value);
      },
      (error: unknown) => {
        globalThis.clearTimeout(timer);
        reject(error instanceof Error ? error : new Error(String(error)));
      },
    );
  });
}
