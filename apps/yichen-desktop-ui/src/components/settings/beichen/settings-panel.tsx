import { LoaderCircle } from "lucide-react";
import { useEffect, useMemo, useRef, useState } from "react";
import { createPortal } from "react-dom";
import { resolveColorScheme } from "../../../design/color-themes.js";
import type { VisualPreferences } from "../../../design/visual-preferences.js";
import type { InteractivePluginRuntime } from "../../../platform/interactive-plugin-runtime.js";
import {
  beichenGovernanceBridgeFailure,
  beichenGovernanceBridgeOrigin,
  beichenGovernanceBridgeReady,
  decodeBeichenGovernanceBridgeRequest,
  dispatchBeichenGovernanceBridgeRequest,
} from "../../../platform/beichen-governance-runtime.js";
import {
  beichenRuntime,
  stableBeichenErrorCode,
} from "../../../platform/beichen-runtime.js";
import {
  decodeXingshiFormalBridgeRequest,
  dispatchXingshiFormalBridgeRequest,
  type XingshiFormalDisplayScope,
  xingshiFormalBridgeFailure,
  xingshiFormalBridgeOrigin,
  xingshiFormalBridgeReady,
} from "../../../platform/xingshi-formal-runtime.js";
import { LocalConfirmationLayer } from "../../../ui/confirmation-layer.js";
import { useBeichenAppearanceSync } from "./appearance-sync.js";
import { useEmbeddedBridge } from "./embedded-bridge.js";
import { useExternalChannelPluginPresentation } from "./external-channel-plugins.js";
import { withPersonaAppearanceRefresh } from "./persona-appearance-refresh.js";
import { BeichenRepairStatus } from "./repair-panel.js";
import { beichenRuntimeFailureMessage } from "./runtime-labels.js";
import {
  BeichenLoadingStatus,
  BeichenUnavailableStatus,
} from "./runtime-status.js";
import {
  type BeichenSettingsState,
  watchBeichenSettingsFrontend,
} from "./settings-readiness.js";
import {
  type RegisterBeichenSettingsLeaveGuard,
  useBeichenSettingsLeaveGuard,
} from "./settings-leave.js";
import { BeichenSettingsToolbar } from "./settings-toolbar.js";
import "./maintenance-menu.css";
import {
  beichenSettingsBridgeFailure,
  beichenSettingsBridgeOrigin,
  beichenSettingsBridgeReady,
  decodeBeichenSettingsBridgeRequest,
  dispatchBeichenSettingsBridgeRequest,
} from "../../../platform/beichen-settings-runtime.js";

const settingsBridge = {
  origin: beichenSettingsBridgeOrigin,
  decode: decodeBeichenSettingsBridgeRequest,
  dispatch: dispatchBeichenSettingsBridgeRequest,
  failure: beichenSettingsBridgeFailure,
  ready: beichenSettingsBridgeReady,
  busyCode: "beichen.settings.bridge.request_in_flight",
};

const formalBridge = {
  origin: xingshiFormalBridgeOrigin,
  decode: decodeXingshiFormalBridgeRequest,
  dispatch: dispatchXingshiFormalBridgeRequest,
  failure: xingshiFormalBridgeFailure,
  ready: xingshiFormalBridgeReady,
  busyCode: "xingshi.formal.bridge.request_in_flight",
};
const governanceBridge = {
  origin: beichenGovernanceBridgeOrigin,
  decode: decodeBeichenGovernanceBridgeRequest,
  dispatch: dispatchBeichenGovernanceBridgeRequest,
  failure: beichenGovernanceBridgeFailure,
  ready: beichenGovernanceBridgeReady,
  busyCode: "beichen.governance.bridge.request_in_flight",
};

function forgeSettingsUrl(frontendUrl: string, view: "model-chat" | "model-external-cli"): string {
  const url = new URL(frontendUrl);
  url.pathname = "/channels";
  url.searchParams.set("v3", view);
  return url.href;
}

