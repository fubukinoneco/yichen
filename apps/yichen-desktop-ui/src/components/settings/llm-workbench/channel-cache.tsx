import { LoaderCircle, RefreshCw } from "lucide-react";
import { useEffect, useRef, useState } from "react";
import type { WorkbenchChannelCacheRuntime, WorkbenchChannelCacheStatus } from "../../../platform/llm-workbench-channel-cache.js";
import { settingsDiagnosticCode } from "../settings-diagnostic.js";
import { SettingsGroup, SettingsSaveStatus } from "../shared/settings-primitives.js";
import { LlmSettingsNotice } from "./shared.js";

type Notice = Readonly<{ kind: "error" | "success"; text: string; code?: string | null }>;
const formatTime = new Intl.DateTimeFormat("zh-CN", { dateStyle: "short", timeStyle: "medium" });

export function ChannelCacheSettings({ runtime, readToken, disabled, onRefreshState, onRefreshed }: Readonly<{
  runtime: WorkbenchChannelCacheRuntime;
  readToken: number;
  disabled: boolean;
  onRefreshState: (refreshing: boolean) => void;
  onRefreshed: () => void;
}>) {
  const [snapshot, setSnapshot] = useState<WorkbenchChannelCacheStatus | null>(null);
  const [loading, setLoading] = useState(true);
  const [statusAttempt, setStatusAttempt] = useState(0);
  const [refreshing, setRefreshing] = useState(false);
  const [reconcile, setReconcile] = useState(false);
  const [notice, setNotice] = useState<Notice | null>(null);
  const live = useRef(false);
  const inFlight = useRef(false);
  const readEpoch = useRef(0);

  useEffect(() => {
    live.current = true;
    return () => { live.current = false; };
  }, []);
  useEffect(() => {
    if (inFlight.current) return;
    const epoch = ++readEpoch.current;
    setLoading(true);
    void runtime.status().then((next) => {
      if (!live.current || epoch !== readEpoch.current) return;
      setSnapshot(next);
      setReconcile(false);
      setNotice(null);
    }, (cause) => {
      if (live.current && epoch === readEpoch.current) setNotice({ kind: "error", text: "无法读取渠道快照状态。", code: settingsDiagnosticCode(cause) });
    }).finally(() => { if (live.current && epoch === readEpoch.current) setLoading(false); });
    return () => { readEpoch.current += 1; };
  }, [runtime, readToken, statusAttempt]);

  async function refresh() {
    if (loading || disabled || refreshing || reconcile || inFlight.current || snapshot?.status === "recovering") return;
    inFlight.current = true;
    setRefreshing(true);
    onRefreshState(true);
    setNotice(null);
    try {
      const next = await runtime.refresh();
      if (!live.current) return;
      setSnapshot(next);
      if (next.status === "ready" && next.catalog_revision !== null && next.catalog_sha256 !== null &&
        next.refreshed_at_unix_ms !== null) {
        setNotice({ kind: "success", text: next.stale ? "渠道快照已读取；北辰登记随后发生变化。" : "渠道快照已刷新。" });
        onRefreshed();
      } else {
        setNotice({ kind: "error", text: next.status === "recovering" ? "北辰中枢正在恢复，渠道刷新已暂停。" : "未能确认新的渠道快照。" });
      }
    } catch (cause) {
      if (!live.current) return;
      const code = settingsDiagnosticCode(cause);
      setReconcile(true);
      setNotice({ kind: "error", code, text: code === "llm.workbench.channels.recovering"
        ? "北辰中枢正在恢复，渠道刷新已暂停。"
        : "刷新结果未确认，请重新读取状态。现有快照未在此页替换。" });
    } finally {
      inFlight.current = false;
      if (live.current) setRefreshing(false);
      onRefreshState(false);
    }
  }

  return <SettingsGroup title="共享渠道">
    <dl className="llm-settings__key-values">
      <div><dt>渠道目录版本</dt><dd>{snapshot?.catalog_revision == null ? "未读取" : `r${snapshot.catalog_revision}`}</dd></div>
      <div><dt>搜索渠道版本</dt><dd>{snapshot?.search_revision == null ? "未读取" : `r${snapshot.search_revision}`}</dd></div>
      <div><dt>最近刷新</dt><dd>{snapshot?.refreshed_at_unix_ms == null ? "尚未确认" : formatTime.format(snapshot.refreshed_at_unix_ms)}</dd></div>
    </dl>
    {notice === null ? null : <LlmSettingsNotice kind={notice.kind} code={notice.code ?? null}>{notice.text}</LlmSettingsNotice>}
    <SettingsSaveStatus message={refreshing ? "正在刷新" : loading ? "正在读取快照状态" : reconcile ? "刷新结果待核对"
      : snapshot?.status === "recovering" ? "北辰中枢恢复中" : snapshot?.status !== "ready" ? "渠道快照不可用"
        : snapshot.stale ? "北辰登记已变化" : "当前使用此快照"}>
      <button type="button" className="settings-button" disabled={loading || refreshing} aria-busy={loading}
        onClick={() => setStatusAttempt((value) => value + 1)}>重读快照状态</button>
      <button type="button" className="settings-button" disabled={loading || disabled || refreshing || reconcile || snapshot?.status === "recovering"}
        aria-busy={refreshing} onClick={() => void refresh()}>
        {refreshing ? <LoaderCircle size={15} className="spin" aria-hidden="true" /> : <RefreshCw size={15} aria-hidden="true" />}
        刷新北辰渠道快照
      </button>
    </SettingsSaveStatus>
  </SettingsGroup>;
}
