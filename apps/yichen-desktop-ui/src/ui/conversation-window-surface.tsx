import { type ReactNode, useEffect, useMemo, useState } from "react";
import type {
  ActivityContextEnvelope,
  RuntimeModeStatus,
  WorkspacePageDeclaration,
} from "../../../../.tmp/yichen-contracts/index.js";
import { ConversationSurface } from "../modules/conversation/index.js";
import { PersonalConversationSurface, readDirectory } from "../modules/conversation/personal-conversation.js";
import { NativeConversationBrowser } from "../modules/conversation/native-conversation-browser.js";
import { RemoteBeichenConversation } from "../modules/conversation/remote-beichen-conversation.js";
import { createSessionMutationLedger, UnifiedConversation, type RenderEmbeddedConversationSessions, type UnifiedConversationSource } from "../modules/conversation/unified-conversation.js";
import type { ConversationSidebarParent } from "../modules/conversation/conversation-sidebar.js";
import type { ConversationProjectionObserver } from "../modules/conversation/projection-target.js";
import type {
  ConversationVisibleObserver,
  ConversationVisibleOwnership,
} from "../modules/conversation/visible-conversation.js";
import type { AuthenticatedServerRuntimeBundle } from "../platform/authenticated-server-runtime-bundle.js";
import type { WorkspaceCapabilityRuntimePort } from "../platform/remote-capability-runtime.js";
import { hasNativeBrowserRuntime } from "../platform/browser-runtime.js";
import { conversationSessionKey, conversationTargetKey, nativeConversationDirectory, remoteConversationDirectory, type ConversationSessionRef, type ConversationSessionSummary } from "../platform/conversation-session-runtime.js";
import { readFrameworkProfile } from "../platform/framework-conversation-runtime.js";
import { listAllConversationDirectory } from "../platform/server-conversation-runtime.js";
import {
  type AiConversationBindings,
  AiConversationSurface,
} from "./ai-floating-layer.js";

export type ConversationWindowSurfaceProps = Readonly<{
  presentation?: "split" | "contacts" | "full_page";
  active?: boolean;
  nativeBrowserAvailable?: boolean;
  aiConversation: AiConversationBindings;
  aiActivityContext: ActivityContextEnvelope;
  modeStatus: RuntimeModeStatus;
  serverRuntimes: AuthenticatedServerRuntimeBundle;
  workspacePage: WorkspacePageDeclaration;
  onVisibleMessages?: ConversationVisibleObserver | undefined;
  visibleMessageOwnership?: ConversationVisibleOwnership | undefined;
  onProjectionTarget?: ConversationProjectionObserver | undefined;
  renderBrowser?: ((session: ConversationSessionRef, active: boolean) => ReactNode) | undefined;
}>;

const mutationLedgers = new WeakMap<AuthenticatedServerRuntimeBundle, Map<string, ReturnType<typeof createSessionMutationLedger>>>();
function mutationLedgerFor(bundle: AuthenticatedServerRuntimeBundle, workspaceId: string) {
  const workspaces = mutationLedgers.get(bundle) ?? new Map();
  mutationLedgers.set(bundle, workspaces);
  const ledger = workspaces.get(workspaceId) ?? createSessionMutationLedger();
  workspaces.set(workspaceId, ledger);
  return ledger;
}

const beichenSessionTarget = { kind: "beichen" } as const;

export function ConversationWindowSurface(props: ConversationWindowSurfaceProps) {
  return props.presentation === "full_page"
    ? <FullPageConversationWindowSurface {...props} />
    : <NormalConversationWindowSurface {...props} />;
}

