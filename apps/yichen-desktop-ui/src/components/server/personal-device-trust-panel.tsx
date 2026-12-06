import {
  Check,
  Laptop,
  LoaderCircle,
  RefreshCw,
  ShieldCheck,
  ShieldX,
  Trash2,
  X,
} from "lucide-react";
import { useCallback, useEffect, useState } from "react";

import type { PersonalDeviceTrustSnapshot } from "../../../../../.tmp/yichen-contracts/index.js";
import { effectAttributes } from "../../design/effects.js";
import type { PersonalDeviceControlRuntimePort } from "../../platform/personal-device-control-runtime.js";

type TrustLoadState =
  | Readonly<{ phase: "loading" }>
  | Readonly<{ phase: "ready"; value: Readonly<PersonalDeviceTrustSnapshot> }>
  | Readonly<{ phase: "failed" }>;

export function PersonalDeviceTrustPanel({
  enabled,
  runtime,
  onWorkspaceDirectoryRefresh,
}: Readonly<{
  enabled: boolean;
  runtime: PersonalDeviceControlRuntimePort;
  onWorkspaceDirectoryRefresh?: (workspaceId: string) => Promise<void>;
}>) {
  const [state, setState] = useState<TrustLoadState>({ phase: "loading" });
  const [operation, setOperation] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);

  const refresh = useCallback(async () => {
    if (!enabled) return;
    setState({ phase: "loading" });
    setError(null);
    try {
      setState({ phase: "ready", value: await runtime.trustSnapshot() });
    } catch {
      setState({ phase: "failed" });
      setError("无法读取个人设备确认记录");
    }
  }, [enabled, runtime]);

  useEffect(() => {
    if (!enabled) return;
    void refresh();
  }, [enabled, refresh]);

  async function decide(applicationId: string, approve: boolean) {
    if (operation !== null || state.phase !== "ready") return;
    const application = state.value.applications.find(
      (candidate) => candidate.application_id === applicationId,
    );
    setOperation(`${approve ? "approve" : "reject"}:${applicationId}`);
    setError(null);
    try {
      const next = approve
        ? await runtime.approveApplication(applicationId)
        : await runtime.rejectApplication(applicationId);
      setState({ phase: "ready", value: next });
      if (approve && application !== undefined) {
        await onWorkspaceDirectoryRefresh?.(application.workspace_id);
      }
    } catch {
      setError(approve ? "无法批准这台设备" : "无法拒绝这台设备");
    } finally {
      setOperation(null);
    }
  }

  async function revoke(deviceId: string) {
    if (operation !== null || state.phase !== "ready") return;
    const device = state.value.trusted_devices.find(
      (candidate) => candidate.device_id === deviceId,
    );
    if (device?.can_revoke !== true) return;
    setOperation(`revoke:${deviceId}`);
    setError(null);
    try {
      setState({
        phase: "ready",
        value: await runtime.revokeTrustedDevice(deviceId),
      });
      if (device !== undefined) {
        await onWorkspaceDirectoryRefresh?.(device.workspace_id);
      }
    } catch {
      setError("无法撤销这台设备的个人工作区许可");
    } finally {
      setOperation(null);
    }
  }

  if (!enabled) {
    return (
      <section className="server-control-panel personal-device-trust-panel">
        <header className="server-service-heading">
          <div>
            <h2>设备确认与互信</h2>
            <p>开启个人设备连接后管理本人设备申请</p>
          </div>
        </header>
        <p className="server-service-note">
          个人设备连接关闭时不会接受新申请，既有互信证明仍保存在本机。
        </p>
      </section>
    );
  }

  return (
    <section className="server-control-panel personal-device-trust-panel">
      <header className="server-service-heading">
        <div>
          <h2>设备确认与互信</h2>
          <p>仅确认是否为本人的另一台设备，不使用服务器角色或申请表</p>
        </div>
        <button
          className="icon-command"
          type="button"
          aria-label="刷新个人设备确认记录"
          title="刷新"
          disabled={state.phase === "loading" || operation !== null}
          onClick={() => void refresh()}
          {...effectAttributes("press_feedback")}
        >
          <RefreshCw
            size={16}
            className={state.phase === "loading" ? "spin" : undefined}
            aria-hidden="true"
          />
        </button>
      </header>

      {state.phase === "loading" ? (
        <p className="server-service-note">
          <LoaderCircle className="spin" size={14} aria-hidden="true" />
          正在读取设备互信记录
        </p>
      ) : state.phase === "failed" ? (
        <p className="server-service-note">个人设备互信记录暂不可读</p>
      ) : (
        <div className="personal-device-trust-sections">
          <section aria-labelledby="personal-device-applications-title">
            <header className="personal-device-trust-subheading">
              <h3 id="personal-device-applications-title">待确认设备</h3>
              <span>{state.value.applications.length}</span>
            </header>
            {state.value.applications.length === 0 ? (
              <p className="server-service-note">当前没有等待确认的本人设备</p>
            ) : (
              <div className="server-application-list">
                {state.value.applications.map((application) => (
                  <article
                    className="server-application-row"
                    key={application.application_id}
                  >
                    <header>
                      <Laptop size={18} aria-hidden="true" />
                      <span>
                        <strong>{application.device_name}</strong>
                        <small>
                          {application.workspace_display_name} ·{" "}
                          {shortId(application.device_id)}
                        </small>
                      </span>
                      <small>
                        {application.status === "rejected"
                          ? "已拒绝"
                          : "待确认"}
                      </small>
                    </header>
                    <footer>
                      <button
                        className="secondary-command"
                        type="button"
                        disabled={operation !== null}
                        onClick={() =>
                          void decide(application.application_id, false)
                        }
                        {...effectAttributes("press_feedback")}
                      >
                        <X size={14} aria-hidden="true" />
                        拒绝
                      </button>
                      <button
                        className="primary-command"
                        type="button"
                        disabled={operation !== null}
                        onClick={() =>
                          void decide(application.application_id, true)
                        }
                        {...effectAttributes("press_feedback")}
                      >
                        <Check size={14} aria-hidden="true" />
                        确认是本人设备
                      </button>
                    </footer>
                  </article>
                ))}
              </div>
            )}
          </section>

          <section aria-labelledby="personal-trusted-devices-title">
            <header className="personal-device-trust-subheading">
              <h3 id="personal-trusted-devices-title">已信任设备</h3>
              <span>{state.value.trusted_devices.length}</span>
            </header>
            <div className="server-device-list">
              {state.value.trusted_devices.map((device) => (
                <div key={device.device_id}>
                  <span>
                    <strong>{device.device_name}</strong>
                    <small>
                      {device.workspace_display_name} ·{" "}
                      {shortId(device.device_id)}
                    </small>
                  </span>
                  <span className="server-device-actions">
                    {device.is_current_device || device.is_trust_root ? (
                      <small>
                        <ShieldCheck size={13} aria-hidden="true" />
                        {device.is_current_device && device.is_trust_root
                          ? "本机 · 信任根"
                          : device.is_current_device
                            ? "本机"
                            : "信任根"}
                      </small>
                    ) : device.can_revoke ? (
                      <button
                        className="icon-command"
                        type="button"
                        aria-label={`撤销 ${device.device_name}`}
                        title="撤销个人设备许可"
                        disabled={operation !== null}
                        onClick={() => void revoke(device.device_id)}
                        {...effectAttributes("press_feedback")}
                      >
                        <Trash2 size={15} aria-hidden="true" />
                      </button>
                    ) : null}
                  </span>
                </div>
              ))}
            </div>
          </section>
        </div>
      )}

      {error === null ? null : (
        <p className="server-inline-error" role="alert">
          <ShieldX size={14} aria-hidden="true" />
          {error}
        </p>
      )}
    </section>
  );
}

function shortId(value: string): string {
  return value.length <= 12 ? value : `${value.slice(0, 6)}…${value.slice(-4)}`;
}
