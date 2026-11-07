import { invoke, isTauri } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { invokeDesktopCommand } from "./ipc-client.js";
import { createPrivateToolCompositionRuntime } from "./private-tool-composition-runtime.js";
import { createPrivateToolDesktopPorts } from "./private-tool-desktop-ports.js";
import { createNativePrivateToolWorker } from "./private-tool-worker-runtime.js";

let composition: ReturnType<typeof createPrivateToolCompositionRuntime> | null =
  null;

/** Lazy main-window service, not a component view's mount/unmount resource. */
export function requireNativePrivateToolComposition() {
  if (!isTauri())
    throw new Error("llm.workbench.private_tool.native_host_required");
  composition ??= createPrivateToolCompositionRuntime(
    createPrivateToolDesktopPorts(
      {
        command: invokeDesktopCommand,
        invokeEnvelope: (command, request) => invoke(command, { request }),
        listen: async (event, callback) =>
          listen<unknown>(event, ({ payload }) => {
            void callback(payload).catch(() => undefined);
          }),
      },
      { createWorker: createNativePrivateToolWorker },
    ),
  );
  return composition;
}
