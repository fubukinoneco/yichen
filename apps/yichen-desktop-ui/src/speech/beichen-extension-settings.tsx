import { Mic, RefreshCw, Save, Upload } from "lucide-react";
import { useEffect, useInsertionEffect, useRef, useState } from "react";
import { installComponentStyleSheet } from "../components/component-style-loader.js";
import extensionCss from "./beichen-extension.css?inline";
import { AiAvatarSettingsPanel } from "../modules/ai-avatar/panel.js";
import { beichenRuntime } from "../platform/beichen-runtime.js";
import { voiceWakeRuntime } from "../platform/voice-wake-runtime.js";
import { automaticVoicePreferences, normalizeAutomaticVoicePreferences, useAutomaticVoicePreferences,
  type AutomaticVoicePreferences, type WakeCue } from "./automatic-voice-preferences.js";
import { retryAutomaticVoice, useAutomaticVoiceStatus } from "./automatic-voice-status.js";
import { importWakeCue, wakeCueBlob } from "./wake-cues.js";
import { voiceErrorCode } from "./automatic-voice-controller.js";
import { automaticVoicePhaseText, voiceStatusText } from "./voice-status-text.js";

export function BeichenExtensionSettings({ personId, assistantName }: Readonly<{ personId: string; assistantName: string }>) {
  useVoiceStyleSheet();
  const [page, setPage] = useState<"avatar" | "voice">("avatar");
  return <section className="settings-framework-section beichen-extension-settings" aria-label="北辰中枢扩展">
    <header className="framework-settings-page-header"><h2>北辰中枢扩展</h2></header>
    <div className="beichen-extension-tabs" role="tablist" aria-label="北辰中枢扩展页面">
      <button type="button" role="tab" aria-selected={page === "avatar"} onClick={() => setPage("avatar")}>AI 形象设置</button>
      <button type="button" role="tab" aria-selected={page === "voice"} onClick={() => setPage("voice")}>自动语音唤醒</button>
    </div>
    {page === "avatar" ? <AiAvatarSettingsPanel personId={personId} /> :
      <AutomaticVoiceSettings personId={personId} assistantName={assistantName} />}
  </section>;
}

