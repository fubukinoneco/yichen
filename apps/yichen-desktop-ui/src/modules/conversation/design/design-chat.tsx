import { ArrowLeft, MessageSquare, PanelRight, Paperclip, X } from "lucide-react";
import { type ReactNode, type RefObject, useCallback, useLayoutEffect, useMemo, useRef, useState } from "react";
import { ConversationTargets } from "../../../ai/conversation-targets.js";
import { hasNativeBrowserRuntime } from "../../../platform/browser-runtime.js";
import { actOnWorkbenchAttachment } from "../../../platform/conversation-desktop-targets.js";
import { interactiveConversationRuntime as runtime, interactiveScopeOf, type InteractiveSession as Session } from "../../../platform/interactive-conversation-runtime.js";
import type { DesignWritingPreview } from "../../../platform/interactive-items.js";
import type { SidebarDisposition } from "../../../platform/interactive-presentation-runtime.js";
import { ConversationInspector, useConversationInspector, type ConversationInspectorRequest, type ConversationInspectorView } from "../conversation-inspector.js";
import { InteractiveAgentActivity, interactiveAgentToolRef, useInteractiveAgentActivity } from "../interactive-agents.js";
import { InteractiveAttachmentFiles } from "../interactive-attachment-files.js";
import type { InteractiveInspectorProjection } from "../interactive-inspector-projection.js";
import { InteractiveSession } from "../interactive-session.js";
import { createInteractiveSessionState, type InteractiveSessionState } from "../interactive-session-state.js";
import { InteractiveTimeline } from "../interactive-timeline.js";
import { InteractiveUsageSummary } from "../interactive-usage-summary.js";
import { observedSidebar, useLocalWorkbenchSessionHost } from "../interactive-workbench.js";
import { privateComposerPort } from "../private-composer.js";
import { useInteractivePresentation } from "../use-interactive-presentation.js";
import { DesignConversationList } from "./design-conversation-list.js";
import type { DesignConversationDirectory } from "./use-design-conversations.js";

type Props = Readonly<{ session: Session; workspaceId: string; active: boolean; onChange: () => void;
  onPreview?: ((preview: DesignWritingPreview | null | undefined) => void) | undefined; onCollapse?: (() => void) | undefined;
  modelOptions?: ReactNode; designSendBlocked?: string | null | undefined;
  holdDesignTemplate?: (() => (() => void) | null) | undefined;
  directory?: DesignConversationDirectory | undefined }>;
type Host = NonNullable<ReturnType<typeof useLocalWorkbenchSessionHost>>;
type SessionBinding = Readonly<{ state: InteractiveSessionState; activityRevision: RefObject<number> }>;
type PreviewRequest = Readonly<{ id: string; stamp: number; onDisplay?: (loaded: boolean) => void }>;

export function DesignChat({ session: anchor, workspaceId, active, onChange, onPreview, onCollapse, modelOptions, designSendBlocked,
  holdDesignTemplate, directory }: Props) {
  const host = useLocalWorkbenchSessionHost(workspaceId);
  const personId = host?.personId;
  const stores = useMemo(() => new Map<string, SessionBinding>(), [personId, workspaceId]);
  const local = (item: Session) => item.logical_project && item.state === "open" && item.session.authority === "workbench" &&
    item.session.source_workspace_id === workspaceId && item.target.kind === "workbench";
  const session = directory === undefined ? anchor : directory.session;
  if (host === null || !local(anchor) || session === null || !local(session) || session.project_id !== anchor.project_id) {
    return <section className="design-chat" aria-label="设计对话"><p role="status">设计对话暂不可用</p></section>;
  }
  if (directory?.open) return <DesignConversationList directory={directory} anchorId={anchor.session.conversation_id}
    active={active} onCollapse={onCollapse} />;
  const conversationId = session.session.conversation_id;
  const key = JSON.stringify([host.personId, workspaceId, session.project_id, conversationId, session.owner_epoch]);
  let binding = stores.get(key);
  if (binding === undefined) {
    binding = { state: createInteractiveSessionState(privateComposerPort({ design: true, person: host.personId, workspace: workspaceId,
      project: session.project_id, conversation: conversationId, owner_epoch: session.owner_epoch })), activityRevision: { current: 0 } };
    stores.set(key, binding);
  }
  return <BoundDesignChat key={key} session={session} binding={binding} host={host} active={active} onChange={onChange} onPreview={onPreview} onCollapse={onCollapse}
    modelOptions={modelOptions} designSendBlocked={designSendBlocked} holdDesignTemplate={holdDesignTemplate}
    openDirectory={directory?.show} returnFocus={(directory?.surfaceRevision ?? 0) > 0} />;
}