function NormalConversationWindowSurface(props: ConversationWindowSurfaceProps) {
  const {
    active = true, nativeBrowserAvailable = false, aiConversation, modeStatus, serverRuntimes, workspacePage,
    onVisibleMessages, visibleMessageOwnership, onProjectionTarget,
  } = props;
  const workspaceId = workspacePage.workspace_id;
  const nativeEnabled = modeStatus.capability_policy.personal_beichen && workspacePage.kind === "local_personal";
  const nativeBrowser = nativeBrowserAvailable && nativeEnabled && modeStatus.capability_policy.personal_browser && hasNativeBrowserRuntime();
  const nativeSessionId = aiConversation.state.activeSessionId;
  const remoteCapability = serverRuntimes.remoteCapability;
  const trustedDirectory = useMemo(() => remoteConversationDirectory(remoteCapability, workspaceId, "framework"), [remoteCapability, workspaceId]);
  const renderEmbeddedSessions: RenderEmbeddedConversationSessions = (input) => {
    const native = input.authority === "native";
    return <EmbeddedConversationSessions
      key={JSON.stringify([serverRuntimes.runtimeScope, input.authority, input.workspaceId, conversationTargetKey(input.target)])}
      {...input}
      mutationLedger={mutationLedgerFor(serverRuntimes, input.workspaceId)}
      directoryEpoch={native ? aiConversation.sessionDirectoryEpoch : undefined}
      nativeDirectoryReady={native && aiConversation.nativeDirectoryReadyWorkspaceId === input.workspaceId}
      selected={native ? (nativeSessionId === null ? null : {
        authority: "native", source_workspace_id: workspaceId, conversation_id: nativeSessionId,
      }) : undefined}
      onSelect={native ? (session) => {
        if (aiConversation.onSelectProjection) aiConversation.onSelectProjection(session);
        else aiConversation.onSelectSession?.(session?.conversation_id ?? null);
      } : undefined}
    />;
  };

  return <ConversationSurface
    active={active}
    presentation={props.presentation === "contacts" ? "contacts" : "split"}
    onVisibleMessages={onVisibleMessages}
    visibleMessageOwnership={visibleMessageOwnership}
    onProjectionTarget={onProjectionTarget}
    serverRuntimes={serverRuntimes}
    assistantName={aiConversation.state.assistantName}
    assistantAvatar={aiConversation.state.assistantAvatar}
    onRefreshAiAppearance={aiConversation.onRefreshAppearance}
    beichenEnabled={nativeEnabled}
    beichenHasSidebar={workspacePage.kind === "trusted_device" || (nativeEnabled && !aiConversation.repairMode)}
    beichenConversation={(conversationActive, parent) => workspacePage.kind === "trusted_device" ? renderEmbeddedSessions({
      active: conversationActive, authority: "framework", workspaceId, target: beichenSessionTarget,
      name: "北辰中枢（AI）", port: trustedDirectory, parent,
      renderSession: (summary, detailActive) => <>
        <NativeProjectionTarget active={detailActive} session={summary.session} observer={onProjectionTarget} runtime={remoteCapability} />
        <RemoteBeichenConversation runtime={remoteCapability} workspaceId={workspaceId} conversationId={summary.session.conversation_id}
          active={detailActive} readOnly={!summary.capabilities.send} onVisibleMessages={onVisibleMessages} visibleMessageOwnership={visibleMessageOwnership} />
      </>,
    }) : aiConversation.repairMode ? renderNative(props, conversationActive) : renderEmbeddedSessions({
      active: conversationActive, authority: "native", workspaceId, target: beichenSessionTarget,
      name: aiConversation.state.assistantName, port: nativeConversationDirectory, parent,
      renderSession: (summary, detailActive) => {
        const session = summary.session;
        if (session.authority !== "native" || session.source_workspace_id !== workspaceId || session.conversation_id !== nativeSessionId) return null;
        const scopedBrowser = nativeBrowser && detailActive && summary.state === "open" && summary.target.kind === "beichen";
        const conversation = renderNative(props, detailActive, summary, scopedBrowser
          ? JSON.stringify([serverRuntimes.runtimeScope, aiConversation.sessionDirectoryEpoch]) : undefined);
        return <>
          <NativeProjectionTarget active={detailActive} session={session} observer={onProjectionTarget} />
          {scopedBrowser
            ? <NativeConversationBrowser key={conversationSessionKey(session)} session={{ ...session, authority: "native" }}>
              {conversation}
            </NativeConversationBrowser> : conversation}
        </>;
      },
    })}
    renderBeichenSessions={renderEmbeddedSessions}
    workspacePage={workspacePage}
  />;
}

