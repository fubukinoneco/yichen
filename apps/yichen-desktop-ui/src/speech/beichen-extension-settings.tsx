import { Mic, RefreshCw, RotateCcw, Save, Upload } from "lucide-react";
import { useEffect, useId, useInsertionEffect, useRef, useState } from "react";
import { installComponentStyleSheet } from "../components/component-style-loader.js";
import { SettingsField, SettingsGroup, SettingsSaveStatus } from "../components/settings/shared/settings-primitives.js";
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

type ExtensionPage = "avatar" | "voice";
const extensionTabs: readonly (readonly [ExtensionPage, string])[] = [
  ["avatar", "AI 形象设置"], ["voice", "自动语音唤醒"],
];

export function BeichenExtensionSettings({ personId, assistantName, onRequestLeave }: Readonly<{
  personId: string;
  assistantName: string;
  onRequestLeave?: () => Promise<boolean>;
}>) {
  useVoiceStyleSheet();
  const id = useId();
  const [page, setPage] = useState<ExtensionPage>("avatar");
  const switching = useRef(false);
  async function select(next: ExtensionPage) {
    if (next === page || switching.current) return;
    switching.current = true;
    try {
      if (onRequestLeave === undefined || await onRequestLeave()) setPage(next);
    } finally {
      switching.current = false;
    }
  }
  return <section className="beichen-extension-settings" aria-label="北辰中枢：形象与语音唤醒">
    <div className="settings-subtabs" role="tablist" aria-label="形象与语音唤醒设置页面">
      {extensionTabs.map(([next, label]) => <button key={next} id={`${id}-${next}`} type="button" role="tab"
        aria-controls={`${id}-panel`} aria-selected={page === next} onClick={() => void select(next)}>{label}</button>)}
    </div>
    <div id={`${id}-panel`} role="tabpanel" aria-labelledby={`${id}-${page}`}>
      {page === "avatar" ? <AiAvatarSettingsPanel personId={personId} /> :
        <AutomaticVoiceSettings personId={personId} assistantName={assistantName} />}
    </div>
  </section>;
}

