import { useEffect } from "react";
import { InteractivePluginPanel, useInteractivePlugins } from "../../../modules/conversation/interactive-plugins.js";
import type { InteractivePluginRuntime } from "../../../platform/interactive-plugin-runtime.js";
import type { ProjectPluginSkillLimitRuntime } from "../../../platform/project-plugin-skill-limit.js";
import { ProjectPluginSkillLimitSetting } from "./project-plugin-skill-limit.js";

export function WorkbenchPluginSettings({ runtime, skillLimit, onOpenExternalCliSettings }: Readonly<{
  runtime: InteractivePluginRuntime | undefined; skillLimit?: ProjectPluginSkillLimitRuntime | undefined;
  onOpenExternalCliSettings?: (() => void) | undefined;
}>) {
  const controller = useInteractivePlugins(runtime, runtime !== undefined, null);
  const { open } = controller;
  useEffect(() => {
    open({ kind: "manage" });
    // The settings page owns its initial route, not later plugin panel navigation.
  }, [runtime]);
  if (runtime === undefined) return <p role="status">此环境没有本机插件管理权限。</p>;
  return <>{skillLimit && <ProjectPluginSkillLimitSetting runtime={skillLimit} />}
    <InteractivePluginPanel controller={controller} scope={null} conversationTitle={null} embedded
      onOpenExternalCliSettings={onOpenExternalCliSettings} /></>;
}
