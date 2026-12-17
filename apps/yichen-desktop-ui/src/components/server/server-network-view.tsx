import { LoaderCircle, Network, RefreshCw, Save } from "lucide-react";
import { useCallback, useEffect, useRef, useState } from "react";

import { effectAttributes } from "../../design/effects.js";
import {
  type InterconnectNetworkRuntimePort,
  type InterconnectNetworkSettingsSnapshot,
  interconnectNetworkRuntime,
} from "../../platform/interconnect-network-runtime.js";
import type { ServerControlListener } from "../../platform/server-control-runtime.js";
import { ServerNetworkFirewallView } from "./server-network-firewall-view.js";
import { ServerNetworkOperationProgress } from "./server-network-operation-progress.js";

const MIN_CONFIGURABLE_PORT = 1_024;
const MAX_CONFIGURABLE_PORT = 65_535;

type NetworkSettingsState =
  | Readonly<{ phase: "loading" }>
  | Readonly<{
      phase: "ready";
      value: InterconnectNetworkSettingsSnapshot;
    }>
  | Readonly<{ phase: "failed" }>;

export function ServerNetworkView({
  serviceScope,
  runtime = interconnectNetworkRuntime,
  initialSettings = null,
  onSettingsChange,
  onSettingsApplying,
  onSettingsSettled,
  listener = null,
  onSetListenerCapacity,
}: Readonly<{
  runtime?: InterconnectNetworkRuntimePort;
  serviceScope: "personal_device" | "server";
  initialSettings?: InterconnectNetworkSettingsSnapshot | null;
  onSettingsChange?: (settings: InterconnectNetworkSettingsSnapshot) => void;
  onSettingsApplying?: () => void;
  onSettingsSettled?: () => void;
  listener?: ServerControlListener | null;
  onSetListenerCapacity?: (capacity: number) => Promise<ServerControlListener>;
}>) {
  const [state, setState] = useState<NetworkSettingsState>(() =>
    initialSettings === null
      ? { phase: "loading" }
      : { phase: "ready", value: initialSettings },
  );
  const [personalPortDraft, setPersonalPortDraft] = useState(
    () => initialSettings?.personal_device_port.toString() ?? "",
  );
  const [serverPortDraft, setServerPortDraft] = useState(
    () => initialSettings?.circle_server_port.toString() ?? "",
  );
  const [listenScope, setListenScope] = useState<InterconnectNetworkSettingsSnapshot["listen_scope"]>(
    () => initialSettings?.listen_scope ?? "all_interfaces",
  );
  const [refreshing, setRefreshing] = useState(false);
  const [saving, setSaving] = useState(false);
  const [firewallEpoch, setFirewallEpoch] = useState(0);
  const [error, setError] = useState<string | null>(null);
  const [notice, setNotice] = useState<string | null>(null);
  const onSettingsChangeRef = useRef(onSettingsChange);

  useEffect(() => {
    onSettingsChangeRef.current = onSettingsChange;
  }, [onSettingsChange]);

  const applySettings = useCallback(
    (next: InterconnectNetworkSettingsSnapshot) => {
      setState({ phase: "ready", value: next });
      setPersonalPortDraft(next.personal_device_port.toString());
      setServerPortDraft(next.circle_server_port.toString());
      setListenScope(next.listen_scope);
      onSettingsChangeRef.current?.(next);
    },
    [],
  );

  useEffect(() => {
    if (initialSettings !== null) return;
    let active = true;
    void runtime
      .status()
      .then((next) => {
        if (active) applySettings(next);
      })
      .catch(() => {
        if (active) setState({ phase: "failed" });
      });
    return () => {
      active = false;
    };
  }, [applySettings, initialSettings, runtime]);

  const settings = state.phase === "ready" ? state.value : null;
  const scopeDirty = settings !== null && listenScope !== settings.listen_scope;
  const savedPersonalPort = settings?.personal_device_port.toString() ?? "";
  const savedServerPort = settings?.circle_server_port.toString() ?? "";
  const personalPort = scopeDirty || serviceScope === "personal_device"
    ? personalPortDraft
    : savedPersonalPort;
  const serverPort = scopeDirty || serviceScope === "server"
    ? serverPortDraft
    : savedServerPort;
  const personalPortDirty = personalPort !== savedPersonalPort;
  const serverPortDirty = serverPort !== savedServerPort;
  const portDirty = personalPortDirty || serverPortDirty;
  const validation = validatePortDrafts(personalPort, serverPort);
  const canSave = settings !== null && !saving && !refreshing &&
    (scopeDirty || portDirty) && validation.result !== null &&
    !(personalPortDirty && settings.personal_device_port_locked) &&
    !(serverPortDirty && settings.circle_server_port_locked);

  function changeListenScope(next: typeof listenScope) {
    setListenScope(next);
    if (settings !== null && next === settings.listen_scope) {
      // Discard the companion draft when it stops being part of this save.
      if (serviceScope === "personal_device") {
        setServerPortDraft(savedServerPort);
      } else {
        setPersonalPortDraft(savedPersonalPort);
      }
    }
    setError(null);
    setNotice(null);
  }

  async function refresh() {
    if (refreshing || saving) return;
    setRefreshing(true);
    setError(null);
    setNotice(null);
    try {
      applySettings(await runtime.status());
    } catch {
      setError("无法读取互联网络设置");
      if (state.phase !== "ready") setState({ phase: "failed" });
    } finally {
      setRefreshing(false);
    }
  }

  async function save() {
    if (settings === null || !canSave || validation.result === null) return;
    setSaving(true);
    setError(null);
    setNotice(null);
    onSettingsApplying?.();
    try {
      applySettings(
        await runtime.update({
          expected_revision: settings.revision,
          personal_device_port: validation.result.personal,
          circle_server_port: validation.result.server,
          ...(scopeDirty ? { listen_scope: listenScope } : {}),
        }),
      );
      setFirewallEpoch((current) => current + 1);
      setNotice(
        scopeDirty ? "两项服务的监听范围已保存" : "端口已保存",
      );
    } catch (cause) {
      setError(serverNetworkErrorMessage(cause, scopeDirty));
    } finally {
      setSaving(false);
      onSettingsSettled?.();
    }
  }

  function renderPortField(
    scope: typeof serviceScope,
    current: InterconnectNetworkSettingsSnapshot,
  ) {
    const personal = scope === "personal_device";
    const locked = personal
      ? current.personal_device_port_locked
      : current.circle_server_port_locked;
    return (
      <PortField
        id={personal ? "personal-device-port" : "circle-server-port"}
        label={personal ? "个人设备端口" : "服务器端口"}
        value={personal ? personalPort : serverPort}
        disabled={saving || locked}
        locked={locked}
        onChange={(value) => {
          if (personal) {
            setPersonalPortDraft(value);
          } else {
            setServerPortDraft(value);
          }
          setError(null);
          setNotice(null);
        }}
      />
    );
  }

  return (
    <div className="server-network">
      <section
        className="interconnect-port-settings"
        aria-labelledby={`interconnect-port-settings-title-${serviceScope}`}
      >
        <header>
          <div>
            <h2 id={`interconnect-port-settings-title-${serviceScope}`}>
              {serviceScope === "personal_device" ? "个人设备端口与监听" : "服务器端口与监听"}
            </h2>
            <p>
              {serviceScope === "personal_device"
                ? "仅用于本人其他设备连接，和服务器端口相互独立"
                : "仅用于服务器成员连接，和个人设备端口相互独立"}
            </p>
          </div>
          <button
            className="icon-command"
            type="button"
            aria-label="刷新互联网络设置"
            title="刷新"
            disabled={refreshing || saving}
            onClick={() => void refresh()}
            {...effectAttributes("press_feedback")}
          >
            <RefreshCw
              className={refreshing ? "spin" : undefined}
              size={16}
              aria-hidden="true"
            />
          </button>
        </header>

        {state.phase === "loading" ? (
          <div className="interconnect-port-state" role="status">
            <LoaderCircle className="spin" size={20} aria-hidden="true" />
            正在读取网络设置
          </div>
        ) : state.phase === "failed" ? (
          <div className="interconnect-port-state" role="alert">
            <Network size={20} aria-hidden="true" />
            <span>网络设置暂不可读</span>
            <button
              type="button"
              disabled={refreshing}
              onClick={() => void refresh()}
              {...effectAttributes("press_feedback")}
            >
              重试
            </button>
          </div>
        ) : (
          <>
            <div className="interconnect-port-grid">
              {renderPortField(serviceScope, state.value)}
              <label className="interconnect-port-field">
                <span>
                  <strong>监听范围</strong>
                  <small>
                    {scopeDirty ? "更改范围时会一并检查两个端口" : "同时适用于个人设备和服务器"}
                  </small>
                </span>
                <select
                  value={listenScope}
                  disabled={saving || refreshing}
                  onChange={(event) => {
                    const value = event.currentTarget.value;
                    if (value === "all_interfaces" || value === "loopback_only") {
                      changeListenScope(value);
                    }
                  }}
                >
                  <option value="all_interfaces">所有网卡</option>
                  <option value="loopback_only">仅本机</option>
                </select>
              </label>
              {scopeDirty ? renderPortField(
                serviceScope === "personal_device" ? "server" : "personal_device",
                state.value,
              ) : null}
            </div>
            <footer className="interconnect-port-savebar">
              <span role={validation.message === null ? "status" : "alert"}>
                {validation.message ??
                  notice ??
                  (scopeDirty
                    ? (listenScope === "loopback_only"
                        ? "保存后将断开外部设备，现有防火墙规则保持不变"
                        : "保存后两项服务可在所有网卡监听")
                    : portDirty ? "端口修改尚未保存" : "当前网络设置已保存")}
              </span>
              <button
                type="button"
                disabled={!canSave}
                onClick={() => void save()}
                {...effectAttributes("press_feedback")}
              >
                {saving ? (
                  <LoaderCircle className="spin" size={16} aria-hidden="true" />
                ) : (
                  <Save size={16} aria-hidden="true" />
                )}
                {saving ? "正在保存" : "保存网络设置"}
              </button>
            </footer>
          </>
        )}
        {error === null ? null : (
          <p className="interconnect-port-error" role="alert">
            {error}
          </p>
        )}
      </section>

      {serviceScope === "server" &&
      listener !== null &&
      onSetListenerCapacity !== undefined ? (
        <ServerListenerCapacityView
          listener={listener}
          onSave={onSetListenerCapacity}
        />
      ) : null}
      {!saving && (state.phase === "ready" && state.value.listen_scope === "all_interfaces" ? (
        <ServerNetworkFirewallView
          serviceScope={serviceScope}
          key={`${state.value.revision}-${firewallEpoch}`}
        />
      ) : (
        <section className="interconnect-port-settings">
          <header><h2>Windows 防火墙</h2></header>
          <p>{state.phase === "ready" ? "仅本机监听不查询或更改防火墙规则。" : "等待读取监听范围"}</p>
        </section>
      ))}
      {saving ? (
        <ServerNetworkOperationProgress
          title="正在保存互联网络设置"
          detail="将停止受影响的监听、更新邀请并恢复原有开放状态；失败时自动回滚"
          durationSeconds={60}
        />
      ) : null}
    </div>
  );
}

