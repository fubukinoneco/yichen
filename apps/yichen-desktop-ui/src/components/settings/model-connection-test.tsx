import { LoaderCircle, PlugZap } from "lucide-react";
import { useEffect, useRef, useState } from "react";
import type { ModelConnectionTestResult } from "../../platform/llm-workbench-runtime.js";

export function modelConnectionTestLabel(
  result: ModelConnectionTestResult,
): string {
  if (result.status === "success") {
    return `连接成功 · ${result.operation ?? ""} · ${result.elapsed_ms} ms`;
  }
  const labels: Record<string, string> = {
    image_sample_required: "缺少测试图片，尚未测试图像理解",
    audio_sample_required: "缺少测试音频，尚未测试语音识别",
    bounded_local_test_unavailable: "本地模型缺少有界连接测试接口",
    operation_unsupported: "当前适配器尚无此类型的安全连接测试",
    credential_missing: "尚未配置密钥",
    model_not_found: "模型不存在，请重新读取连接设置",
    channel_unavailable: "当前无法使用此连接配置",
    response_invalid: "响应不完整，连接未通过",
    test_in_flight: "已有连接测试正在执行",
    test_timeout: "连接测试超时",
  };
  return labels[result.code] ?? "连接测试未通过，请核对连接配置";
}

export function ModelConnectionTestButton({
  channelId,
  modelId,
  disabled,
  test,
}: Readonly<{
  channelId: string;
  modelId: string;
  disabled: boolean;
  test?:
    | ((
        channelId: string,
        modelId: string,
      ) => Promise<ModelConnectionTestResult>)
    | undefined;
}>) {
  const [busy, setBusy] = useState(false);
  const [result, setResult] = useState<ModelConnectionTestResult | null>(null);
  const inFlight = useRef(false);
  const scope = useRef<object | null>(null);
  useEffect(() => {
    scope.current = { channelId, modelId, disabled };
    setResult(null);
    return () => {
      scope.current = null;
    };
  }, [channelId, modelId, disabled]);

  const run = async () => {
    if (disabled || !test || inFlight.current) return;
    inFlight.current = true;
    setBusy(true);
    setResult(null);
    const generation = scope.current;
    let timer: ReturnType<typeof setTimeout> | undefined;
    try {
      const timeout = new Promise<ModelConnectionTestResult>((resolve) => {
        timer = setTimeout(
          () =>
            resolve({
              status: "timeout",
              code: "test_timeout",
              operation: null,
              elapsed_ms: 35_000,
            }),
          35_000,
        );
      });
      const next = await Promise.race([test(channelId, modelId), timeout]);
      if (scope.current === generation) setResult(next);
    } catch {
      if (scope.current === generation)
        setResult({
          status: "failed",
          code: "provider_failed",
          operation: null,
          elapsed_ms: 0,
        });
    } finally {
      clearTimeout(timer);
      inFlight.current = false;
      setBusy(false);
    }
  };
  return (
    <span className="llm-settings__connection-test">
      <button
        type="button"
        onClick={() => void run()}
        disabled={disabled || !test || busy}
        aria-busy={busy}
        aria-label={`测试模型 ${modelId} 连接`}
        title={
          disabled ? "请先保存连接配置" : "测试已保存模型的连接（可能产生费用）"
        }
        data-tooltip="测试连接"
      >
        {busy ? (
          <LoaderCircle size={15} className="spin" aria-hidden="true" />
        ) : (
          <PlugZap size={15} aria-hidden="true" />
        )}
      </button>
      <small role="status" aria-live="polite">
        {busy ? "正在测试连接" : result ? modelConnectionTestLabel(result) : ""}
      </small>
    </span>
  );
}
