/** Module-owned prompt blocks built immediately before each Beichen send. */

export const VISION_CONTROL_MODULE_ID = "system.vision_control" as const;

const STAGED_SNAPSHOT_NOTE =
  "本轮新捕获的视觉快照已暂存并随请求提交；这不表示视觉转述成功。请以实际可读取的原图或成功转述作为本轮视觉证据。若均不可用，不得使用旧画面。";
const ACTIVE_PROMPT_HEADER = "[视觉模块动态提示：主动轮询触发]\n";

type VisionPromptSettings = Readonly<{
  enabled: boolean;
  hasSnapshot: boolean;
}>;

export function buildVisionControlUserPrefix(
  settings: VisionPromptSettings & Readonly<{ passivePrompt: string }>,
): string {
  if (!settings.enabled) return "";
  const base = settings.passivePrompt;
  const snapshotNote = settings.hasSnapshot
    ? STAGED_SNAPSHOT_NOTE
    : "本次未附带视觉快照，不得将旧图当作当前画面。";
  return `[视觉模块动态提示：用户对话触发]\n${base}\n${snapshotNote}`;
}

export function buildVisionControlActivePrompt(
  settings: VisionPromptSettings & Readonly<{ activePrompt: string }>,
): string {
  return buildVisionControlActiveRequest(settings).text;
}

export function buildVisionControlActiveRequest(
  settings: VisionPromptSettings & Readonly<{ activePrompt: string }>,
) {
  if (!settings.enabled) return { text: "", observationFields: [] as const };
  const snapshotNote = settings.hasSnapshot
    ? STAGED_SNAPSHOT_NOTE
    : "当前请求未能附带视觉快照；不得把旧画面当作本轮画面。";
  // Python projects the same text in Unicode code points, not UTF-16 units.
  const start = Array.from(ACTIVE_PROMPT_HEADER).length;
  const end = start + Array.from(settings.activePrompt).length;
  return {
    text: `${ACTIVE_PROMPT_HEADER}${settings.activePrompt}\n${snapshotNote}\n本次没有用户发言。请自行决定是否处理；仅在确有必要时使用通知能力联系用户。`,
    observationFields: settings.hasSnapshot ? [
      { key: "vision_control.observation_start", value: { type: "integer", value: start }, source: "system", committed_revision: null },
      { key: "vision_control.observation_end", value: { type: "integer", value: end }, source: "system", committed_revision: null },
    ] as const : [],
  };
}
