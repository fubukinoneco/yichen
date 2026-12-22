import { isTauri } from "@tauri-apps/api/core";
import { ArrowDownToLine, Blocks, Bot, Cpu, Globe, House, ListChecks, Monitor, Settings2, Smile, Sparkles } from "lucide-react";
import { type ReactNode, useCallback, useEffect, useLayoutEffect, useRef, useState } from "react";
import type { SettingsSection } from "../../app/app-state.js";
import type { InteractivePluginRuntime } from "../../platform/interactive-plugin-runtime.js";
import { interactiveConversationRuntime } from "../../platform/interactive-conversation-runtime.js";
import type { WorkbenchCommandStatusRuntime } from "../../platform/workbench-command-status.js";
import type { AvailableUpdate } from "../../platform/desktop-update-runtime.js";
import { ConversationStickerManager } from "../../modules/conversation/conversation-sticker-picker.js";
import { PixelRoomSettingsPanel } from "../../modules/pixel-room/index.js";
import { BeichenExtensionSettings } from "../../speech/beichen-extension-settings.js";
import { LocalConfirmationLayer } from "../../ui/confirmation-layer.js";
import { BeichenSettingsPanel } from "./beichen/settings-panel.js";
import { CapabilityRegistryView } from "./capability-registry-view.js";
import { DependencySettings } from "./dependencies.js";
import { GeneralSettings, type GeneralSettingsProps } from "./general-settings.js";
import { LlmWorkbenchSettingsPanel } from "./llm-workbench-settings.js";
import { NetworkSettings } from "./network-settings.js";
import { SettingsNav, type SettingsNavGroup } from "./shared/settings-primitives.js";
import { UpdateSettings, useUpdateCheck } from "./update-settings.js";
import { VisualCustomizationSettings } from "./visual-customization-settings.js";

type FrameworkSection = Exclude<SettingsSection, "beichen" | "llm">;
const frameworkNavigation: readonly SettingsNavGroup<FrameworkSection>[] = [
  { label: "使用偏好", items: [
    { id: "general", label: "常规", icon: Settings2 },
    { id: "appearance", label: "外观", icon: Sparkles, tone: "violet" },
    { id: "conversation_stickers", label: "聊天表情库", icon: Smile, tone: "amber" },
  ] },
  { label: "本机功能", items: [
    { id: "live2d", label: "北辰中枢：形象与语音唤醒", icon: Monitor, tone: "blue" },
    { id: "pixel_room", label: "像素房间", icon: House },
    { id: "registry", label: "能力注册表", icon: Blocks, tone: "blue" },
    { id: "dependencies", label: "运行环境（依赖）", icon: ListChecks, tone: "amber" },
    { id: "network", label: "网络", icon: Globe, tone: "blue" },
    { id: "update", label: "更新与修复", icon: ArrowDownToLine, tone: "blue" },
  ] },
];

export function resolveSettingsSection(section: SettingsSection, beichenAvailable = true): SettingsSection {
  return !beichenAvailable && section === "beichen" ? "general" : section;
}

type Props = GeneralSettingsProps & Readonly<{
  section: SettingsSection;
  assistantName: string;
  personalWorkspaceId: string | null;
  onLoadBeichenFrontend: () => Promise<string>;
  onRefreshAiAppearance: () => Promise<void> | void;
  onSelectSection: (section: SettingsSection) => void;
  initialBeichenEntry?: "external-cli" | undefined;
  onBeginUpgrade?: (target: AvailableUpdate) => void;
  updateOwnerScope?: string | null;
  onRegisterCloseGuard?: (guard: (() => Promise<boolean>) | null) => void;
  workbenchPluginRuntime?: InteractivePluginRuntime;
  workbenchCommandStatusRuntime?: WorkbenchCommandStatusRuntime;
  sectionContent?: (requestLeave: () => Promise<boolean>) => ReactNode;
}>;

