import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { Check, CircleAlert, ListChecks, RefreshCw, Settings, X } from "lucide-react";
import { useEffect, useEffectEvent, useRef, useState } from "react";
import {
  type BackgroundStartupObservation,
  backgroundStartupProgress,
  initialBackgroundStartupObservation,
  observeBackgroundStartup,
  parseBackgroundStartupSnapshot,
  summarizeStartup,
} from "../app/startup-progress.js";
import { StartupProgress } from "./system-pages.js";

const COMPLETE_HOLD_MS = 2_000;
const COMPLETE_FADE_MS = 180;

export function DesktopStartupStatus({
  personId,
  reduceMotion,
  openModelSettings,
}: Readonly<{ personId: string; reduceMotion: boolean; openModelSettings: (() => void) | null }>) {
  const [observation, setObservation] = useState(initialBackgroundStartupObservation);
  const refresh = useRef<(() => void) | null>(null);
  useEffect(() => {
    const watcher = observeBackgroundStartup({
      read: async () => parseBackgroundStartupSnapshot(
        await invoke<unknown>("desktop_authenticated_startup_status", { personId }),
      ),
      subscribe: (changed) => listen("desktop:startup-progress-changed", changed),
      publish: setObservation,
      readWaitMs: 5_000,
    });
    refresh.current = watcher.refresh;
    return () => {
      watcher.dispose();
      refresh.current = null;
    };
  }, [personId]);
  return (
    <DesktopStartupStatusView
      observation={observation}
      openModelSettings={openModelSettings}
      refresh={() => refresh.current?.()}
      reduceMotion={reduceMotion}
    />
  );
}

export function DesktopStartupStatusView({
  observation,
  refresh,
  openModelSettings,
  reduceMotion = false,
}: Readonly<{
  observation: BackgroundStartupObservation;
  refresh: () => void;
  openModelSettings?: (() => void) | null;
  reduceMotion?: boolean;
}>) {
  const generation = observation.snapshot?.generation ?? null;
  const observed = generation !== null && !observation.delayed;
  const rows = backgroundStartupProgress(observation);
  const { planned, ready, waiting } = summarizeStartup(rows);
  const [dismissedGeneration, setDismissedGeneration] = useState<number | null>(null);
  const [closedHint, setClosedHint] = useState<number | null>(null);
  const [fadingGeneration, setFadingGeneration] = useState<number | null>(null);
  // An absent or older snapshot is not evidence of a new run after dismissal.
  const dismissed = dismissedGeneration !== null &&
    (generation === null || generation <= dismissedGeneration);
  const completionGeneration = observed && planned > 0 && ready === planned && !dismissed
    ? generation : null;
  const fading = fadingGeneration !== null && fadingGeneration === completionGeneration;
  if (fadingGeneration !== null && !fading) setFadingGeneration(null);

  const prefersReducedMotion = useEffectEvent(() =>
    reduceMotion || window.matchMedia?.("(prefers-reduced-motion: reduce)").matches === true,
  );
  useEffect(() => {
    if (completionGeneration === null) return;
    let timer = setTimeout(() => {
      if (prefersReducedMotion()) {
        setDismissedGeneration(completionGeneration);
      } else {
        setFadingGeneration(completionGeneration);
        timer = setTimeout(() => setDismissedGeneration(completionGeneration), COMPLETE_FADE_MS);
      }
    }, COMPLETE_HOLD_MS);
    return () => clearTimeout(timer);
  }, [completionGeneration]);

  if (dismissed) return null;
  const complete = completionGeneration !== null;
  const knownBlock = rows.some(({ status }) => status === "failed" || status === "unavailable" || status === "repair");
  // Dismissing the hint must never suppress a failure or a new startup.
  const configurationOnly = observed && ready + 1 === planned &&
    observation.snapshot?.stages.workbench === "configuration_only";
  if (configurationOnly && closedHint === generation) return null;
  let status = "后台启动状态待确认";
  if (complete) status = "已完成加载";
  else if (knownBlock) status = "部分后台服务未就绪";
  else if (rows.some(({ status }) => status === "loading")) status = "后台正在加载";
  else if (waiting > 0) status = "后台等待启动";
  else if (configurationOnly) status = "工作台已启动，待配置对话模型";
  const StatusIcon = complete ? Check : knownBlock ? CircleAlert : configurationOnly ? Settings : ListChecks;
  const progress = <StartupProgress observed={observed} rows={rows} label="后台加载顺序" />;

  return (
    <section
      className="desktop-startup-status"
      aria-label="后台加载进度"
      data-complete={complete}
      data-fading={fading}
    >
      <header className="desktop-startup-status-heading">
        <p role="status"><StatusIcon size={16} aria-hidden="true" />{status}</p>
        {!complete && (
          <button
            type="button"
            aria-label="刷新加载状态"
            title="刷新加载状态"
            onClick={refresh}
          >
            <RefreshCw size={15} aria-hidden="true" />
          </button>
        )}
        {configurationOnly && (
          <button type="button" aria-label="关闭配置提示" title="关闭配置提示" onClick={() => setClosedHint(generation)}>
            <X size={16} aria-hidden="true" />
          </button>
        )}
      </header>
      {configurationOnly ? (
        <div className="desktop-startup-configuration">
          {openModelSettings && <button type="button" onClick={openModelSettings}>配置对话模型</button>}
          <details>
            <summary>启动详情</summary>
            {progress}
          </details>
        </div>
      ) : complete ? null : progress}
    </section>
  );
}
