import type {
  YichenCapabilityExposureUpdateRequest,
  YichenCapabilityPromptPreview,
  YichenCapabilityRegistryRefreshRequest,
  YichenCapabilityRegistrySnapshot,
  YichenCapabilityRegistrySnapshotRequest,
} from "../../../../.tmp/yichen-contracts/index.js";
import {
  AI_AVATAR_CONTROL_PROMPT_REFERENCE,
  type AiAvatarCommittedSettings,
  type AiAvatarPromptStatus,
  resolveAiAvatarPromptReference,
} from "../modules/ai-avatar/prompt-contract.js";
import { invokeDesktopCommand } from "./ipc-client.js";

const SNAPSHOT_COMMAND = "capability.registry_snapshot";
const REFRESH_COMMAND = "capability.registry_refresh";
const UPDATE_COMMAND = "capability.registry_exposure_update";
const SAVE_COMMAND = "capability.registry_save";
const PROMPT_PREVIEW_COMMAND = "capability.prompt_preview";

export function resolveCapabilityPromptPreview(
  preview: YichenCapabilityPromptPreview,
  settings: AiAvatarCommittedSettings,
  status?: AiAvatarPromptStatus,
): YichenCapabilityPromptPreview {
  const control = resolveAiAvatarPromptReference(
    AI_AVATAR_CONTROL_PROMPT_REFERENCE,
    settings,
    status,
  );
  if (control === null)
    throw new Error("capability.prompt_reference_unavailable");
  const content = preview.content.replaceAll(
    `{{${AI_AVATAR_CONTROL_PROMPT_REFERENCE}}}`,
    control,
  );
  return {
    ...preview,
    content,
    estimated_tokens: Math.ceil(new TextEncoder().encode(content).length / 3),
  };
}

export interface CapabilityRegistryRuntimePort {
  snapshot(
    request: YichenCapabilityRegistrySnapshotRequest,
  ): Promise<YichenCapabilityRegistrySnapshot>;
  save(
    request: YichenCapabilityRegistrySnapshotRequest,
  ): Promise<YichenCapabilityRegistrySnapshot>;
  refresh(
    request: YichenCapabilityRegistryRefreshRequest,
  ): Promise<YichenCapabilityRegistrySnapshot>;
  updateExposure(
    request: YichenCapabilityExposureUpdateRequest,
  ): Promise<YichenCapabilityRegistrySnapshot>;
  promptPreview(
    request: YichenCapabilityRegistrySnapshotRequest,
  ): Promise<YichenCapabilityPromptPreview>;
}

export const capabilityRegistryRuntime: CapabilityRegistryRuntimePort = {
  snapshot(request) {
    return invokeDesktopCommand(
      "capability_registry_snapshot",
      SNAPSHOT_COMMAND,
      request,
    );
  },
  refresh(request) {
    return invokeDesktopCommand(
      "capability_registry_refresh",
      REFRESH_COMMAND,
      request,
    );
  },
  updateExposure(request) {
    return invokeDesktopCommand(
      "capability_registry_exposure_update",
      UPDATE_COMMAND,
      request,
    );
  },
  save(request) {
    return invokeDesktopCommand(
      "capability_registry_save",
      SAVE_COMMAND,
      request,
    );
  },
  promptPreview(request) {
    return invokeDesktopCommand(
      "capability_prompt_preview",
      PROMPT_PREVIEW_COMMAND,
      request,
    );
  },
};