function BoundDesignChat({ session, active, onChange, onPreview, onCollapse, binding, host, modelOptions, designSendBlocked,
  holdDesignTemplate, openDirectory, returnFocus }: Omit<Props, "workspaceId" | "directory"> & Readonly<{
  binding: SessionBinding; host: Host; openDirectory: (() => void) | undefined; returnFocus: boolean;
}>) {
  const scope = useMemo(() => interactiveScopeOf(session), [session.project_id, session.session.conversation_id]);
  const sidebarTarget = useMemo(() => ({ ...scope, owner_epoch: session.owner_epoch }), [scope, session.owner_epoch]);
  const { state } = binding;
  const body = useRef<HTMLDivElement>(null);
  const directoryButton = useRef<HTMLButtonElement>(null);
  useLayoutEffect(() => { if (returnFocus) directoryButton.current?.focus({ preventScroll: true }); }, [returnFocus]);
  const inspector = useConversationInspector(body, active, 0, 0, 0, false);
  const [requestedView, requestView] = useState<ConversationInspectorRequest>();
  const [requestedAttachment, requestAttachment] = useState<PreviewRequest | null>(null);
  const [projection, setProjection] = useState<InteractiveInspectorProjection | null>(null);
  const [activity, setActivity] = useState(binding.activityRevision.current);
  const requestStamp = useRef(0);
  const reveal = inspector.reveal;
  const openView = useCallback((view: ConversationInspectorView, id?: string, onDisplay?: (loaded: boolean) => void) => {
    const stamp = ++requestStamp.current;
    if (id !== undefined) {
      state.update((current) => ({ ...current, attachments: { ...current.attachments, previewId: id } }));
      requestAttachment({ id, stamp, ...(onDisplay === undefined ? {} : { onDisplay }) });
    }
    requestView({ id: view, stamp });
    reveal();
    return stamp;
  }, [reveal, state]);
  const openAttachment = useCallback((id: string) => { openView("files", id); }, [openView]);
  const openAgents = useCallback(() => { openView("info"); }, [openView]);
  const notify = useCallback((revision: number) => {
    if (!active || revision <= binding.activityRevision.current) return;
    binding.activityRevision.current = revision;
    setActivity(revision);
    // The standard reader reports confirmed turn/tool transitions, not text deltas.
    onChange();
  }, [active, binding, onChange]);
  const canBrowse = host.openLink !== null && host.renderBrowser !== null;
  const views: readonly ConversationInspectorView[] = ["info", "timeline",
    ...(host.attachmentRuntime === null ? [] : ["files" as const]), ...(canBrowse ? ["browser" as const] : [])];
  const hasAgents = useMemo(() => [...(projection?.toolNames.values() ?? [])].includes(interactiveAgentToolRef), [projection?.toolNames]);
  const agents = useInteractiveAgentActivity({ runtime, scope, revision: activity,
    enabled: active && (inspector.open || hasAgents) && projection?.coverage !== "unavailable" });

  useInteractivePresentation(runtime.presentation, sidebarTarget, active, async (intent, isCurrent) => {
    const current = () => isCurrent() && body.current?.closest('[hidden], [inert], [aria-hidden="true"]') === null;
    if (!current()) return null;
    if (intent.action === "sidebar_hide") {
      inspector.conceal();
      return observedSidebar(body, null, current);
    }
    if (intent.action === "sidebar_show") {
      if (!views.includes(intent.view)) return "blocked";
      openView(intent.view);
      return observedSidebar(body, intent.view, current);
    }
    if (host.attachmentRuntime === null) return "blocked";
    const display = new Promise<SidebarDisposition | null>((resolve) => {
      const timer = window.setTimeout(() => resolve(null), 6_000);
      openView("files", intent.attachment_id, (loaded) => {
        window.clearTimeout(timer);
        resolve(current() ? loaded ? "applied" : "blocked" : null);
      });
    });
    const stamp = requestStamp.current;
    try { return await display; }
    finally { requestAttachment((request) => request?.stamp === stamp ? null : request); }
  });

  const targets: React.ContextType<typeof ConversationTargets> = !active ? null : {
    ...(canBrowse ? { openLink: (url) => { openView("browser"); return host.openLink!(session.session, url); } } : {}),
    ...(host.attachmentRuntime === null || !hasNativeBrowserRuntime() ? {} : {
      fileAction: (attachment, action) => attachment.kind === "workbench"
        ? actOnWorkbenchAttachment(scope, attachment.id, action) : Promise.reject(new Error("Conversation attachment scope mismatch")),
    }),
  };
  return <ConversationTargets.Provider value={targets}><section className="design-chat" aria-label="设计对话" inert={!active}
    onKeyDown={(event) => {
      if (!inspector.open || event.key !== "Escape" || event.defaultPrevented) return;
      event.stopPropagation();
      inspector.close();
    }}>
    <header className="design-chat__bar">
      {openDirectory === undefined ? <MessageSquare size={16} aria-hidden="true" /> :
        <button ref={directoryButton} type="button" className="interactive-session__control" aria-label="返回对话列表"
          title="返回对话列表" onClick={openDirectory}><ArrowLeft size={16} aria-hidden="true" /></button>}
      <h2 title={session.title}>{session.title}</h2>
      {host.attachmentRuntime === null ? null : <button type="button" className="interactive-session__control" title="会话附件"
        aria-label="会话附件" onClick={() => openView("files")}><Paperclip size={16} aria-hidden="true" /></button>}
      <button type="button" className="interactive-session__control" aria-label="会话侧栏" title="会话侧栏"
        aria-pressed={inspector.open} onClick={inspector.toggle}><PanelRight size={17} aria-hidden="true" /></button>
      {onCollapse && <button type="button" className="interactive-session__control" title="收起对话"
        aria-label="收起对话" onClick={onCollapse}><X size={17} aria-hidden="true" /></button>}
    </header>
    <div className="design-chat__body" ref={body}>
      <div className="design-chat__session" inert={inspector.open}>
        <InteractiveSession session={session} runtime={runtime} state={state} active={active} design
          modelOptions={modelOptions} designSendBlocked={designSendBlocked} holdDesignTemplate={holdDesignTemplate}
          onAgentActivity={notify} onDesignPreview={onPreview} onInspectorProjection={setProjection} agents={agents.children} onOpenAgents={openAgents}
          {...(host.attachmentRuntime === null ? {} : { attachmentRuntime: host.attachmentRuntime, onOpenAttachment: openAttachment })}
          {...(host.voiceRuntime === null ? {} : { voiceRuntime: host.voiceRuntime })} />
      </div>
      <ConversationInspector root={body} layout={{ ...inspector, compact: true }} allowedViews={views} timeline visible={inspector.open}
        {...(requestedView === undefined ? {} : { requestedView })} render={(view) => {
          if (view === "files" && host.attachmentRuntime !== null) {
            return <InteractiveAttachmentFiles runtime={host.attachmentRuntime} scope={scope} state={state} requested={requestedAttachment} />;
          }
          if (view === "browser" && canBrowse) return host.renderBrowser!(session.session, active);
          if (view === "timeline") return <InteractiveTimeline projection={projection} onToolOpened={inspector.close} />;
          return <div className="interactive-inspector__info">
            <InteractiveUsageSummary projection={projection} />
            {projection?.coverage === "unavailable" ? null : <InteractiveAgentActivity activity={agents} />}
          </div>;
        }} />
    </div>
  </section></ConversationTargets.Provider>;
}
