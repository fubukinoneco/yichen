import { RotateCcw, Save } from "lucide-react";
import { useEffect, useId, useLayoutEffect, useMemo, useRef, useState } from "react";
import type {
  DesktopAutostartStatus,
  DesktopCloseBehavior,
  DesktopClosePreference,
  RuntimeMode,
  RuntimeModeStatus,
} from "../../../../../.tmp/yichen-contracts/index.js";
import { runtimeModeLabel } from "../../core/runtime-mode-view.js";
import { effectAttributes } from "../../design/effects.js";
import type { VisualPreferences } from "../../design/visual-preferences.js";
import { IdentityCredentialExport } from "./identity-credential-export.js";
import { SettingsField, SettingsGroup, SettingsSaveStatus } from "./shared/settings-primitives.js";
import { SupportLogsControl } from "./support-logs.js";
import "./general-settings.css";

export type GeneralSettingsProps = Readonly<{
  personId: string | null;
  modeStatus: RuntimeModeStatus;
  autostart: DesktopAutostartStatus | null;
  closePreference: DesktopClosePreference | null;
  visualPreferences: VisualPreferences;
  modeBusy: boolean;
  autostartBusy: boolean;
  closePreferenceBusy: boolean;
  closePreferenceError: string | null;
  errors: Readonly<{ mode?: string; autostart?: string }>;
  onChangeMode: (mode: RuntimeMode) => Promise<boolean>;
  onChangeAutostart: (enabled: boolean) => Promise<boolean>;
  onChangeClosePreference: (behavior: DesktopCloseBehavior) => Promise<boolean>;
  onChangeVisualPreferences: (preferences: VisualPreferences) => void;
}>;

type Values = Readonly<{
  mode: RuntimeMode;
  autostart: boolean | null;
  closeBehavior: DesktopCloseBehavior;
  reduceMotion: boolean;
}>;
type Field = keyof Values;
type Draft = { [K in Field]?: Readonly<{ base: Values[K]; value: Values[K] }> };
type SaveState = "idle" | "saving" | "saved" | "partial" | "unknown";

const fields = ["mode", "autostart", "closeBehavior", "reduceMotion"] as const;
const modes = ["personal", "server", "hybrid"] as const;