export function BeichenSettingsPanel({
  personId,
  personalWorkspaceId,
  visualPreferences,
  loadFrontend,
  onRefreshAppearance,
  toolbarTarget,
  onRegisterLeaveGuard,
  pluginRuntime,
  openChatChannels = false,
  openExternalCli = false,
}: Readonly<{
  personId: string | null;
  personalWorkspaceId: string | null;
  visualPreferences: VisualPreferences;
  loadFrontend: () => Promise<string>;
  onRefreshAppearance: () => Promise<void> | void;
  toolbarTarget: HTMLElement | null;
  onRegisterLeaveGuard?: RegisterBeichenSettingsLeaveGuard;
  pluginRuntime?: InteractivePluginRuntime;
  openChatChannels?: boolean;
  openExternalCli?: boolean;
}>) {
  const [attempt, setAttempt] = useState(0);
  const [state, setState] = useState<BeichenSettingsState>({
    kind: "checking",
  });
  const [restartState, setRestartState] = useState<
    "idle" | "restarting" | "completed" | "failed"
  >("idle");
  const [restartErrorCode, setRestartErrorCode] = useState<string | null>(null);
  const iframeRef = useRef<HTMLIFrameElement>(null);
  const readinessScope = useRef({ personId, personalWorkspaceId });
  const operationInFlight = useRef(false);
  const [operationBusy, setOperationBusy] = useState(false);

  function beginBeichenOperation(): boolean {
    if (operationInFlight.current) return false;
    operationInFlight.current = true;
    setOperationBusy(true);
    return true;
  }

  function finishBeichenOperation() {
    operationInFlight.current = false;
    setOperationBusy(false);
  }

  async function restartBeichen() {
    if (!beginBeichenOperation()) return;
    setRestartState("restarting");
    setRestartErrorCode(null);
    try {
      await beichenRuntime.restart();
      setRestartState("completed");
    } catch (error: unknown) {
      setRestartState("failed");
      setRestartErrorCode(
        stableBeichenErrorCode(error, "beichen.restart_failed"),
      );
    } finally {
      setAttempt((value) => value + 1);
      finishBeichenOperation();
    }
  }

  async function startRepairMode() {
    if (!beginBeichenOperation()) return;
    try {
      await beichenRuntime.restart("repair");
      setAttempt((value) => value + 1);
    } finally {
      finishBeichenOperation();
    }
  }

  function retryBeichen() {
    const status = "status" in state ? state.status : null;
    if (
      state.kind === "status_failed" ||
      status?.phase === "inactive" ||
      status?.phase === "failed"
    ) {
      void restartBeichen();
      return;
    }
    setAttempt((value) => value + 1);
  }

  useEffect(() => {
    void attempt;
    readinessScope.current = { personId, personalWorkspaceId };
    let active = true;
    let cancelPause: (() => void) | null = null;
    const pause = (delayMs: number) =>
      new Promise<void>((resolve) => {
        const timer = window.setTimeout(() => {
          cancelPause = null;
          resolve();
        }, delayMs);
        cancelPause = () => {
          window.clearTimeout(timer);
          resolve();
        };
      });
    void watchBeichenSettingsFrontend(personId, {
      readStatus: () => beichenRuntime.runtimeStatus(),
      loadFrontend,
      isCurrent: () => active,
      publish: setState,
      pause,
      now: Date.now,
    });
    return () => {
      active = false;
      cancelPause?.();
    };
  }, [attempt, loadFrontend, personId, personalWorkspaceId]);

  const readyStatus = state.kind === "ready" && state.status.person_id === personId
    && personId !== null && personalWorkspaceId !== null
    && readinessScope.current.personId === personId && readinessScope.current.personalWorkspaceId === personalWorkspaceId ? state : null;
  const bridgeUrl = readyStatus === null ? null : openExternalCli ? forgeSettingsUrl(readyStatus.url, "model-external-cli")
    : openChatChannels ? forgeSettingsUrl(readyStatus.url, "model-chat") : readyStatus.url;
  const publishAppearance = useBeichenAppearanceSync(
    iframeRef,
    bridgeUrl,
    visualPreferences,
  );
  const displayScope = useMemo<XingshiFormalDisplayScope | null>(() =>
    readyStatus !== null && personId !== null && personalWorkspaceId !== null
    && readyStatus.status.identity_epoch !== null && readyStatus.status.worker_generation !== null ? {
      person_id: personId,
      personal_workspace_id: personalWorkspaceId,
      identity_epoch: readyStatus.status.identity_epoch,
      worker_generation: readyStatus.status.worker_generation,
    } : null, [readyStatus, personId, personalWorkspaceId]);
  const scopedFormalBridge = useMemo(() => ({
    ...formalBridge,
    ready: () => xingshiFormalBridgeReady(displayScope ?? undefined),
  }), [displayScope]);
  const channelPlugins = useExternalChannelPluginPresentation(iframeRef, bridgeUrl,
    displayScope === null ? null : JSON.stringify(displayScope), pluginRuntime);
  const leave = useBeichenSettingsLeaveGuard(iframeRef, bridgeUrl, displayScope, onRegisterLeaveGuard);
  const refreshAppearanceRef = useRef({
    personId,
    bridgeUrl,
    onRefreshAppearance,
  });
  refreshAppearanceRef.current = { personId, bridgeUrl, onRefreshAppearance };
  const appearanceBridge = useMemo(() => {
    const scope = { active: false, personId, url: bridgeUrl };
    return {
      scope,
      protocol: {
        ...governanceBridge,
        dispatch: withPersonaAppearanceRefresh(
          dispatchBeichenGovernanceBridgeRequest,
          () => refreshAppearanceRef.current.onRefreshAppearance(),
          () =>
            scope.active &&
            scope.personId !== null &&
            scope.url !== null &&
            refreshAppearanceRef.current.personId === scope.personId &&
            refreshAppearanceRef.current.bridgeUrl === scope.url,
        ),
      },
    };
  }, [bridgeUrl, personId]);
  useEffect(() => {
    appearanceBridge.scope.active = true;
    return () => {
      appearanceBridge.scope.active = false;
    };
  }, [appearanceBridge]);
  const publishFormalReady = useEmbeddedBridge(
    iframeRef,
    bridgeUrl,
    scopedFormalBridge,
  );
  const publishGovernanceReady = useEmbeddedBridge(
    iframeRef,
    bridgeUrl,
    appearanceBridge.protocol,
  );
  const publishSettingsReady = useEmbeddedBridge(
    iframeRef,
    bridgeUrl,
    settingsBridge,
  );
  const publishEmbeddedBridgeReady = () => {
    publishFormalReady();
    publishGovernanceReady();
    publishSettingsReady();
    publishAppearance();
  };

  useEffect(() => {
    const frame = iframeRef.current;
    if (!frame || bridgeUrl === null) return;
    let intersecting = frame.getClientRects().length > 0;
    const publish = () => frame.contentWindow?.postMessage({
      source: "yichen.desktop.xingshi_formal", version: 1,
      presentation_visible: intersecting && !document.hidden,
    }, xingshiFormalBridgeOrigin(bridgeUrl));
    const observer = typeof IntersectionObserver === "undefined" ? null : new IntersectionObserver(entries => {
      intersecting = entries.some(entry => entry.target === frame && entry.isIntersecting);
      publish();
    });
    observer?.observe(frame);
    frame.addEventListener("load", publish);
    document.addEventListener("visibilitychange", publish);
    publish();
    return () => {
      observer?.disconnect();
      frame.removeEventListener("load", publish);
      document.removeEventListener("visibilitychange", publish);
    };
  }, [bridgeUrl]);

  if (state.kind === "checking") {
    return (
      <div className="beichen-settings-status" role="status">
        <LoaderCircle size={20} className="spin" aria-hidden="true" />
        正在读取北辰中枢启动阶段
      </div>
    );
  }
  if (state.kind === "status_failed") {
    return (
      <BeichenUnavailableStatus
        message={state.message}
        stage="status_unavailable"
        diagnosticCode={state.code}
        restartState={restartState}
        restartErrorCode={restartErrorCode}
        disabled={operationBusy}
        onRetry={retryBeichen}
        onRestart={() => void restartBeichen()}
        onRepair={startRepairMode}
      />
    );
  }
  if (state.kind === "identity_wait") {
    if (personId !== null && state.timedOut) {
      return (
        <BeichenUnavailableStatus
          message="北辰中枢设置与当前登录身份不匹配。请确认账号和工作区后再打开。"
          stage={state.status.phase}
          diagnosticCode={
            state.status.diagnostic_code ?? "beichen.identity_changed"
          }
          restartState={restartState}
          restartErrorCode={restartErrorCode}
          disabled={operationBusy}
          onRetry={retryBeichen}
          onRestart={() => void restartBeichen()}
          onRepair={startRepairMode}
        />
      );
    }
    return (
      <BeichenLoadingStatus
        status={state.status}
        label="正在为当前登录身份加载北辰中枢设置…"
      />
    );
  }
  if (state.kind === "frontend_loading") {
    return (
      <BeichenLoadingStatus
        status={state.status}
        label="正在打开北辰中枢设置页面"
      />
    );
  }
  if (state.kind === "runtime") {
    if (state.status.phase === "repair_ready") {
      return (
        <BeichenRepairStatus
          key={`${state.status.incident?.incident_id ?? "repair"}:${state.status.worker_generation ?? "worker"}`}
          status={state.status}
          restartState={restartState}
          restartErrorCode={restartErrorCode}
          disabled={operationBusy}
          onRefresh={() => setAttempt((value) => value + 1)}
          onRestart={() => void restartBeichen()}
        />
      );
    }
    if (state.status.phase === "inactive" || state.status.phase === "failed") {
      return (
        <BeichenUnavailableStatus
          message={beichenRuntimeFailureMessage(state.status)}
          stage={state.status.phase}
          diagnosticCode={
            state.status.diagnostic_code ??
            state.status.incident?.diagnostic_code ??
            "beichen.runtime_unavailable"
          }
          restartState={restartState}
          restartErrorCode={restartErrorCode}
          disabled={operationBusy}
          onRetry={retryBeichen}
          onRestart={() => void restartBeichen()}
          onRepair={startRepairMode}
        />
      );
    }
    return <BeichenLoadingStatus status={state.status} />;
  }
  if (state.kind === "frontend_failed") {
    return (
      <BeichenUnavailableStatus
        message={state.message}
        stage={state.status.phase}
        diagnosticCode={state.code}
        restartState={restartState}
        restartErrorCode={restartErrorCode}
        disabled={operationBusy}
        onRetry={retryBeichen}
        onRestart={() => void restartBeichen()}
        onRepair={startRepairMode}
      />
    );
  }
  if (readyStatus === null || bridgeUrl === null) {
    return <BeichenLoadingStatus status={state.status} label="正在为当前登录身份加载北辰中枢设置…" />;
  }
  return (
    <section className="beichen-settings-panel" aria-label="北辰中枢设置">
      {toolbarTarget === null
        ? null
        : createPortal(
            <BeichenSettingsToolbar
              restartState={restartState}
              restartErrorCode={restartErrorCode}
              busy={operationBusy}
              onRestart={() => void restartBeichen()}
              onRepair={startRepairMode}
              onRepairCompleted={() => setAttempt((value) => value + 1)}
            />,
            toolbarTarget,
          )}
      <iframe
        key={JSON.stringify([personId, personalWorkspaceId, state.status.identity_epoch, state.status.worker_generation, bridgeUrl])}
        ref={iframeRef}
        className="beichen-settings-frame"
        title="北辰中枢设置"
        src={bridgeUrl}
        style={{ colorScheme: resolveColorScheme(visualPreferences) }}
        onLoad={publishEmbeddedBridgeReady}
        sandbox="allow-scripts allow-same-origin allow-forms allow-modals allow-downloads"
        referrerPolicy="no-referrer"
      />
      {channelPlugins.dialog}
      {leave.notice === null ? null : (
        <p className="settings-status beichen-settings-leave-notice" role="alert">{leave.notice}</p>
      )}
      {leave.confirmation === null ? null : (
        <LocalConfirmationLayer
          model={{
            risk: "consequential",
            title: "离开北辰中枢设置？",
            summary: "离开会放弃此页未保存的修改，不会撤销已提交的操作。",
            details: [],
            cancelLabel: "留下",
            confirmLabel: "放弃并离开",
          }}
          busy={false}
          error={null}
          onCancel={() => leave.confirmation?.(false)}
          onConfirm={() => leave.confirmation?.(true)}
        />
      )}
    </section>
  );
}
