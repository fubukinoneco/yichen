import { isTauri } from "@tauri-apps/api/core";
import { RefreshCw, RotateCcw, Save } from "lucide-react";
import { useCallback, useEffect, useId, useRef, useState } from "react";
import { effectAttributes } from "../../design/effects.js";
import { desktopUpdateRuntime, type UpdateNetworkPolicy, type UpdateNetworkSnapshot } from "../../platform/desktop-update-runtime.js";
import { settingsDiagnosticCode } from "./settings-diagnostic.js";
import { SettingsField, SettingsGroup, SettingsSaveStatus } from "./shared/settings-primitives.js";

const modes = [
  ["direct", "直连"],
  ["system", "使用系统代理"],
  ["manual", "手动代理"],
] as const;

function proxyAddressValid(value: string) {
  const match = /^https?:\/\/(?:\[[0-9a-fA-F:.]+\]|[a-zA-Z0-9.-]+):(\d{1,5})\/?$/u.exec(value);
  if (!match || Number(match[1]) < 1 || Number(match[1]) > 65535) return false;
  try {
    return new URL(value).hostname !== "";
  } catch {
    return false;
  }
}

type Runtime = Pick<typeof desktopUpdateRuntime, "network" | "saveNetwork">;
type Mode = UpdateNetworkPolicy["mode"];
type State = "loading" | "ready" | "saving" | "saved" | "busy" | "conflict" | "unknown" | "invalid" | "unavailable";