export function GeneralSettings(props: GeneralSettingsProps) {
  const {
    personId, modeStatus, autostart, closePreference, visualPreferences,
    modeBusy, autostartBusy, closePreferenceBusy, closePreferenceError, errors,
  } = props;
  const source = useMemo<Values>(() => ({
    mode: modeStatus.mode,
    autostart: autostart?.enabled ?? null,
    closeBehavior: closePreference?.behavior ?? "ask",
    reduceMotion: visualPreferences.reduceMotion,
  }), [autostart?.enabled, closePreference?.behavior, modeStatus.mode, visualPreferences.reduceMotion]);
  const [draft, setDraft] = useState<Draft>({});
  const [state, setState] = useState<SaveState>("idle");
  const modeLabelId = useId();
  const latest = useRef({ source, props });
  const active = useRef(false);
  const inFlight = useRef(false);
  useLayoutEffect(() => { latest.current = { source, props }; }, [source, props]);
  useLayoutEffect(() => {
    active.current = true;
    return () => { active.current = false; };
  }, []);
  useEffect(() => {
    setDraft((current) => {
      const confirmed = fields.filter((key) => current[key]?.value === source[key]);
      if (!confirmed.length) return current;
      const next = { ...current };
      for (const key of confirmed) delete next[key];
      return next;
    });
  }, [source]);

  const dirtyFields = fields.filter((key) => draft[key] && draft[key].value !== source[key]);
  const dirty = dirtyFields.length > 0;
  const conflicted = dirtyFields.some((key) => draft[key]?.base !== source[key]);
  const saving = state === "saving";
  const locked = saving || state === "unknown";
  const busy = modeBusy || autostartBusy || closePreferenceBusy;
  const value = <K extends Field>(key: K): Values[K] => draft[key]?.value ?? source[key];

  function edit<K extends Field>(key: K, next: Values[K]) {
    setDraft((current) => {
      if (next !== source[key]) return { ...current, [key]: { base: source[key], value: next } };
      const updated = { ...current };
      delete updated[key];
      return updated;
    });
    setState("idle");
  }

  async function save() {
    if (!dirty || conflicted || locked || busy || inFlight.current) return;
    inFlight.current = true;
    setState("saving");
    // Recheck the committed source between writes; these operations have independent receipts.
    function command<K extends Field>(
      key: K,
      apply: (next: Values[K], current: GeneralSettingsProps) => boolean | Promise<boolean>,
    ) {
      return () => {
        const entry = draft[key];
        const { source: current, props: callbacks } = latest.current;
        if (!entry || entry.value === current[key]) return true;
        if (entry.base !== current[key]) return false;
        return apply(entry.value, callbacks);
      };
    }
    const operations = [
      command("mode", (next, current) => current.onChangeMode(next)),
      command("autostart", (next, current) => next !== null && current.onChangeAutostart(next)),
      command("closeBehavior", (next, current) => current.onChangeClosePreference(next)),
      command("reduceMotion", (next, current) => {
        if (current.personId === null) return false;
        current.onChangeVisualPreferences({ ...current.visualPreferences, reduceMotion: next });
        return true;
      }),
    ];
    try {
      let confirmed = true;
      for (const apply of operations) {
        if (!active.current) return;
        if (!await apply()) confirmed = false;
      }
      if (active.current) setState(confirmed ? "saved" : "partial");
    } catch {
      if (active.current) setState("unknown");
    } finally {
      inFlight.current = false;
    }
  }

  const status = saving ? "正在保存设置"
    : state === "unknown" ? "保存结果未确认。部分设置可能已生效，请核对当前设置。"
    : conflicted ? "设置来源已变化。当前草稿仍保留，请放弃本页修改后核对当前设置。"
    : state === "partial" ? "部分设置未确认保存，请检查错误提示。"
    : state === "saved" && !dirty ? "设置已保存"
    : dirty ? "有未保存的修改" : "无未保存的修改";
  const tone = state === "unknown" || state === "partial" || conflicted ? "error"
    : state === "saved" && !dirty ? "success" : undefined;

  return <div data-settings-dirty={dirty} data-settings-pending={saving}>
    <SettingsGroup title="启动与窗口">
      <fieldset className="general-settings-fields settings-field-grid" disabled={locked}>
        <div className="settings-field" data-wide="true">
          <span id={modeLabelId}>运行模式</span>
          <div className="general-settings-segments" role="group" aria-labelledby={modeLabelId}>
            {modes.map((mode) => <button key={mode} type="button" className="settings-button"
              aria-pressed={value("mode") === mode} onClick={() => edit("mode", mode)}
              {...effectAttributes("press_feedback")}>
              {runtimeModeLabel(mode)}
            </button>)}
          </div>
        </div>
        {autostart === null ? null : <label className="general-settings-choice">
          <input type="checkbox" checked={value("autostart") ?? false}
            onChange={(event) => edit("autostart", event.currentTarget.checked)} />
          <span>开机后在后台启动易辰</span>
        </label>}
        <label className="general-settings-choice">
          <input type="checkbox" checked={value("reduceMotion")} disabled={personId === null}
            onChange={(event) => edit("reduceMotion", event.currentTarget.checked)} />
          <span>减少动态效果</span>
        </label>
        <SettingsField label="关闭主窗口时">
          <select value={value("closeBehavior")} disabled={closePreferenceBusy}
            onChange={(event) => edit("closeBehavior", event.currentTarget.value as DesktopCloseBehavior)}>
            <option value="ask">每次询问</option>
            <option value="background">关闭到后台</option>
            <option value="exit">直接退出程序</option>
          </select>
        </SettingsField>
      </fieldset>
      {[errors.mode, errors.autostart, closePreferenceError].map((message, index) =>
        message ? <p key={index} className="settings-status" data-tone="error" role="alert">{message}</p> : null)}
      <SettingsSaveStatus message={status} {...(tone === undefined ? {} : { tone })}>
          <button type="button" className="settings-button" disabled={saving || !dirty && state !== "unknown"}
            onClick={() => { setDraft({}); setState("idle"); }} {...effectAttributes("press_feedback")}>
            <RotateCcw size={15} aria-hidden="true" />放弃本页修改
          </button>
          <button type="button" className="settings-button settings-button--primary" disabled={!dirty || conflicted || locked || busy}
            onClick={() => void save()} {...effectAttributes("press_feedback")}>
            <Save size={15} aria-hidden="true" />{saving ? "正在保存" : "保存设置"}
          </button>
      </SettingsSaveStatus>
    </SettingsGroup>
    <SettingsGroup title="身份凭证">
      <IdentityCredentialExport key={personId} authenticated={personId !== null} />
    </SettingsGroup>
    <SettingsGroup title="支持与诊断">
      <SupportLogsControl key={personId} authenticated={personId !== null} />
    </SettingsGroup>
  </div>;
}