export function SettingsContent(props: Props) {
  const { section, personId, personalWorkspaceId, assistantName, modeStatus, visualPreferences,
    onLoadBeichenFrontend, onRefreshAiAppearance, onSelectSection, sectionContent } = props;
  const beichenAvailable = modeStatus.capability_policy.personal_beichen;
  const embeddedBeichen = section === "beichen" && sectionContent === undefined;
  const pluginRuntime = props.workbenchPluginRuntime ?? (isTauri() ? interactiveConversationRuntime.plugins : undefined);
  const scope = JSON.stringify([personId, personalWorkspaceId]);
  const updateScope = personId === null || props.updateOwnerScope === null ? null
    : JSON.stringify([scope, props.updateOwnerScope, props.onBeginUpgrade !== undefined]);
  const updateCheck = useUpdateCheck(updateScope);
  const root = useRef<HTMLElement>(null);
  const page = useRef<HTMLDivElement>(null);
  const [toolbarTarget, setToolbarTarget] = useState<HTMLDivElement | null>(null);
  const [beichenEntry, setBeichenEntry] = useState<Readonly<{ scope: string; page: "chat-channels" | "external-cli" }> | null>(
    () => section === "beichen" && props.initialBeichenEntry ? { scope, page: props.initialBeichenEntry } : null,
  );
  const leaveGuard = useRef<(() => Promise<boolean>) | null>(null);
  const registerLeaveGuard = useCallback((guard: (() => Promise<boolean>) | null) => { leaveGuard.current = guard; }, []);
  const current = useRef({ section, scope, beichenAvailable, embeddedBeichen, onSelectSection });
  current.current = { section, scope, beichenAvailable, embeddedBeichen, onSelectSection };
  const inFlight = useRef(false);
  const localLeaveInFlight = useRef(false);
  const live = useRef(true);
  const [notice, setNotice] = useState<string | null>(null);
  const [confirmation, setConfirmation] = useState(false);
  const resolveConfirmation = useRef<((allowed: boolean) => void) | null>(null);

  const finishConfirmation = useCallback((allowed: boolean) => {
    const resolve = resolveConfirmation.current;
    resolveConfirmation.current = null;
    setConfirmation(false);
    resolve?.(allowed);
  }, []);

  useEffect(() => { live.current = true; return () => { live.current = false; resolveConfirmation.current?.(false); resolveConfirmation.current = null; }; }, []);
  useEffect(() => {
    finishConfirmation(false);
    setNotice(null);
    if (section !== "beichen") setBeichenEntry(null);
  }, [section, scope, finishConfirmation]);
  useLayoutEffect(() => { if (page.current) { page.current.scrollTop = 0; page.current.scrollLeft = 0; } }, [section, scope]);
  useEffect(() => {
    const next = resolveSettingsSection(section, beichenAvailable);
    if (next !== section) onSelectSection(next);
  }, [beichenAvailable, section, onSelectSection]);

  const requestLocalLeave = useCallback(async (): Promise<boolean> => {
    if (localLeaveInFlight.current) return false;
    localLeaveInFlight.current = true;
    const before = current.current;
    try {
      if (root.current?.querySelector('[data-settings-pending="true"]')) {
        setNotice("正在提交或等待结果确认，请先核对本次操作再离开。"); return false;
      }
      if (root.current?.querySelector('[data-settings-dirty="true"]')) {
        const allowed = await new Promise<boolean>((resolve) => { resolveConfirmation.current = resolve; setConfirmation(true); });
        if (!allowed) return false;
        if (root.current?.querySelector('[data-settings-pending="true"]')) {
          setNotice("正在提交或等待结果确认，请先核对本次操作再离开。"); return false;
        }
      }
      return live.current && before.section === current.current.section && before.scope === current.current.scope;
    } finally { localLeaveInFlight.current = false; }
  }, []);

  const requestSectionLeave = useCallback(async (): Promise<boolean> => {
    const before = current.current;
    if (inFlight.current) return false;
    inFlight.current = true;
    setNotice(null);
    try {
      if (before.embeddedBeichen) {
        const guard = leaveGuard.current;
        if (guard !== null) { if (!await guard()) return false; }
        else if (root.current?.querySelector("iframe")) { setNotice("设置页面尚未就绪，请稍后再切换。"); return false; }
      } else if (!await requestLocalLeave()) return false;
      const latest = current.current;
      return live.current && latest.section === before.section && latest.scope === before.scope && latest.beichenAvailable === before.beichenAvailable;
    } finally { inFlight.current = false; }
  }, [requestLocalLeave]);

  const { onRegisterCloseGuard } = props;
  useLayoutEffect(() => {
    onRegisterCloseGuard?.(requestSectionLeave);
    return () => onRegisterCloseGuard?.(null);
  }, [onRegisterCloseGuard, requestSectionLeave]);

  async function select(next: SettingsSection, beichenPage?: "chat-channels" | "external-cli") {
    if (next === current.current.section || !await requestSectionLeave()) return;
    const latest = current.current;
    const destination = resolveSettingsSection(next, latest.beichenAvailable);
    setBeichenEntry(destination === "beichen" && beichenPage ? { scope: latest.scope, page: beichenPage } : null);
    latest.onSelectSection(destination);
  }

  const framework = section !== "beichen" && section !== "llm";
  const unauthenticated = <p className="settings-status" data-tone="error" role="alert">当前无法确认登录身份，暂时不能更改这项设置。</p>;
  return (
    <section ref={root} className="settings-standard settings-shell" aria-label="设置">
      <header className="settings-domain-bar">
        <div className="settings-brand"><Settings2 aria-hidden="true" /><strong>设置</strong></div>
        <nav className="settings-domain-tabs" aria-label="设置分区">
          <button type="button" className="settings-domain-button" aria-current={framework ? "page" : undefined} onClick={() => void select("general")}><Blocks size={17} aria-hidden="true" />通用设置</button>
          <button type="button" className="settings-domain-button" aria-current={section === "llm" ? "page" : undefined} onClick={() => void select("llm")}><Cpu size={17} aria-hidden="true" />对话工作台</button>
          {beichenAvailable ? <button type="button" className="settings-domain-button" aria-current={section === "beichen" ? "page" : undefined} onClick={() => void select("beichen")}><Bot size={17} aria-hidden="true" />北辰中枢</button> : null}
        </nav>
        <div className="settings-domain-tools" ref={setToolbarTarget} />
      </header>
      {notice === null ? null : <p className="settings-navigation-notice settings-status" role="status">{notice}</p>}
      {sectionContent !== undefined ? sectionContent(requestLocalLeave) : section === "beichen" && beichenAvailable ? (
        <BeichenSettingsPanel key={scope} visualPreferences={visualPreferences} personId={personId}
          personalWorkspaceId={personalWorkspaceId} loadFrontend={onLoadBeichenFrontend}
          onRefreshAppearance={onRefreshAiAppearance} toolbarTarget={toolbarTarget} onRegisterLeaveGuard={registerLeaveGuard}
          openChatChannels={beichenEntry?.scope === scope && beichenEntry.page === "chat-channels"}
          openExternalCli={beichenEntry?.scope === scope && beichenEntry.page === "external-cli"}
          {...(pluginRuntime === undefined ? {} : { pluginRuntime })} />
      ) : section === "llm" ? (
        <div key={scope} className="settings-workbench-surface">{personId === null ? unauthenticated : <LlmWorkbenchSettingsPanel
          onOpenApprovalChannels={beichenAvailable && personalWorkspaceId !== null ? () => void select("beichen", "chat-channels") : undefined}
          onOpenExternalCliSettings={beichenAvailable && personalWorkspaceId !== null ? () => void select("beichen", "external-cli") : undefined}
          {...(props.workbenchCommandStatusRuntime === undefined ? {} : { commandStatus: props.workbenchCommandStatusRuntime })}
          {...(props.workbenchPluginRuntime === undefined ? {} : { pluginRuntime: props.workbenchPluginRuntime })} />}</div>
      ) : framework ? (
        <div className="settings-layout" data-settings-page={section}>
          <SettingsNav groups={frameworkNavigation} selected={section} onSelect={(next) => void select(next)} label="通用设置页面" />
          <div className="settings-page" ref={page} key={`${scope}:${section}`}>
            {section === "general" ? <GeneralSettings {...props} />
              : section === "dependencies" ? <DependencySettings personId={personId} />
                : section === "network" ? <NetworkSettings key={personId} personId={personId} onPolicyMayHaveChanged={updateCheck.discard} />
                : section === "update" ? <UpdateSettings key={updateScope} personId={updateScope === null ? null : personId}
                    check={updateCheck} onNetwork={() => void select("network")}
                    {...(props.onBeginUpgrade === undefined ? {} : { onBegin: props.onBeginUpgrade })} />
                : section === "registry" ? <CapabilityRegistryView personId={personId} />
                  : personId === null ? unauthenticated
                    : section === "appearance" ? <VisualCustomizationSettings personId={personId} preferences={visualPreferences} onChange={props.onChangeVisualPreferences} />
                      : section === "conversation_stickers" ? <ConversationStickerManager scopeKey={`conversation-sticker-library:${personId}`} />
                        : section === "live2d" ? <BeichenExtensionSettings personId={personId} assistantName={assistantName} onRequestLeave={requestLocalLeave} />
                          : section === "pixel_room" ? <PixelRoomSettingsPanel personId={personId} /> : null}
          </div>
        </div>
      ) : null}
      {confirmation ? <LocalConfirmationLayer model={{ title: "放弃未保存的修改？", summary: "离开后，本页草稿将被放弃；已经提交的操作不会被撤销。", details: [], risk: "consequential", cancelLabel: "留下", confirmLabel: "放弃并离开" }}
        busy={false} error={null} onCancel={() => finishConfirmation(false)} onConfirm={() => finishConfirmation(true)} /> : null}
    </section>
  );
}
