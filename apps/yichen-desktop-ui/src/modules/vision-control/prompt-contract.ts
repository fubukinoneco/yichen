/** Module-owned prompt blocks built immediately before each Beichen send. */

export const VISION_CONTROL_MODULE_ID = "system.vision_control" as const;
export const VISION_CONTROL_TOOL_TARGET = "vision_control" as const;

const CAPTURE_SHORTCUT =
  "需要查看当前画面或重新确认时，可按需调用 yichen.vision_control.capture，参数为空；只截取用户已选目标，不另选窗口或区域。不必每轮调用。";
const STAGED_SNAPSHOT_NOTE =
  "本轮新捕获的视觉快照已暂存并随请求提交；这不表示视觉转述成功。请以实际可读取的原图或成功转述作为本轮视觉证据。若均不可用，不得使用旧画面。";
const ACTIVE_PROMPT_HEADER = "[视觉模块动态提示：主动轮询触发]\n";

const CONTROL_MODE_SHORTCUTS = `
[控制模式快捷工具]
- yichen.vision_control.pointer_move：移动到所选目标内的相对坐标。
- yichen.vision_control.pointer_click：在所选目标内点击。
- yichen.vision_control.scroll：在所选目标内滚动。
- yichen.vision_control.text_input：向当前绑定目标输入文字。
- yichen.vision_control.hotkey：向当前绑定目标发送快捷键。
用户开启控制模式即已授权，无需逐次确认。指针使用最近快照的 1000x1000 归一化坐标：x、y 为 0..999，frame_width=1000、frame_height=1000。窗口目标在每次操作开始时尝试置于前台一次，可能打断其他窗口操作；Windows 拒绝时停止，不模拟快捷键绕过。显示器指针不要求焦点，键盘发给主要位于该显示器的当前前台窗口。失焦或目标变化即停止；partially_executed 不得整次重试。snapshot_required 或 capture_target_changed 时按需重拍后重新决策，不要求重开模块；只有目标丢失或会话结束才需用户重新开启。`;

type VisionPromptSettings = Readonly<{
  enabled: boolean;
  modeName?: "vision_only" | "full_control";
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
  const controls =
    settings.modeName === "full_control" ? CONTROL_MODE_SHORTCUTS : "";
  return `[视觉模块动态提示：用户对话触发]\n${base}\n${snapshotNote}\n${CAPTURE_SHORTCUT}${controls}`;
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
  const controls =
    settings.modeName === "full_control" ? CONTROL_MODE_SHORTCUTS : "";
  // Python projects the same text in Unicode code points, not UTF-16 units.
  const start = Array.from(ACTIVE_PROMPT_HEADER).length;
  const end = start + Array.from(settings.activePrompt).length;
  return {
    text: `${ACTIVE_PROMPT_HEADER}${settings.activePrompt}\n${snapshotNote}\n${CAPTURE_SHORTCUT}\n本次没有用户发言。请自行决定是否处理；仅在确有必要时使用通知能力联系用户。${controls}`,
    observationFields: settings.hasSnapshot ? [
      { key: "vision_control.observation_start", value: { type: "integer", value: start }, source: "system", committed_revision: null },
      { key: "vision_control.observation_end", value: { type: "integer", value: end }, source: "system", committed_revision: null },
    ] as const : [],
  };
}
