import {
  Check,
  Copy,
  LoaderCircle,
  RefreshCw,
  Shield,
  ShieldAlert,
} from "lucide-react";
import { useEffect, useState } from "react";

import { effectAttributes } from "../../design/effects.js";
import {
  type WindowsFirewallRuntimePort,
  type WindowsFirewallServiceScope,
  type WindowsFirewallStatus,
  windowsFirewallRuntime,
} from "../../platform/windows-firewall-runtime.js";
import { ServerNetworkOperationProgress } from "./server-network-operation-progress.js";

type FirewallLoadState =
  | Readonly<{ phase: "loading" }>
  | Readonly<{ phase: "ready"; value: WindowsFirewallStatus }>
  | Readonly<{ phase: "failed" }>;

type FirewallOperation = Readonly<{
  kind: "detect" | "service";
  durationSeconds: number;
  enabled: boolean | null;
}>;

const DETECTION_DURATION_SECONDS = 15;
const RULE_UPDATE_DURATION_SECONDS = 60;

export const POWERSHELL_INSTALL_URL =
  "https://learn.microsoft.com/zh-cn/powershell/scripting/install/install-powershell-on-windows";
export const POWERSHELL_INSTALL_COMMAND =
  "winget install --id Microsoft.PowerShell --source winget";

type FirewallFailure = Readonly<{
  message: string;
  needsPowerShell: boolean;
}>;

export function ServerNetworkFirewallView({
  serviceScope,
  runtime = windowsFirewallRuntime,
  initialStatus = null,
}: Readonly<{
  runtime?: WindowsFirewallRuntimePort;
  serviceScope: WindowsFirewallServiceScope;
  initialStatus?: WindowsFirewallStatus | null;
}>) {
  const [state, setState] = useState<FirewallLoadState>(() =>
    initialStatus === null
      ? { phase: "loading" }
      : { phase: "ready", value: initialStatus },
  );
  const [operation, setOperation] = useState<FirewallOperation | null>(null);
  const [error, setError] = useState<FirewallFailure | null>(null);

  useEffect(() => {
    if (initialStatus !== null) return;
    let active = true;
    void runtime.status(serviceScope).then(
      (value) => {
        if (active) setState({ phase: "ready", value });
      },
      (cause: unknown) => {
        if (active) {
          setState({ phase: "failed" });
          setError(firewallFailure(cause, "detect"));
        }
      },
    );
    return () => {
      active = false;
    };
  }, [initialStatus, runtime, serviceScope]);

  async function detectStatus() {
    if (operation !== null) return;
    setOperation({
      kind: "detect",
      durationSeconds: DETECTION_DURATION_SECONDS,
      enabled: null,
    });
    setError(null);
    try {
      setState({ phase: "ready", value: await runtime.refresh(serviceScope) });
    } catch (cause) {
      setState({ phase: "failed" });
      setError(firewallFailure(cause, "detect"));
    } finally {
      setOperation(null);
    }
  }

  async function setServiceEnabled(enabled: boolean) {
    if (state.phase !== "ready" || operation !== null) return;
    const previous = state.value;
    setOperation({
      kind: "service",
      durationSeconds: RULE_UPDATE_DURATION_SECONDS,
      enabled,
    });
    setError(null);
    setState({
      phase: "ready",
      value: {
        ...previous,
        inbound: { ...previous.inbound, enabled },
        outbound: {
          ...previous.outbound,
          enabled: enabled ? true : previous.outbound.enabled,
        },
      },
    });
    try {
      setState({
        phase: "ready",
        value: await runtime.setServiceEnabled(serviceScope, enabled),
      });
    } catch (cause) {
      setState({ phase: "ready", value: previous });
      setError(firewallFailure(cause, "service"));
    } finally {
      setOperation(null);
    }
  }

  const serviceEnabled = state.phase === "ready" && state.value.inbound.enabled;
  const splitRuleState =
    state.phase === "ready" &&
    state.value.inbound.enabled &&
    !state.value.outbound.enabled;

  return (
    <section
      className="server-network-firewall"
      aria-labelledby={`server-network-firewall-title-${serviceScope}`}
    >
      <header>
        <div>
          <h2 id={`server-network-firewall-title-${serviceScope}`}>
            Windows 防火墙
          </h2>
          <p>
            {serviceScope === "personal_device"
              ? "一个开关管理个人设备服务的入站规则与共享出站许可"
              : "一个开关管理服务器服务的入站规则与共享出站许可"}
          </p>
        </div>
        <button
          className="server-network-firewall-detect-command"
          type="button"
          disabled={operation !== null || state.phase === "loading"}
          onClick={() => void detectStatus()}
          {...effectAttributes("press_feedback")}
        >
          <RefreshCw size={15} aria-hidden="true" />
          {state.phase === "ready" ? "重新检测" : "检测状态"}
        </button>
      </header>
      {state.phase === "loading" ? (
        <div className="server-network-firewall-status" role="status">
          <LoaderCircle className="spin" size={20} aria-hidden="true" />
          正在读取启动时防火墙快照
        </div>
      ) : state.phase === "failed" ? (
        <div className="server-network-firewall-status" role="status">
          <ShieldAlert size={20} aria-hidden="true" />
          防火墙状态未知，请手动重新检测
        </div>
      ) : !state.value.supported ? (
        <div className="server-network-firewall-status" role="status">
          <ShieldAlert size={20} aria-hidden="true" />
          当前系统不支持易辰防火墙规则管理
        </div>
      ) : (
        <div className="server-network-firewall-rule-list">
          <label className="server-network-firewall-rule-row">
            <Shield size={18} aria-hidden="true" />
            <span>
              <strong>允许易辰网络连接</strong>
              <small>
                入站{state.value.inbound.enabled ? "已开放" : "已关闭"} · 出站
                {state.value.outbound.enabled ? "已开放" : "已关闭"}
                {state.value.outbound_shared
                  ? " · 出站规则由个人设备与服务器服务共享"
                  : ""}
              </small>
            </span>
            {operation?.kind === "service" ? (
              <LoaderCircle className="spin" size={16} aria-hidden="true" />
            ) : null}
            <input
              type="checkbox"
              checked={serviceEnabled}
              aria-checked={splitRuleState ? "mixed" : serviceEnabled}
              disabled={!state.value.can_manage || operation !== null}
              onChange={(event) =>
                void setServiceEnabled(event.currentTarget.checked)
              }
            />
          </label>
          {splitRuleState ? (
            <p
              className="server-network-firewall-consistency-warning"
              role="alert"
            >
              <ShieldAlert size={16} aria-hidden="true" />
              服务入站已开启但共享出站规则未开启。切换总开关可统一修复。
            </p>
          ) : null}
          {state.value.requires_elevation ? (
            <p className="server-network-firewall-elevation-note">
              更改规则时 Windows 可能要求管理员确认。
            </p>
          ) : null}
        </div>
      )}
      {error === null ? null : <FirewallErrorNotice failure={error} />}
      {operation === null ? null : (
        <ServerNetworkOperationProgress
          key={`${operation.kind}-${String(operation.enabled)}`}
          title={operationTitle(operation)}
          detail={operationDetail(operation)}
          durationSeconds={operation.durationSeconds}
        />
      )}
    </section>
  );
}