export function NetworkSettings({ personId, onPolicyMayHaveChanged, runtime = desktopUpdateRuntime }: Readonly<{
  personId: string | null;
  onPolicyMayHaveChanged?: () => void;
  runtime?: Runtime;
}>) {
  const labelId = useId();
  const [baseline, setBaseline] = useState<UpdateNetworkSnapshot | null>(null);
  const [mode, setMode] = useState<Mode | null>(null);
  const [address, setAddress] = useState("");
  const [state, setState] = useState<State>("loading");
  const generation = useRef(0);
  const writing = useRef(false);
  const enabled = personId !== null && (runtime !== desktopUpdateRuntime || isTauri());
  const proxy = address.trim().replace(/^https?:/iu, (scheme) => scheme.toLowerCase());
  const dirty = baseline !== null && mode !== null && ("inherited" in baseline || mode !== baseline.mode ||
    (baseline.mode === "manual" && baseline.proxy_url !== proxy));
  const invalid = mode === "manual" && !proxyAddressValid(proxy);
  const recheck = state === "unknown" || state === "conflict" || state === "unavailable";
  const locked = state === "saving" || state === "loading" || recheck;

  const restore = useCallback((policy: UpdateNetworkSnapshot, next: State) => {
    setBaseline(policy);
    setMode("inherited" in policy ? null : policy.mode);
    setAddress(policy.mode === "manual" ? policy.proxy_url : "");
    setState(next);
  }, []);

  const load = useCallback(async () => {
    const serial = ++generation.current;
    setState("loading");
    try {
      const current = await runtime.network();
      if (serial === generation.current) restore(current, "ready");
    } catch {
      if (serial === generation.current) setState("unavailable");
    }
  }, [restore, runtime]);

  useEffect(() => {
    if (enabled) void load();
    return () => { generation.current++; };
  }, [enabled, personId, load]);

  async function save() {
    if (!enabled || !baseline || !mode || !dirty || invalid || locked || writing.current) return;
    const serial = generation.current;
    writing.current = true;
    setState("saving");
    try {
      const policy = await runtime.saveNetwork(mode === "manual" ? { mode, proxy_url: proxy } : { mode }, baseline);
      if (serial === generation.current) {
        onPolicyMayHaveChanged?.();
        restore(policy, "saved");
      }
    } catch (error) {
      if (serial !== generation.current) return;
      const code = settingsDiagnosticCode(error);
      const next = code === "maintenance.network.preference_changed" ? "conflict"
        : code === "maintenance.managed.operation_busy" ? "busy"
        : code === "maintenance.network.proxy_invalid" ? "invalid" : "unknown";
      if (next === "conflict" || next === "unknown") onPolicyMayHaveChanged?.();
      setState(next);
    } finally {
      writing.current = false;
    }
  }

  if (!enabled) return <p className="settings-status">网络设置仅对已登录的本机用户开放。</p>;
  const status = state === "loading" ? "正在读取网络设置"
    : state === "saving" ? "正在保存"
    : state === "saved" ? "已保存，从下次检查或下载时生效。"
    : state === "busy" ? "版本维护正在进行，尚未保存。请稍后重试。"
    : state === "unknown" ? "还不能确定是否已保存。请先重新读取当前设置，不要重复提交。"
    : state === "conflict" ? "网络设置已在其他窗口更改，请重新读取。"
    : state === "unavailable" ? "无法读取本机网络设置。"
    : state === "invalid" || (invalid && proxy !== "") ? "请输入含端口的 HTTP 或 HTTPS 代理地址，不含账号、密码或路径。"
    : dirty ? "尚未保存" : "没有未保存的修改";
  return <div data-settings-dirty={dirty} data-settings-pending={state === "saving"}>
    <SettingsGroup title="网络">
      <p className="settings-status">这里只设置易辰检查版本、获取相关授权和下载更新或修复文件时的连接方式。不更改 Windows 设置，也不影响模型和浏览器。</p>
      {baseline && "inherited" in baseline
        ? <p className="settings-status">{baseline.inherited
          ? "正在使用易辰启动时的代理。地址不可用时不会自动直连。保存后改用你选择的方式。"
          : "尚未指定连接方式，当前按 Windows 的手动代理设置连接。保存后固定使用你选择的方式，不再沿用启动时的代理。"}</p> : null}
      {baseline === null ? null : <fieldset className="general-settings-fields settings-field-grid update-network-fields" disabled={locked}>
        <div className="settings-field" data-wide="true">
          <span id={labelId}>连接方式</span>
          <div className="general-settings-segments" role="group" aria-labelledby={labelId}>
            {modes.map(([value, label]) => <button type="button" key={value} className="settings-button"
              aria-pressed={mode === value} {...effectAttributes("press_feedback")}
              onClick={() => { setMode(value); setState("ready"); }}>{label}</button>)}
          </div>
        </div>
        {mode === "manual" ? <SettingsField label="代理地址" wide>
          <input type="url" value={address} autoComplete="off" spellCheck={false} maxLength={512}
            placeholder="http://127.0.0.1:7890" aria-invalid={state === "invalid" || (invalid && proxy !== "")}
            onChange={(event) => { setAddress(event.currentTarget.value); setState("ready"); }} />
        </SettingsField> : null}
        {mode === "system" ? <p className="settings-status">使用 Windows 手动设置的代理和例外列表。如果只开了自动检测或配置脚本，易辰不会改用直连，请手动选择代理或直连。系统完全没有配置代理时，使用直连。</p> : null}
      </fieldset>}
      <SettingsSaveStatus message={status} {...(recheck || state === "invalid" || (invalid && proxy !== "")
        ? { tone: "error" as const } : state === "saved" ? { tone: "success" as const } : {})}>
        {recheck ? <button type="button" className="settings-button" onClick={() => void load()}>
          <RefreshCw size={15} aria-hidden="true" />{dirty ? "放弃本页修改并重新读取" : "重新读取"}
        </button> : <>
          <button type="button" className="settings-button" disabled={locked || !dirty}
            onClick={() => baseline && restore(baseline, "ready")}><RotateCcw size={15} aria-hidden="true" />放弃本页修改</button>
          <button type="button" className="settings-button settings-button--primary" disabled={locked || !dirty || invalid || state === "invalid"}
            onClick={() => void save()}><Save size={15} aria-hidden="true" />保存设置</button>
        </>}
      </SettingsSaveStatus>
    </SettingsGroup>
  </div>;
}