export function ServerListenerCapacityView({
  listener,
  onSave,
}: Readonly<{
  listener: ServerControlListener;
  onSave: (capacity: number) => Promise<ServerControlListener>;
}>) {
  const [draft, setDraft] = useState(() =>
    listener.connection_capacity.toString(),
  );
  const [saving, setSaving] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [notice, setNotice] = useState<string | null>(null);
  const saveContext = useRef({ active: true, inFlight: false, onSave });
  const parsed = parseServerListenerCapacity(draft);
  const dirty = draft !== listener.connection_capacity.toString();

  useEffect(() => {
    setDraft(listener.connection_capacity.toString());
  }, [listener.connection_capacity]);

  useEffect(() => {
    const context = { active: true, inFlight: false, onSave };
    saveContext.current = context;
    setSaving(false);
    setError(null);
    setNotice(null);
    return () => {
      context.active = false;
    };
  }, [onSave]);

  async function save() {
    const context = saveContext.current;
    if (
      !context.active ||
      context.onSave !== onSave ||
      context.inFlight ||
      !dirty ||
      parsed === null
    )
      return;
    context.inFlight = true;
    setSaving(true);
    setError(null);
    setNotice(null);
    try {
      const next = await onSave(parsed);
      if (!context.active || saveContext.current !== context) return;
      setDraft(next.connection_capacity.toString());
      setNotice("连接容量已保存");
    } catch (cause) {
      if (context.active && saveContext.current === context) {
        setError(serverListenerCapacityErrorMessage(cause));
      }
    } finally {
      context.inFlight = false;
      if (context.active && saveContext.current === context) setSaving(false);
    }
  }

  return (
    <section
      className="interconnect-port-settings"
      aria-labelledby="server-listener-capacity-title"
    >
      <header>
        <h2 id="server-listener-capacity-title">监听容量</h2>
      </header>
      <label
        className="interconnect-port-field"
        htmlFor="server-listener-capacity"
      >
        <span>
          <strong>并行连接上限</strong>
          <small id="server-listener-capacity-range">1-128</small>
        </span>
        <input
          id="server-listener-capacity"
          type="number"
          inputMode="numeric"
          min={1}
          max={128}
          step={1}
          value={draft}
          disabled={saving}
          aria-describedby="server-listener-capacity-range"
          aria-invalid={parsed === null}
          onChange={(event) => {
            setDraft(event.currentTarget.value);
            setError(null);
            setNotice(null);
          }}
        />
      </label>
      <dl className="server-listener-metrics">
        <div>
          <dt>处理中连接</dt>
          <dd>{listener.active_connections}</dd>
        </div>
        <div>
          <dt>容量拒绝累计</dt>
          <dd>{listener.rejected_connections}</dd>
        </div>
        <div>
          <dt>线程创建失败累计</dt>
          <dd>{listener.worker_spawn_failures}</dd>
        </div>
      </dl>
      <footer className="interconnect-port-savebar">
        <span role={parsed === null ? "alert" : "status"}>
          {parsed === null
            ? "连接容量必须是 1-128 之间的整数"
            : (notice ?? (dirty ? "连接容量尚未保存" : "连接容量已保存"))}
        </span>
        <button
          type="button"
          disabled={saving || !dirty || parsed === null}
          onClick={() => void save()}
          {...effectAttributes("press_feedback")}
        >
          {saving ? (
            <LoaderCircle className="spin" size={16} aria-hidden="true" />
          ) : (
            <Save size={16} aria-hidden="true" />
          )}
          {saving ? "正在保存" : "保存容量"}
        </button>
      </footer>
      {error === null ? null : (
        <p className="interconnect-port-error" role="alert">
          {error}
        </p>
      )}
    </section>
  );
}