export function AutomaticVoiceSettings({ personId, assistantName }: Readonly<{ personId: string; assistantName: string }>) {
  useVoiceStyleSheet();
  const committed = useAutomaticVoicePreferences(personId);
  const status = useAutomaticVoiceStatus(personId);
  const [draft, setDraft] = useState(committed);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const input = useRef<HTMLInputElement>(null);
  useEffect(() => setDraft(committed), [committed]);
  const dirty = JSON.stringify(draft) !== JSON.stringify(committed);
  function change(patch: Partial<AutomaticVoicePreferences>) { setDraft((value) => ({ ...value, ...patch })); setError(null); }

  async function save() {
    if (busy) return;
    setBusy(true); setError(null);
    try {
      const value = normalizeAutomaticVoicePreferences(draft);
      if (value.enabled) {
        const roles = await beichenRuntime.llmRoleStatus();
        if (!roles.roles.stt.enabled || roles.roles.stt.availability !== "ready") throw new Error("speech.stt_unavailable");
        if (value.mode === "wake_word") {
          const probe = await voiceWakeRuntime.probe();
          if (!probe.available || !probe.languages.includes(value.language)) throw new Error(probe.code ?? "speech.wake_language_unavailable");
          await wakeCueBlob(personId, value);
        }
      }
      automaticVoicePreferences(personId).set(value);
    } catch (failure) { setError(voiceStatusText(voiceErrorCode(failure))); }
    finally { setBusy(false); }
  }

  async function importCue(file: File | undefined) {
    if (file === undefined || busy) return;
    setBusy(true); setError(null);
    try {
      const id = await importWakeCue(personId, file);
      change({ cue: "custom", customCueId: id, customCueName: file.name });
    } catch (failure) { setError(voiceStatusText(voiceErrorCode(failure))); }
    finally { setBusy(false); if (input.current !== null) input.current.value = ""; }
  }

  return <section className="speech-settings" aria-label="自动语音唤醒" data-settings-dirty={dirty} data-settings-pending={busy}>
    <h3>自动语音唤醒</h3>
    <fieldset className="automatic-voice-modes"><legend>语音模式</legend>
      <label><input type="radio" name="automatic-voice-mode" value="wake_word" checked={draft.mode === "wake_word"}
        disabled={busy} onChange={() => change({ mode: "wake_word" })} /> 唤醒词</label>
      <label><input type="radio" name="automatic-voice-mode" value="continuous" checked={draft.mode === "continuous"}
        disabled={busy} onChange={() => change({ mode: "continuous" })} /> 连续语音</label>
    </fieldset>
    <label className="settings-row checkbox-setting"><span>启用自动语音唤醒</span>
      <input type="checkbox" checked={draft.enabled} disabled={busy} onChange={(event) => change({ enabled: event.target.checked })} />
    </label>
    {draft.mode === "wake_word" ? <>
      <label className="settings-row"><span>唤醒词</span><input type="text" maxLength={64} value={draft.wakeWord}
        placeholder={assistantName || "北辰"} disabled={busy} onChange={(event) => change({ wakeWord: event.target.value })} /></label>
      <label className="settings-row"><span>本机识别语言</span><select value={draft.language} disabled={busy}
        onChange={(event) => change({ language: event.target.value as AutomaticVoicePreferences["language"] })}>
        <option value="zh-CN">中文</option><option value="en-US">英语</option><option value="ja-JP">日语</option>
      </select></label>
      <label className="settings-row"><span>唤醒提示音</span><select value={draft.cue} disabled={busy}
        onChange={(event) => change({ cue: event.target.value as WakeCue })}>
        <option value="here">在的在的，你说</option><option value="please">嗯，请说</option><option value="ding">叮</option>
        <option value="custom">自定义提示音</option>
      </select></label>
      {draft.cue === "custom" ? <div className="settings-row">
        <span style={{ overflowWrap: "anywhere", minWidth: 0 }}>{draft.customCueName ?? "尚未选择音频"}</span>
        <button type="button" title="选择提示音" aria-label="选择提示音" disabled={busy} onClick={() => input.current?.click()}><Upload size={16} aria-hidden="true" /></button>
        <input ref={input} type="file" accept="audio/*,.wav,.mp3,.ogg,.m4a,.aac,.flac,.opus" hidden onChange={(event) => void importCue(event.target.files?.[0])} />
      </div> : null}
    </> : null}
    <label className="settings-row"><span>结束前静音时长（秒）</span><input type="number" min={1} max={60} step={1}
      value={draft.silenceSeconds} disabled={busy} onChange={(event) => change({ silenceSeconds: Number(event.target.value) })} /></label>
    <div className="settings-row" role="status"><span><Mic size={16} aria-hidden="true" /> {automaticVoicePhaseText(status.phase, status.durationMs)}</span>
      {status.phase === "failed" ? <button type="button" title={status.recordingRetained ? "重试发送已录语音" : "重试语音唤醒"}
        aria-label={status.recordingRetained ? "重试发送已录语音" : "重试语音唤醒"} disabled={busy}
        onClick={() => retryAutomaticVoice(personId)}><RefreshCw size={16} aria-hidden="true" /></button> : null}
    </div>
    <p className="settings-muted">单次录音上限 16 分钟，分片提交。自定义提示音上限 32 MiB。</p>
    {status.limitReached ? <p role="status">已达到录音上限，已保全本次录音。</p> : null}
    {status.recordingRetained && status.phase === "failed" ? <p role="status">录音已保留，等待重试发送。关闭语音唤醒将清除这次录音。</p> : null}
    {error === null && status.code === null ? null : <p className="surface-error" role="alert">{error ?? voiceStatusText(status.code ?? "")}</p>}
    <footer className="framework-settings-savebar"><span>{dirty ? "存在尚未保存的修改" : "当前设置已保存"}</span>
      <button type="button" disabled={busy || !dirty} onClick={() => void save()}><Save size={16} aria-hidden="true" /> {busy ? "正在保存" : "保存设置"}</button>
    </footer>
  </section>;
}

function useVoiceStyleSheet() {
  useInsertionEffect(() => installComponentStyleSheet("yichen.beichen-extension.voice.v1", extensionCss), []);
}

