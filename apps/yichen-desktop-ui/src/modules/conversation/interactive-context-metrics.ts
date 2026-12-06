import type { InteractiveContext } from "../../platform/interactive-context.js";
import type { InteractiveUsage } from "../../platform/interactive-usage.js";
import { interactiveTurnKey } from "./interactive-transcript.js";

const integer = new Intl.NumberFormat("zh-CN");
export const contextTokenAmount = (count: number) => integer.format(count) + " tokens";

export type InteractiveContextMetrics = ReturnType<typeof interactiveContextMetrics>;

export function interactiveContextMetrics(context: InteractiveContext | undefined, usage: Iterable<InteractiveUsage>) {
  const window = context?.capacity?.conversation_window_tokens ?? context?.window_tokens ?? null;
  let input = context?.input_tokens ?? null;
  let inputSource: "assembly" | "provider" | null = input === null ? null : "assembly";
  if (input === null && context !== undefined) {
    const key = interactiveTurnKey(context);
    let latest: InteractiveUsage | undefined;
    for (const row of usage) {
      if (row.kind === "model" && interactiveTurnKey(row) === key) latest = row;
    }
    if (latest?.status === "reported" && latest.input_tokens !== null) {
      input = latest.input_tokens;
      inputSource = "provider";
    }
  }
  const remaining = window === null || window <= 0 || input === null ? null : Math.max(0, window - input);
  const usedPercent = remaining === null || window === null ? null : Math.round(100 * (window - remaining) / window);
  const inputLabel = inputSource === "provider" ? "最近模型请求输入" : "最近装配输入";
  const inputDisplay = input === null ? "未知" : inputSource === "provider"
    ? contextTokenAmount(input) + "（渠道报告）" : "约 " + contextTokenAmount(input);
  const remainingInput = context === undefined || input === null ? null : Math.max(0, context.input_limit_tokens - input);
  return { context, window, input, remaining, remainingInput, usedPercent, inputLabel, inputDisplay };
}
