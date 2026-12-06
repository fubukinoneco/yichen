import { useEffect, useMemo, useState } from "react";
import { observeLlmWorkbenchInitialLoad, type LlmWorkbenchInitialLoadPhase } from "../../components/settings/llm-workbench-initial-load.js";
import type { InteractiveModelOptions } from "../../platform/interactive-conversation-runtime.js";
import type { ConversationModelCatalog } from "./conversation-model-picker.js";
import { interactiveModelCatalog } from "./interactive-model-catalog.js";
import { interactiveErrorCode } from "./interactive-session-state.js";

type CatalogState =
  | { phase: LlmWorkbenchInitialLoadPhase }
  | { phase: "ready"; catalog: ConversationModelCatalog }
  | { phase: "failed"; code: string };

export function useInteractiveModelCatalog(active: boolean, read: (() => Promise<InteractiveModelOptions>) | undefined, epoch: string | number | undefined) {
  const [attempt, setAttempt] = useState(0);
  const scope = useMemo(() => ({ active, read, epoch, attempt }), [active, read, epoch, attempt]);
  const [result, setResult] = useState<{ scope: typeof scope; state: CatalogState } | null>(null);
  useEffect(() => {
    if (!scope.active || scope.read === undefined) return;
    const publish = (state: CatalogState) => setResult({ scope, state });
    return observeLlmWorkbenchInitialLoad({
      load: scope.read,
      retryRuntimeUnavailable: true,
      phase: (phase) => publish({ phase }),
      ready: (options) => publish({ phase: "ready", catalog: interactiveModelCatalog(options) }),
      failed: (cause) => publish({ phase: "failed", code: interactiveErrorCode(cause) }),
    });
  }, [scope]);
  const state = result?.scope === scope ? result.state : null;
  return {
    catalog: state?.phase === "ready" ? state.catalog : null,
    message: !active || read === undefined || state?.phase === "ready" ? null
      : state?.phase === "failed" ? `模型目录读取失败（${state.code}）。`
      : state?.phase === "paused" ? "工作台暂未就绪，可重新读取模型目录。"
      : state?.phase === "pending" ? "仍在等待工作台返回模型目录"
      : state?.phase === "initializing" ? "工作台正在启动，等待模型目录" : "正在读取模型目录",
    retry: state?.phase === "failed" || state?.phase === "paused" ? () => setAttempt((value) => value + 1) : undefined,
  };
}
