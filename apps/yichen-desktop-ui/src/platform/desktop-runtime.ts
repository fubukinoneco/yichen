import { invokeDesktopCommand } from "./ipc-client";

const DESKTOP_HEALTH_COMMAND = "desktop.bootstrap_health";

type DesktopBootstrapHealthRequest = Record<string, never>;

export type DesktopBootstrapHealth = Readonly<{
  status: "ready";
  kernel_name: string;
  kernel_version: string;
  webview2_version: string;
}>;

export interface DesktopRuntimePort {
  bootstrapHealth(): Promise<DesktopBootstrapHealth>;
}

export const desktopRuntime: DesktopRuntimePort = {
  async bootstrapHealth() {
    return invokeDesktopCommand<
      DesktopBootstrapHealthRequest,
      DesktopBootstrapHealth
    >("desktop_bootstrap_health", DESKTOP_HEALTH_COMMAND, {});
  },
};
