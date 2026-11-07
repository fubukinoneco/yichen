const GENERIC_EFFORTS = ["none", "minimal", "low", "medium", "high", "xhigh", "max"];

export function hasOpenAIReasoningProfile(model: string): boolean {
  return /^(?:gpt-6-(?:astra|sol|luna)|gpt-6\.1-(?:sol|terra))(?:-\d{4}-\d{2}-\d{2})?$/.test(model.trim());
}

export function openAIReasoningOptions(model: string): readonly string[] {
  const family = model.trim().replace(/-\d{4}-\d{2}-\d{2}$/, "");
  if (["gpt-6-astra", "gpt-6.1-sol"].includes(family)) {
    return ["low", "medium", "high", "xhigh", "max"];
  }
  if (["gpt-6.1-terra", "gpt-6-sol", "gpt-6-luna"].includes(family)) {
    return ["none", "low", "medium", "high", "xhigh", "max"];
  }
  return GENERIC_EFFORTS;
}

function object(value: unknown): value is Record<string, unknown> {
  return value !== null && typeof value === "object" && !Array.isArray(value);
}

export function readOpenAIReasoning(text: string) {
  try {
    const parameters: unknown = JSON.parse(text || "{}");
    if (!object(parameters) || (parameters.reasoning !== undefined && !object(parameters.reasoning))) {
      throw new Error("请检查模型高级参数中的 reasoning 对象。");
    }
    const reasoning = parameters.reasoning as Record<string, unknown> | undefined;
    const nested = reasoning?.effort, legacy = parameters.reasoning_effort;
    if (nested !== undefined && legacy !== undefined && nested !== legacy) {
      throw new Error("两处推理档位不一致，请检查模型高级参数。");
    }
    const effort = nested !== undefined ? nested : legacy;
    if (effort !== undefined && (typeof effort !== "string" || !effort)) {
      throw new Error("推理档位必须是有效的档位名称。");
    }
    return { parameters, enabled: effort !== undefined, effort: String(effort ?? "medium"), error: "" };
  } catch (error) {
    return { parameters: null, enabled: false, effort: "medium", error: error instanceof SyntaxError
      ? "请先修正模型高级参数中的 JSON。" : (error as Error).message };
  }
}

export function writeOpenAIReasoning(text: string, enabled: boolean, effort: string): string {
  const state = readOpenAIReasoning(text);
  if (state.parameters === null) throw new Error(state.error);
  const parameters = { ...state.parameters };
  const reasoning = { ...(parameters.reasoning as Record<string, unknown> | undefined) };
  delete parameters.reasoning_effort;
  delete reasoning.effort;
  if (enabled) reasoning.effort = effort;
  if (Object.keys(reasoning).length) parameters.reasoning = reasoning;
  else delete parameters.reasoning;
  return JSON.stringify(parameters, null, 2);
}
