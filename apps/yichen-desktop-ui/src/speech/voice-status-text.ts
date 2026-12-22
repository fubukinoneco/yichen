import type { AutomaticVoiceStatus } from "./automatic-voice-controller.js";

export function automaticVoicePhaseText(phase: AutomaticVoiceStatus["phase"], durationMs: number): string {
  switch (phase) {
    case "off": return "已关闭";
    case "waiting": return "等待语音通道";
    case "wake_listening": return "正在监听唤醒词";
    case "cue": return "正在播放提示音";
    case "recording": return `正在录音 ${Math.floor(durationMs / 60_000)}:${String(Math.floor(durationMs / 1000) % 60).padStart(2, "0")}`;
    case "sending": return "正在发送语音";
    case "failed": return "语音唤醒已暂停";
  }
}

export function voiceStatusText(code: string): string {
  if (code === "speech.stt_unavailable") return "北辰中枢（AI）的语音识别（STT）未开启或当前无法使用，请先检查语音识别模型设置。";
  if (code === "speech.wake_platform_unsupported") return "当前系统不支持本机唤醒词，可选择连续语音。";
  if (code === "speech.wake_language_unavailable" || code === "speech.wake_engine_unavailable") return "没有可用的本机语言识别器，请检查系统语音语言或选择连续语音。";
  if (code === "speech.wake_lifecycle_unavailable") return "本机唤醒生命周期保护不可用，请选择连续语音。";
  if (code === "speech.wake_renderer_unavailable") return "语音唤醒所属窗口已重载或无响应，请重试。";
  if (code.startsWith("speech.wake_event")) return "本机唤醒通知不可用，请重试或选择连续语音。";
  if (code === "speech.cue_voice_unavailable") return "本机没有可用的中文系统声音，请选择叮或自定义提示音。";
  if (code.startsWith("speech.cue")) return "提示音无法读取或播放，请重新选择音频，或改用叮。";
  if (code === "speech.recording_limit_reached") return "已达到 16 分钟上限，本次录音已保全。";
  if (code === "speech.voice_queue_full") return "已录语音正在排队，队列腾出后继续录音。";
  if (code === "speech.voice_send_unknown") return "语音发送结果未确认，不会重发这段录音。";
  if (code === "speech.recording_empty") return "未录到语音，没有发送。";
  if (code === "speech.capture_already_active" || code === "speech.playback_active") return "语音通道正在使用，请稍后重试。";
  if (code === "speech.recording_cancelled") return "录音已取消，没有发送。";
  if (code === "speech.preferences_unavailable") return "语音设置保存失败，请重试。";
  if (code === "speech.voice_send_failed") return "语音发送失败，请稍后重试。";
  return "语音设备不可用或已释放，请检查系统麦克风权限后重试。";
}
