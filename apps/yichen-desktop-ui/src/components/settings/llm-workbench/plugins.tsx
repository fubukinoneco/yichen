import { useEffect } from "react";
import { InteractivePluginPanel, useInteractivePlugins } from "../../../modules/conversation/interactive-plugins.js";
import type { InteractivePluginRuntime } from "../../../platform/interactive-plugin-runtime.js";

export function WorkbenchPluginSettings({ runtime }: Readonly<{ runtime: InteractivePluginRuntime | undefined }>) {
  const controller = useInteractivePlugins(runtime, runtime !== undefined, null);
  const { open } = controller;
  useEffect(() => {
    open({ kind: "manage" });
    // The settings page owns its initial route, not later plugin panel navigation.
  }, [runtime]);
  if (runtime === undefined) return <p role="status">此环境没有本机插件管理权限。</p>;
  return <InteractivePluginPanel controller={controller} scope={null} conversationTitle={null} embedded />;
}
