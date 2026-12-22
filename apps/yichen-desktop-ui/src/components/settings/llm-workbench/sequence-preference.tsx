import { useEffect, useRef, useState } from "react";
import type { SequencePreference, SequencePreferenceRuntime } from "../../../platform/workbench-sequence-preference.js";
import { SettingsGroup } from "../shared/settings-primitives.js";
import { settingsDiagnosticCode } from "../settings-diagnostic.js";

export function SequencePreferenceSettings({ runtime, onPending }: Readonly<{
  runtime: SequencePreferenceRuntime; onPending: (pending: boolean) => void;
}>) {
  const [value, setValue] = useState<SequencePreference | null>(null);
  const [busy, setBusy] = useState(false);
  const [unknown, setUnknown] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [refresh, setRefresh] = useState(0);
  const writing = useRef(false);
  const mounted = useRef(false);
  useEffect(() => { mounted.current = true; return () => { mounted.current = false; }; }, []);
  useEffect(() => {
    let live = true;
    if (writing.current) return;
    setBusy(true);
    void runtime.read().then((next) => {
      if (live) { setValue(next); setUnknown(false); setError(null); onPending(false); }
    }, (cause: unknown) => { if (live) setError(settingsDiagnosticCode(cause)); })
      .finally(() => { if (live) setBusy(false); });
    return () => { live = false; };
  }, [runtime, refresh, onPending]);
  async function change(enabled: boolean) {
    if (value === null || writing.current || busy || unknown) return;
    writing.current = true;
    setBusy(true);
    onPending(true);
    let confirmed = false;
    try {
      const result = await runtime.write(enabled, value.revision);
      confirmed = true;
      if (mounted.current) { setValue(result); setError(null); }
    } catch (cause) {
      if (mounted.current) { setUnknown(true); setError(settingsDiagnosticCode(cause)); }
    } finally {
      writing.current = false;
      if (mounted.current) setBusy(false);
      if (confirmed) onPending(false);
    }
  }
  return <SettingsGroup title="工具与技能（序轨协议）">
    <label className="settings-field"><span>允许工作台使用北辰中枢的工具与技能</span>
      <input type="checkbox" checked={value?.enabled ?? false} disabled={busy || unknown || value === null}
        onChange={(event) => void change(event.currentTarget.checked)} /></label>
    {busy ? <p role="status">正在读取或保存</p> : null}
    {error ? <p role="alert">{unknown ? "保存结果待核对，未重复提交" : "设置读取失败"}（{error}）</p> : null}
    {unknown || value === null && !busy ? <button type="button" className="settings-button" disabled={busy}
      onClick={() => setRefresh((current) => current + 1)}>重新核对状态</button> : null}
  </SettingsGroup>;
}