function EmbeddedConversationSessions({
  active, authority, workspaceId, target, name, port, parent, renderSession, mutationLedger, directoryEpoch, nativeDirectoryReady, selected, onSelect,
}: Parameters<RenderEmbeddedConversationSessions>[0] & Readonly<{
  mutationLedger: ReturnType<typeof createSessionMutationLedger>;
  directoryEpoch?: number | undefined;
  nativeDirectoryReady: boolean;
  selected?: ConversationSessionRef | null | undefined;
  onSelect?: ((session: ConversationSessionRef | null) => void) | undefined;
}>) {
  const [localSelection, setLocalSelection] = useState<ConversationSessionRef | null>(null);
  const sources = useMemo<readonly UnifiedConversationSource[]>(() => [{
    id: authority, authority, workspaceId, label: "北辰中枢（AI）对话", port, targets: [{ target, name }],
  }], [authority, workspaceId, port, target, name]);
  return <UnifiedConversation active={active} fullPage={false} embedded sources={sources} parent={parent}
    selected={selected === undefined ? localSelection : selected} onSelect={onSelect ?? setLocalSelection}
    directoryEpoch={directoryEpoch} nativeDirectoryReady={nativeDirectoryReady} mutationLedger={mutationLedger} renderSession={renderSession} />;
}

function renderNative(props: Pick<ConversationWindowSurfaceProps, "aiConversation" | "aiActivityContext" | "modeStatus" | "workspacePage" | "onVisibleMessages" | "visibleMessageOwnership">,
  active: boolean, summary?: ConversationSessionSummary, nativeCitationGeneration?: string) {
  const { aiConversation, modeStatus, workspacePage } = props;
  const session = summary?.session;
  // A read-only native session can still be read; send permission is not the grant for copying.
  const nativeSessionVerified = workspacePage.kind === "local_personal" && modeStatus.capability_policy.personal_beichen
    && summary?.target.kind === "beichen" && session?.authority === "native"
    && session.source_workspace_id === workspacePage.workspace_id && session.conversation_id === aiConversation.state.activeSessionId
    && aiConversation.nativeDirectoryReadyWorkspaceId === workspacePage.workspace_id;
  return <AiConversationSurface {...aiConversation} active={active} readOnly={summary !== undefined && !summary.capabilities.send}
    copyNativeRequestId={nativeSessionVerified} nativeSessionVerified={nativeSessionVerified}
    nativeCitationGeneration={nativeSessionVerified ? nativeCitationGeneration : undefined}
    activityContext={props.aiActivityContext} onVisibleMessages={props.onVisibleMessages}
    visibleConversationContext={{ workspaceId: props.workspacePage.workspace_id, ownership: props.visibleMessageOwnership }} />;
}

