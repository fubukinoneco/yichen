import { FolderOpen, RefreshCw } from "lucide-react";
import { useEffect, useRef, useState } from "react";
import { effectAttributes } from "../../design/effects.js";
import type { AiAvatarMode } from "./contracts.js";
import {
  type AiAvatarManagedModel,
  type AiAvatarModelScanResult,
  hasNativeAiAvatarModelLibrary,
  loadAiAvatarModelLibrary,
  openAiAvatarModelDirectory,
  probeAiAvatarModelLibrary,
  refreshAiAvatarModelLibrary,
} from "./model-library.js";

type LibraryPhase = "unavailable" | "checking" | "ready" | "failed";

export function AiAvatarModelLibraryControls({
  mode,
  onModelsChanged,
}: Readonly<{
  mode: AiAvatarMode;
  onModelsChanged: (
    mode: AiAvatarMode,
    models: ReadonlyArray<AiAvatarManagedModel>,
  ) => void;
}>) {
  const [phase, setPhase] = useState<LibraryPhase>("unavailable");
  const [commandAvailable, setCommandAvailable] = useState(false);
  const [result, setResult] = useState<AiAvatarModelScanResult | null>(null);
  const [message, setMessage] = useState<string | null>(null);
  const nativeRuntime = hasNativeAiAvatarModelLibrary();
  const onModelsChangedRef = useRef(onModelsChanged);
  onModelsChangedRef.current = onModelsChanged;
  const available = nativeRuntime && commandAvailable;
  const busy = phase === "checking";

  useEffect(() => {
    let cancelled = false;
    setResult(null);
    setMessage(null);
    setCommandAvailable(false);
    onModelsChangedRef.current(mode, []);
    if (!nativeRuntime) {
      setPhase("unavailable");
      return () => {
        cancelled = true;
      };
    }
    setPhase("checking");
    void probeAiAvatarModelLibrary()
      .then((status) => {
        if (cancelled || !status.modes.includes(mode)) {
          throw new Error("ai_avatar.model_library_mode_unavailable");
        }
        setCommandAvailable(true);
        return loadAiAvatarModelLibrary(mode);
      })
      .then((scan) => {
        if (cancelled) return;
        setResult(scan);
        onModelsChangedRef.current(mode, scan.models);
        setPhase("ready");
      })
      .catch((error: unknown) => {
        if (cancelled) return;
        setPhase("failed");
        setMessage(
          error instanceof Error && error.message !== ""
            ? error.message
            : typeof error === "string" && error !== ""
              ? error
              : `ai_avatar.model_library_unavailable:${String(error)}`,
        );
      });
    return () => {
      cancelled = true;
    };
  }, [mode, nativeRuntime]);

  const refresh = async () => {
    setPhase("checking");
    setMessage(null);
    try {
      const scan = await refreshAiAvatarModelLibrary(mode);
      setResult(scan);
      onModelsChangedRef.current(mode, scan.models);
      setPhase("ready");
    } catch (error) {
      setPhase("failed");
      setMessage(
        error instanceof Error
          ? error.message
          : "ai_avatar.model_library_refresh_failed",
      );
    }
  };

  const openDirectory = async () => {
    setPhase("checking");
    setMessage(null);
    try {
      await openAiAvatarModelDirectory(mode);
      setPhase("ready");
    } catch (error) {
      setPhase("failed");
      setMessage(
        error instanceof Error
          ? error.message
          : "ai_avatar.model_directory_open_failed",
      );
    }
  };

  return (
    <div className="live2d-model-library">
      <div className="live2d-model-library-actions">
        <button
          type="button"
          className="live2d-bindings-reset"
          disabled={!available || busy}
          onClick={() => void openDirectory()}
          title={available ? "打开受管模型目录" : "受管模型目录命令尚不可用"}
          {...effectAttributes("press_feedback")}
        >
          <FolderOpen size={15} aria-hidden="true" /> 添加模型
        </button>
        <button
          type="button"
          className="live2d-icon-button"
          disabled={!available || busy}
          onClick={() => void refresh()}
          title="刷新受管模型目录"
          aria-label="刷新受管模型目录"
          {...effectAttributes("press_feedback")}
        >
          <RefreshCw size={15} aria-hidden="true" />
        </button>
      </div>
      {result !== null ? (
        <p className="live2d-note" role="status">
          {result.models.length} 个模型包通过结构校验
          {result.rejected.length > 0
            ? `，拒绝 ${result.rejected.length} 个不安全或不兼容包`
            : ""}
        </p>
      ) : null}
      {mode === "live2d" &&
      result?.models.some((model) => model.releaseGate?.blocking === true) ? (
        <p className="live2d-model-compatibility" role="status">
          自定义 Live2D 模型已记录 Expandable Application
          发布许可复核阻断；完成许可复核前不得作为可发布状态。
        </p>
      ) : null}
      {message !== null ? (
        <p className="live2d-setting-error" role="alert">
          受管模型目录不可用：{message}
        </p>
      ) : null}
    </div>
  );
}