function operationTitle(operation: FirewallOperation): string {
  if (operation.kind === "detect") return "正在检测防火墙规则";
  const action = operation.enabled === true ? "开启" : "关闭";
  return `正在${action}网络规则`;
}

function operationDetail(operation: FirewallOperation): string {
  if (operation.kind === "detect") {
    return "正在读取易辰管理的有效规则，不会修改系统设置";
  }
  if (operation.enabled === true) {
    return "将创建易辰专用允许规则，Windows 可能要求管理员确认";
  }
  return "将删除易辰管理的允许规则，Windows 可能要求管理员确认";
}

export function firewallFailure(
  cause: unknown,
  operation: FirewallOperation["kind"],
): FirewallFailure {
  const detail = errorDetail(cause).toLowerCase();
  return {
    message: operationErrorMessage(cause, operation),
    needsPowerShell: detail.includes("windows.firewall.powershell_unavailable"),
  };
}

export function FirewallErrorNotice({
  failure,
}: Readonly<{ failure: FirewallFailure }>) {
  const [copyState, setCopyState] = useState<"idle" | "copied" | "failed">(
    "idle",
  );
  async function copyInstallCommand() {
    try {
      await globalThis.navigator.clipboard.writeText(
        POWERSHELL_INSTALL_COMMAND,
      );
      setCopyState("copied");
    } catch {
      setCopyState("failed");
    }
  }
  return (
    <div className="server-network-firewall-error" role="alert">
      <p>{failure.message}</p>
      {failure.needsPowerShell ? (
        <div className="server-network-firewall-install">
          <a href={POWERSHELL_INSTALL_URL} target="_blank" rel="noreferrer">
            {POWERSHELL_INSTALL_URL}
          </a>
          <div className="server-network-firewall-install-command">
            <code>{POWERSHELL_INSTALL_COMMAND}</code>
            <button
              type="button"
              aria-label={
                copyState === "copied" ? "已复制安装命令" : "复制安装命令"
              }
              title={copyState === "copied" ? "已复制安装命令" : "复制安装命令"}
              onClick={() => void copyInstallCommand()}
            >
              {copyState === "copied" ? (
                <Check size={16} aria-hidden="true" />
              ) : (
                <Copy size={16} aria-hidden="true" />
              )}
            </button>
          </div>
          <p>
            请自行安装后重启易辰。若系统没有
            winget，可使用官方页面的下载方式。易辰不会自动安装或执行此命令。
          </p>
          {copyState === "failed" ? (
            <p>复制失败，请选中上方命令复制。</p>
          ) : null}
        </div>
      ) : null}
    </div>
  );
}

function operationErrorMessage(
  cause: unknown,
  operation: FirewallOperation["kind"],
): string {
  const detail = errorDetail(cause).toLowerCase();
  const timedOut = detail.includes("timeout");
  if (detail.includes("windows.firewall.powershell_unavailable")) {
    return "未找到 PowerShell 7（pwsh.exe），无法读取 Windows 防火墙状态。请安装 PowerShell 7，并确认其在 PATH 中可用。";
  }
  if (detail.includes("windows.firewall.query_access_denied")) {
    return "Windows 拒绝读取防火墙规则，当前状态未知。这不表示规则未开启；请联系系统管理员检查访问权限。";
  }
  if (detail.includes("windows.firewall.query_command_unavailable")) {
    return "当前 PowerShell 无法使用 Windows 防火墙查询命令（NetSecurity），状态未知。请联系系统管理员检查该组件。";
  }
  if (detail.includes("operation_busy")) {
    return "另一项防火墙操作尚未结束，请稍后重试";
  }
  if (operation === "detect") {
    return timedOut
      ? "检测超时，已停止等待，请重试"
      : "无法读取 Windows 防火墙状态";
  }
  if (detail.includes("elevation_denied")) {
    return "防火墙规则未更改：未获得 Windows 管理员授权";
  }
  return timedOut
    ? "防火墙规则更新超时，状态已恢复"
    : "防火墙规则更新失败，状态已恢复";
}

function errorDetail(cause: unknown): string {
  if (!(cause instanceof Error)) return String(cause);
  const code = "code" in cause ? String(cause.code) : "";
  return `${cause.message} ${code}`;
}