export function parseServerListenerCapacity(draft: string): number | null {
  if (!/^\d{1,3}$/.test(draft)) return null;
  const value = Number(draft);
  return Number.isSafeInteger(value) && value >= 1 && value <= 128
    ? value
    : null;
}

export function serverListenerCapacityErrorMessage(cause: unknown): string {
  const code = networkSettingsErrorDetail(cause);
  if (code.includes("listener_capacity_invalid"))
    return "连接容量必须是 1-128 之间的整数";
  if (code.includes("listener_capacity_preference_invalid"))
    return "连接容量设置文件不可读，请检查服务器配置目录";
  if (code.includes("listener_capacity_preference_unavailable"))
    return "连接容量设置无法写入，请检查服务器配置目录权限";
  if (
    code.includes("session_changed") ||
    code.includes("context_changed") ||
    code.includes("not_authenticated") ||
    code.includes("identity.authentication_required")
  )
    return "当前身份或服务器已改变，请重新打开服务器管理";
  if (
    code.includes("owner_required") ||
    code.includes("owner_authorization_failed") ||
    code.includes("owner_authentication_required")
  )
    return "仅服务器所有者可以修改连接容量";
  return "连接容量保存失败";
}

function PortField({
  id,
  label,
  value,
  disabled,
  locked,
  onChange,
}: Readonly<{
  id: string;
  label: string;
  value: string;
  disabled: boolean;
  locked: boolean;
  onChange: (value: string) => void;
}>) {
  const descriptionId = `${id}-description`;
  return (
    <label className="interconnect-port-field" htmlFor={id}>
      <span>
        <strong>{label}</strong>
        <small id={descriptionId}>
          {locked ? "服务运行中或配置已固定" : "可用范围 1024-65535"}
        </small>
      </span>
      <input
        id={id}
        type="number"
        inputMode="numeric"
        min={MIN_CONFIGURABLE_PORT}
        max={MAX_CONFIGURABLE_PORT}
        step={1}
        value={value}
        disabled={disabled}
        aria-describedby={descriptionId}
        onChange={(event) => onChange(event.currentTarget.value)}
      />
    </label>
  );
}