function FullPageConversationWindowSurface({
  active = true,
  presentation = "full_page",
  aiConversation,
  aiActivityContext,
  modeStatus,
  serverRuntimes,
  workspacePage,
  onVisibleMessages,
  visibleMessageOwnership,
  onProjectionTarget,
  renderBrowser,
}: ConversationWindowSurfaceProps) {
  const workspaceId = workspacePage.workspace_id;
  const workspaceKind = workspacePage.kind;
  const nativeEnabled = modeStatus.capability_policy.personal_beichen && workspaceKind === "local_personal";
  const serverAvailable = workspaceKind === "server" && workspacePage.fixed_modules.some((entry) =>
    entry.module_id === "server.conversation" && entry.availability === "available" && entry.service_mode === "workspace_service");
  const { personalConversation, remoteCapability, remoteConversation, roster, runtimeScope } = serverRuntimes;
  const scope = JSON.stringify([runtimeScope, workspaceId]);
  const [discovery, setDiscovery] = useState<Readonly<{ scope: string; sources: readonly UnifiedConversationSource[]; error: string | null }> | null>(null);
  const [selectedRemote, setSelectedRemote] = useState<Readonly<{ scope: string; ref: ConversationSessionRef }> | null>(null);
  const [preferNative, setPreferNative] = useState(true);
  const nativeSessionId = aiConversation.state.activeSessionId;
  const selected: ConversationSessionRef | null = aiConversation.selectedProjection ?? (!preferNative && selectedRemote?.scope === scope ? selectedRemote.ref :
    nativeEnabled && nativeSessionId !== null ? { authority: "native", source_workspace_id: workspaceId, conversation_id: nativeSessionId } : null);

  useEffect(() => {
    if (!active) return;
    let current = true;
    const sources: Promise<UnifiedConversationSource | null>[] = [];
    if (workspaceKind === "local_personal" || workspaceKind === "trusted_device") {
      const port = personalConversation.sessionDirectory?.(workspaceId);
      if (port) sources.push(readDirectory(personalConversation, workspaceId).then((directory) => ({
        id: "personal", authority: "personal", workspaceId, label: "个人工作区的北辰中枢（AI）", port,
        targets: directory.contacts.map((contact) => ({ target: { kind: "actor", actor_id: contact.actor_id }, name: contact.display_name, context: "联网" })),
      })));
    }
    if (workspaceKind === "trusted_device") sources.push(readFrameworkProfile(remoteCapability, workspaceId, false, null).then((profile) => profile.enabled ? ({
      id: "framework", authority: "framework", workspaceId, label: "可信设备上的北辰中枢（AI）", port: remoteConversationDirectory(remoteCapability, workspaceId, "framework"),
      targets: [{ target: { kind: "beichen" }, name: profile.display_name ?? "北辰中枢（AI）", context: "联网" }],
    }) : null));
    if (serverAvailable) sources.push(listAllConversationDirectory(workspaceId, remoteConversation).then((directory) => ({
      id: "server", authority: "server", workspaceId, label: "服务器中的北辰中枢（AI）", port: remoteConversationDirectory(remoteCapability, workspaceId, "server"),
      targets: directory.members.filter((member) => !member.is_self && (member.role_id === "framework" || member.role_id === "guest_framework"))
        .map((member) => ({ target: { kind: "member", member_id: member.member_id }, name: member.display_name, context: "联网" })),
    })));
    void Promise.allSettled(sources).then((results) => {
      if (!current) return;
      setDiscovery({ scope, sources: results.flatMap((result) => result.status === "fulfilled" && result.value ? [result.value] : []),
        error: results.some((result) => result.status === "rejected") ? "暂时无法读取部分北辰中枢（AI）的联系人信息" : null });
    });
    return () => { current = false; };
  }, [active, scope, workspaceId, workspaceKind, serverAvailable, personalConversation, remoteCapability, remoteConversation]);

  const sources = useMemo<readonly UnifiedConversationSource[]>(() => [
    ...(nativeEnabled ? [{ id: "native", authority: "native" as const, workspaceId, label: "北辰中枢（AI）对话", port: nativeConversationDirectory,
      targets: [{ target: { kind: "beichen" as const }, name: aiConversation.state.assistantName, context: "本机" }] }] : []),
    ...(discovery?.scope === scope ? discovery.sources : []),
  ], [nativeEnabled, workspaceId, scope, discovery, aiConversation.state.assistantName]);

  const nativeProps = { aiConversation, aiActivityContext, modeStatus, workspacePage, onVisibleMessages, visibleMessageOwnership };
  function sharedConversation(conversationActive: boolean, managedSession?: ConversationSessionSummary, sidebarParent?: ConversationSidebarParent) {
    return <ConversationSurface key={managedSession ? conversationSessionKey(managedSession.session) : "shared"}
      active={conversationActive} presentation={presentation === "contacts" ? "contacts" : "split"}
      onVisibleMessages={onVisibleMessages} visibleMessageOwnership={visibleMessageOwnership} onProjectionTarget={onProjectionTarget}
      serverRuntimes={serverRuntimes} assistantName={aiConversation.state.assistantName} assistantAvatar={aiConversation.state.assistantAvatar}
      beichenConversation={null} beichenEnabled={false} workspacePage={workspacePage} managedSession={managedSession}
      sidebarParent={sidebarParent} hideAiContacts />;
  }
  function renderSession(summary: ConversationSessionSummary, conversationActive: boolean) {
    const ref = summary.session;
    if (ref.source_workspace_id !== workspaceId) return <p role="alert">会话来源不匹配</p>;
    const key = conversationSessionKey(ref);
    if (ref.authority === "native" && nativeEnabled && nativeSessionId === ref.conversation_id) {
      return <div key={key} className="unified-conversation__native-body">
        <NativeProjectionTarget active={conversationActive} session={ref} observer={onProjectionTarget} />
        {renderNative(nativeProps, conversationActive, summary)}
      </div>;
    }
    if (ref.authority === "framework" && workspaceKind === "trusted_device") {
      return <div key={key} className="unified-conversation__native-body">
        <NativeProjectionTarget active={conversationActive} session={ref} observer={onProjectionTarget} runtime={remoteCapability} />
        <RemoteBeichenConversation runtime={remoteCapability} workspaceId={workspaceId} conversationId={ref.conversation_id}
          active={conversationActive} readOnly={!summary.capabilities.send} onVisibleMessages={onVisibleMessages} visibleMessageOwnership={visibleMessageOwnership} />
      </div>;
    }
    if (ref.authority === "personal" && (workspaceKind === "local_personal" || workspaceKind === "trusted_device")) {
      return <PersonalConversationSurface key={key} active={conversationActive} workspaceId={workspaceId} workspaceName={workspacePage.display_name}
        runtime={personalConversation} rosterRuntime={roster} localHost={workspaceKind === "local_personal"} managedSession={summary}
        onVisibleMessages={onVisibleMessages} onProjectionTarget={onProjectionTarget} />;
    }
    if (ref.authority === "server" && serverAvailable) return sharedConversation(conversationActive, summary);
    return <p role="status">会话来源暂不可用</p>;
  }

  if (nativeEnabled && aiConversation.repairMode) return renderNative(nativeProps, active);
  return <UnifiedConversation key={scope} active={active} fullPage={presentation === "full_page"} sources={sources}
    localPersonalWorkspaceId={workspaceKind === "local_personal" ? workspaceId : undefined}
    mutationLedger={mutationLedgerFor(serverRuntimes, workspaceId)}
    sourceStatus={discovery?.scope === scope ? discovery.error ?? (sources.length === 0 ? "没有可用的 AI 对话来源" : undefined) : "正在读取对话来源"}
    selected={selected} onSelect={(ref) => {
      if (aiConversation.onSelectProjection) {
        aiConversation.onSelectProjection(ref);
        return;
      }
      if (ref === null || ref.authority === "native") {
        setPreferNative(true);
        aiConversation.onSelectSession?.(ref?.conversation_id ?? null);
      } else {
        setSelectedRemote({ scope, ref });
        setPreferNative(false);
      }
    }} directoryEpoch={aiConversation.sessionDirectoryEpoch} renderSession={renderSession} renderBrowser={renderBrowser}
    nativeDirectoryReady={nativeEnabled && aiConversation.nativeDirectoryReadyWorkspaceId === workspaceId}
    renderShared={(conversationActive, parent) => sharedConversation(conversationActive, undefined, parent)} />;
}

function NativeProjectionTarget({ active, session, observer, runtime }: Readonly<{
  active: boolean; session: ConversationSessionRef; observer?: ConversationProjectionObserver | undefined;
  runtime?: WorkspaceCapabilityRuntimePort | undefined;
}>) {
  const { authority, source_workspace_id: workspaceId, conversation_id: conversationId } = session;
  useEffect(() => {
    if (!active || !observer) return;
    if (authority === "native") observer({ kind: "native", workspaceId, conversationId });
    else if (authority === "framework" && runtime) observer({ kind: "personal", workspaceId, conversationId, runtime });
    return () => observer(null);
  }, [active, authority, conversationId, observer, runtime, workspaceId]);
  return null;
}
