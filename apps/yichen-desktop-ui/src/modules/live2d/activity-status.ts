import type {
  Live2dActivityPhase,
  Live2dActivityProgress,
  Live2dActivityProjection,
} from "./contracts.js";

export type Live2dActivityStatus = Readonly<{
  phase: Live2dActivityPhase;
  text: string;
}>;

const MAX_STATUS_CHARACTERS = 256;

export function resolveLive2dActivityStatus(
  activity: Live2dActivityProjection | null | undefined,
): Live2dActivityStatus | null {
  if (activity === null || activity === undefined) return null;
  if (activity.activeRequestId === null) return null;
  const running = [...activity.progressItems]
    .reverse()
    .find((item) => item.state === "running");
  if (running !== undefined) {
    return {
      phase: phaseForProgress(running),
      text: progressText(running),
    };
  }
  return {
    phase: "processing",
    text: boundedText(activity.statusText) ?? "正在处理",
  };
}

function phaseForProgress(
  progress: Live2dActivityProgress,
): Live2dActivityPhase {
  if (progress.kind === "thinking") return "thinking";
  if (progress.kind === "tool_call" || progress.kind === "tool_result") {
    return "tool";
  }
  return "processing";
}

function progressText(progress: Live2dActivityProgress): string {
  const fallback =
    progress.kind === "thinking"
      ? "正在思考"
      : progress.kind === "tool_call"
        ? "正在调用工具"
        : progress.kind === "tool_result"
          ? "正在处理工具结果"
          : "正在处理";
  const label = boundedText(progress.label) ?? fallback;
  const detail = boundedText(progress.detail);
  if (detail === null || label.includes(detail)) return label;
  return limitCharacters(`${label} · ${detail}`);
}

function boundedText(value: string | null): string | null {
  const normalized = value?.trim() ?? "";
  return normalized === "" ? null : limitCharacters(normalized);
}

function limitCharacters(value: string): string {
  return Array.from(value).slice(0, MAX_STATUS_CHARACTERS).join("");
}