function validatePortDrafts(
  personalDraft: string,
  serverDraft: string,
): Readonly<{
  result: Readonly<{ personal: number; server: number }> | null;
  message: string | null;
}> {
  const personal = parsePort(personalDraft);
  const server = parsePort(serverDraft);
  if (personal === null || server === null) {
    return {
      result: null,
      message: "端口必须是 1024-65535 之间的整数",
    };
  }
  if (personal === server) {
    return { result: null, message: "个人设备端口和服务器端口不能相同" };
  }
  return { result: { personal, server }, message: null };
}

function parsePort(value: string): number | null {
  if (!/^\d{1,5}$/.test(value)) return null;
  const parsed = Number(value);
  return Number.isSafeInteger(parsed) &&
    parsed >= MIN_CONFIGURABLE_PORT &&
    parsed <= MAX_CONFIGURABLE_PORT
    ? parsed
    : null;
}

export function serverNetworkErrorMessage(
  cause: unknown,
  scopeChanged = false,
): string {
  const code = networkSettingsErrorDetail(cause);
  if (code.includes("revision_conflict")) {
    return "网络设置已在其他窗口改变，请刷新后重试";
  }
  if (code.includes("port_conflict")) {
    return "个人设备端口和服务器端口不能相同";
  }
  if (code.includes("personal_port_locked")) {
    return "个人设备监听正在切换端口，请稍后重试";
  }
  if (code.includes("server_port_locked")) {
    return "服务器监听正在切换端口，请稍后重试";
  }
  if (code.includes("port_unavailable")) {
    return scopeChanged
      ? "端口被占用或被 Windows 保留，请检查个人设备和服务器的两个端口"
      : "所选端口已被占用或被 Windows 保留，请更换端口";
  }
  if (code.includes("license_candidate_update_failed")) {
    return "服务器邀请地址更新失败，网络设置已回滚";
  }
  if (code.includes("listener_restart_failed")) {
    return "新设置下无法恢复原有监听，网络设置已回滚";
  }
  if (code.includes("rollback_failed")) {
    return "网络切换和自动回滚均失败，请先恢复网络设置";
  }
  if (code.includes("network.busy")) {
    return "互联配置正在被其他操作使用，请稍后重试";
  }
  if (code.includes("elevation_denied")) {
    return "未获得 Windows 管理员授权，端口未保存";
  }
  if (
    code.includes("firewall.apply_timeout") ||
    code.includes("update_timeout")
  ) {
    return "关闭旧端口防火墙规则超时，端口未保存";
  }
  if (
    code.includes("firewall.apply_failed") ||
    code.includes("firewall.operation_unavailable")
  ) {
    return "无法关闭旧端口防火墙规则，端口未保存";
  }
  if (code.includes("firewall.operation_busy")) {
    return "另一项防火墙操作尚未结束，端口未保存";
  }
  return "互联网络设置保存失败";
}

function networkSettingsErrorDetail(cause: unknown): string {
  if (!(cause instanceof Error)) return String(cause);
  const stableCode = "code" in cause ? String(cause.code) : "";
  return `${cause.message} ${stableCode}`;
}
