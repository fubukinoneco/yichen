import { Save } from "lucide-react";
import { useEffect, useRef, useState } from "react";

import { DEFAULT_INTERACTIVE_OUTPUT_TOKENS, validCompactionRetention, validInteractiveOutputTokens,
  type CompactionPreference, type CompactionPreferenceRuntime } from
  "../../../platform/workbench-compaction-preference.js";
import { settingsDiagnosticCode } from "../settings-diagnostic.js";
import { LlmSettingsNotice } from "./shared.js";

export function CompactionPreferenceSettings({ runtime, refreshToken }: Readonly<{
  runtime: CompactionPreferenceRuntime;
  refreshToken: number;
}>) {
  const [baseline, setBaseline] = useState<CompactionPreference | null>(null);
  const [draft, setDraft] = useState<string | null>(null);
  const [outputDraft, setOutputDraft] = useState<string | null>(null);
  const [reading, setReading] = useState(true);
  const [saving, setSaving] = useState(false);
  const [retry, setRetry] = useState(0);
  const [failure, setFailure] = useState<{ text: string; code: string | null } | null>(null);
  const [saved, setSaved] = useState(false);
  const writing = useRef(false);
  useEffect(() => {
    if (writing.current) return;
    let active = true;
    setReading(true);
    void runtime.read().then((value) => {
      if (!active) return;
      setBaseline(value);
      setFailure(null);
    }, (error: unknown) => {
      if (active) setFailure({ text: "无法读取对话运行设置。", code: settingsDiagnosticCode(error) });
    }).finally(() => { if (active) setReading(false); });
    return () => { active = false; };
  }, [runtime, refreshToken, retry]);

  const percent = draft === null ? baseline?.retain_percent : Number(draft);
  const output = outputDraft === null ? baseline?.max_output_tokens : Number(outputDraft);
  const dirty = (draft !== null && percent !== baseline?.retain_percent) ||
    (outputDraft !== null && output !== baseline?.max_output_tokens);
  const canSave = dirty && validCompactionRetention(percent) && validInteractiveOutputTokens(output) &&
    baseline !== null && failure === null && !reading && !saving;

  async function save() {
    if (!canSave || baseline === null || !validCompactionRetention(percent) || !validInteractiveOutputTokens(output) || writing.current) return;
    writing.current = true;
    setSaving(true);
    setSaved(false);
    try {
      setBaseline(await runtime.write(percent, output, baseline.revision));
      setDraft(null);
      setOutputDraft(null);
      setSaved(true);
    } catch (error) {
      const code = settingsDiagnosticCode(error);
      setFailure({ code, text: code === "conversation.framework.compaction_preference_conflict"
        ? "设置已更改，请核对后再保存。" : "保存结果未确认，请先核对当前设置。" });
    } finally {
      writing.current = false;
      setSaving(false);
    }
  }

  return (
    <div className="llm-settings__sections">
      <form className="settings-group llm-settings__section" data-workbench-compaction-preference=""
        data-settings-dirty={dirty} data-settings-pending={saving} aria-busy={reading || saving}
        onSubmit={(event) => { event.preventDefault(); void save(); }}>
        <header><h3>对话上下文与输出</h3></header>
        <div className="settings-field-grid llm-settings__form-grid">
          <label className="settings-field llm-settings__field">
            <span>历史内容压缩后的目标占比（%）</span>
            <input type="number" min={1} max={100} step={1} value={draft ?? baseline?.retain_percent ?? ""}
              disabled={baseline === null || reading || saving || failure !== null}
              onChange={(event) => { setDraft(event.currentTarget.value); setSaved(false); }} />
            <small>默认目标为 15%，实际比例可能不同，从下一轮对话开始生效。计算说明：工作台直接对话按被替换的历史正文计算 UTF-8 字节，不计 JSON 包装和转义；其他交互对话按压缩前完整输入估算。</small>
          </label>
          <label className="settings-field llm-settings__field">
            <span>单次模型输出上限（Token）</span>
            <input type="number" min={1} max={DEFAULT_INTERACTIVE_OUTPUT_TOKENS} step={1}
              value={outputDraft ?? baseline?.max_output_tokens ?? ""}
              disabled={baseline === null || reading || saving || failure !== null}
              onChange={(event) => { setOutputDraft(event.currentTarget.value); setSaved(false); }} />
          </label>
        </div>
        {failure ? <LlmSettingsNotice kind="error" code={failure.code}>{failure.text}</LlmSettingsNotice> : null}
        {saved ? <LlmSettingsNotice kind="success">对话运行设置已保存</LlmSettingsNotice> : null}
        <div className="settings-actions">
          {failure ? <button type="button" className="settings-button" disabled={reading || saving}
            onClick={() => { setSaved(false); setRetry((value) => value + 1); }}>核对当前设置</button> : null}
          {dirty ? <button type="button" className="settings-button" disabled={saving}
            onClick={() => { setDraft(null); setOutputDraft(null); }}>放弃对话运行设置修改</button> : null}
          <button type="submit" className="settings-button" disabled={!canSave}>
            <Save size={16} aria-hidden="true" />{saving ? "正在保存" : "保存对话运行设置"}
          </button>
        </div>
      </form>
    </div>
  );
}