export function AutomaticVoiceSettings({ personId, assistantName }: Readonly<{ personId: string; assistantName: string }>) {
  useVoiceStyleSheet();
  const committed = useAutomaticVoicePreferences(personId);
  const status = useAutomaticVoiceStatus(personId);
  const [baseline, setBaseline] = useState(committed);
  const [draft, setDraft] = useState(committed);
  const [operation, setOperation] = useState<"save" | "import" | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [saved, setSaved] = useState(false);
  const input = useRef<HTMLInputElement>(null);
  const modeName = useId();
  const baselineKey = JSON.stringify(baseline);
  const dirty = JSON.stringify(draft) !== baselineKey;
  const sourceChanged = JSON.stringify(committed) !== baselineKey;
  const busy = operation !== null;
  useEffect(() => {
    if (!dirty && sourceChanged && !busy) {
      setBaseline(committed);
      setDraft(committed);
      setSaved(false);
    }
  }, [busy, committed, dirty, sourceChanged]);

  function change(patch: Partial<AutomaticVoicePreferences>) {
    setDraft((value) => ({ ...value, ...patch }));
    setError(null);
    setSaved(false);
  }

  function discard() {
    setBaseline(committed);
    setDraft(committed);
    setError(null);
    setSaved(false);
  }

  async function save() {
    if (busy || !dirty || sourceChanged) return;
    setOperation("save"); setError(null);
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
      const preferences = automaticVoicePreferences(personId);
      if (JSON.stringify(preferences.get()) !== baselineKey) return;
      preferences.set(value);
      setBaseline(preferences.get());
      setDraft(preferences.get());
      setSaved(true);
    } catch (failure) { setError(voiceStatusText(voiceErrorCode(failure))); }
    finally { setOperation(null); }
  }

  async function importCue(file: File | undefined) {
    if (file === undefined || busy) return;
    setOperation("import"); setError(null);
    try {
      const id = await importWakeCue(personId, file);
      change({ cue: "custom", customCueId: id, customCueName: file.name });
    } catch (failure) { setError(voiceStatusText(voiceErrorCode(failure))); }
    finally { setOperation(null); if (input.current !== null) input.current.value = ""; }
  }

  return <section className="speech-settings" aria-label="自动语音唤醒" data-settings-dirty={dirty} data-settings-pending={busy}>
    <SettingsGroup title="识别与提示音">
      <fieldset className="speech-settings-fields settings-field-grid" disabled={busy || sourceChanged}>
        <fieldset className="automatic-voice-modes" data-wide="true"><legend>语音模式</legend>
          <label><input type="radio" name={modeName} value="wake_word" checked={draft.mode === "wake_word"}
            onChange={() => change({ mode: "wake_word" })} /><span>唤醒词</span></label>
          <label><input type="radio" name={modeName} value="continuous" checked={draft.mode === "continuous"}
            onChange={() => change({ mode: "continuous" })} /><span>连续语音</span></label>
        </fieldset>
        <label className="automatic-voice-choice">
          <input type="checkbox" checked={draft.enabled} onChange={(event) => change({ enabled: event.currentTarget.checked })} />
          <span>启用自动语音唤醒</span>
        </label>
        <SettingsField label="安静多久后结束录音（秒）">
          <input type="number" min={1} max={60} step={1} value={draft.silenceSeconds}
            onChange={(event) => change({ silenceSeconds: Number(event.currentTarget.value) })} />
        </SettingsField>
        {draft.mode === "wake_word" ? <>
          <SettingsField label="唤醒词">
            <input type="text" maxLength={64} value={draft.wakeWord} placeholder={assistantName || "北辰"}
              onChange={(event) => change({ wakeWord: event.currentTarget.value })} />
          </SettingsField>
          <SettingsField label="本机识别语言">
            <select value={draft.language} onChange={(event) => change({ language: event.currentTarget.value as AutomaticVoicePreferences["language"] })}>
              <option value="zh-CN">中文</option><option value="en-US">英语</option><option value="ja-JP">日语</option>
            </select>
          </SettingsField>
          <SettingsField label="唤醒提示音">
            <select value={draft.cue} onChange={(event) => change({ cue: event.currentTarget.value as WakeCue })}>
              <option value="here">在的在的，你说</option><option value="please">嗯，请说</option><option value="ding">叮</option>
              <option value="custom">自定义提示音</option>
            </select>
          </SettingsField>
          {draft.cue === "custom" ? <div className="settings-actions automatic-voice-file">
            <button className="settings-icon-button" type="button" title="选择提示音" aria-label="选择提示音"
              onClick={() => input.current?.click()}><Upload size={16} aria-hidden="true" /></button>
            <span>{draft.customCueName ?? "尚未选择音频"}</span>
            <input ref={input} type="file" accept="audio/*,.wav,.mp3,.ogg,.m4a,.aac,.flac,.opus" hidden
              onChange={(event) => void importCue(event.currentTarget.files?.[0])} />
            <small className="settings-status">上限 32 MiB</small>
          </div> : null}
        </> : null}
      </fieldset>
      {error === null ? null : <p className="settings-status" data-tone="error" role="alert">{error}</p>}
      <SettingsSaveStatus message={operation === "save" ? "正在保存设置"
        : operation === "import" ? "正在导入提示音"
          : sourceChanged ? "设置来源已变化，当前草稿仍保留。"
            : dirty ? "有未保存的修改" : saved ? "设置已保存" : "无未保存的修改"}
        {...(sourceChanged ? { tone: "error" } : saved ? { tone: "success" } : {})}>
        <button type="button" className="settings-button" disabled={busy || !dirty && !sourceChanged} onClick={discard}>
          <RotateCcw size={16} aria-hidden="true" />放弃本页修改
        </button>
        <button type="button" className="settings-button" disabled={busy || !dirty || sourceChanged} onClick={() => void save()}>
          <Save size={16} aria-hidden="true" />{operation === "save" ? "正在保存" : "保存设置"}
        </button>
      </SettingsSaveStatus>
    </SettingsGroup>
    <SettingsGroup title="运行状态">
      <div className="settings-actions" role="status">
        <Mic size={16} aria-hidden="true" />{automaticVoicePhaseText(status.phase, status.durationMs)}
        {status.phase === "failed" ? <button type="button" className="settings-icon-button" title={status.recordingRetained ? "重试发送已录语音" : "重试语音唤醒"}
          aria-label={status.recordingRetained ? "重试发送已录语音" : "重试语音唤醒"} disabled={busy}
          onClick={() => retryAutomaticVoice(personId)}><RefreshCw size={16} aria-hidden="true" /></button> : null}
      </div>
      <p className="settings-status">单次录音上限 16 分钟，分片提交。</p>
      {status.limitReached ? <p role="status">已达到单次录音上限，本次录音已保留。</p> : null}
      {status.recordingRetained && status.phase === "failed" ? <p role="status">录音已保留，等待重试发送。关闭语音唤醒将清除这次录音。</p> : null}
      {status.code === null ? null : <p className="settings-status" data-tone="error" role="alert">{voiceStatusText(status.code)}</p>}
    </SettingsGroup>
  </section>;
}

function useVoiceStyleSheet() {
  useInsertionEffect(() => installComponentStyleSheet("yichen.beichen-extension.voice.v1", extensionCss), []);
}

