import { invoke, isTauri } from "@tauri-apps/api/core";
import type { AiAvatarMode } from "../modules/ai-avatar/contracts.js";

export function hasNativeAiAvatarModelLibraryRuntime(): boolean {
  return isTauri();
}

export function readAiAvatarModelLibraryStatus<T>(): Promise<T> {
  return invoke<T>("ai_avatar_model_library_status");
}

export function openAiAvatarModelLibraryDirectory(
  mode: AiAvatarMode,
): Promise<void> {
  return invoke("ai_avatar_model_directory_open", { mode });
}

export function refreshAiAvatarModelLibraryRuntime<T>(
  mode: AiAvatarMode,
): Promise<T> {
  return invoke<T>("ai_avatar_model_library_refresh", { mode });
}

export function resolveAiAvatarModelLibraryResource<T>(
  mode: AiAvatarMode,
  modelId: string,
): Promise<T> {
  return invoke<T>("ai_avatar_model_runtime_resolve", { mode, modelId });
}
