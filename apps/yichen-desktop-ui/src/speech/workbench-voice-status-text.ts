export function workbenchVoiceError(code: string): string {
  const location = "请前往设置 → 对话工作台 → 默认模型设置。";
  if (code === "speech.voice_switches_off") return "工作台的语音识别（STT）和语音合成（TTS）开关未开启。" + location;
  if (code === "speech.workbench_stt_disabled" || code === "llm.interactive.voice.stt_disabled")
    return "工作台的语音识别（STT）开关未开启。" + location;
  if (code === "speech.workbench_tts_disabled" || code === "llm.interactive.voice.tts_disabled")
    return "工作台的语音合成（TTS）开关未开启。" + location;
  if (code === "speech.stt_unavailable") return "工作台未配置可用的语音识别模型。";
  if (code === "speech.workbench_tts_unavailable") return "工作台未配置可用的语音合成模型。";
  if (code === "llm.interactive.voice.settings_unavailable") return "暂时无法读取工作台语音设置，请稍后重试。";
  if (code === "llm.interactive.voice.model_unavailable") return "所选语音模型暂不可用。" + location;
  if (code === "speech.recording_empty") return "没有录到可识别的语音。";
  if (code === "speech.voice_response_unconfirmed" || code === "llm.interactive.voice_response_unconfirmed" ||
      code === "llm.interactive.voice.outcome_unknown") return "语音结果未确认，未重新提交。";
  return `语音操作未完成（${code}）。`;
}
