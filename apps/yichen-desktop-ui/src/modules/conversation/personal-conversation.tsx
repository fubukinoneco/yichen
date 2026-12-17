import {
  Bot,
  ChevronLeft,
  History,
  LoaderCircle,
  Mic,
  Paperclip,
  ImagePlus,
  Quote,
  RefreshCw,
  RotateCw,
  Search,
  Send,
  Users,
  X,
} from "lucide-react";
import {
  type FormEvent,
  type ReactNode,
  useCallback,
  useEffect,
  useLayoutEffect,
  useMemo,
  useRef,
  useState,
} from "react";
import { createCompletionDrivenPoller } from "../../platform/completion-driven-poller.js";
import { DesktopRuntimeError } from "../../platform/ipc-client.js";
import {
  createPersonalConversationRuntime,
  mergePersonalMessages,
  mergePersonalMessageWindow,
  type PersonalConversationAuthor,
  type PersonalConversationContact,
  type PersonalConversationDirectory,
  type PersonalConversationGroup,
  type PersonalConversationGroupIntent,
  type PersonalConversationIntent,
  type PersonalConversationContentIntent,
  type PersonalConversationFileIntent,
  type PersonalConversationHistory,
  type PersonalConversationMessage,
  type PersonalConversationMessageWindow,
  type PersonalConversationProfile,
  type PersonalConversationRuntimePort,
  personalConversationError,
  personalParticipantKey,
  reconcilePersonalGroupPending,
  reconcilePersonalPending,
  reconcilePersonalContentPending,
  reconcilePersonalFilePending,
} from "../../platform/personal-conversation-runtime.js";
import { readConversationHistoryWindow, type ConversationDisplayCacheEntry } from "../../platform/conversation-history-window.js";
import {
  conversationFileLegacyBody,
  preparePastedConversationImage,
  selectConversationFiles,
  selectConversationImages,
  type ConversationFilesCapabilitiesV1,
  type ConversationFileMetadataPageV1,
} from "../../platform/conversation-media-runtime.js";
import { clipboardImageFromPaste } from "../../platform/conversation-attachment-ingress.js";
import { canonicalConversationJson, composeHumanConversationContent } from "../../platform/conversation-content.js";
import {
  conversationThreadAuthority,
  type ConversationReplyTarget,
  useConversationComposer,
} from "./conversation-authority.js";
import { ConversationMarkdownTools, useConversationMarkdownInput } from "./conversation-markdown-input.js";
import { ConversationMessageContent, ConversationMessageCopy, ConversationFileDrafts, ConversationImageDrafts } from "./conversation-message-content.js";
import { ConversationReplyContext, ConversationReplyDraft } from "./conversation-reply.js";
import { ConversationMessageAuthor } from "./conversation-message-author.js";
import { ConversationMessageViewport, useConversationMessageScroll } from "./conversation-message-viewport.js";
import { frameworkOutputKey, needsEarlierFrameworkOutput, presentFrameworkOutputs } from "./framework-conversation-state.js";
import { FrameworkOutputDeliveryNotice } from "./framework-output-delivery-notice.js";
import { ConversationContactAction, ConversationContactActions } from "./conversation-contact-actions.js";
import { useConversationContactsResize } from "./conversation-contacts-resize.js";
import { ConversationSidebarHeader, ConversationSidebarLink, type ConversationSidebarParent } from "./conversation-sidebar.js";
import { ConversationStickerPicker } from "./conversation-sticker-picker.js";
import type { ConversationStickerStage } from "../../platform/conversation-sticker-runtime.js";
import {
  PersonalGroupDissolveButton,
  PersonalGroupMembersMenu,
  PersonalGroupPendingList,
  PersonalGroupToolbar,
  readPersonalGroups,
} from "./personal-conversation-groups.js";
import type {
  ConversationProjectionObserver,
  ConversationProjectionTarget,
} from "./projection-target.js";
import type { ConversationVisibleObserver } from "./visible-conversation.js";
import "./personal-conversation.css";
import type { ConversationSessionSummary } from "../../platform/conversation-session-runtime.js";
import { useWorkspaceRoster, WorkspaceMemberList } from "../../components/server/workspace-member-list.js";
import type { WorkspaceRosterRuntime } from "../../platform/workspace-roster-runtime.js";
import type { RenderEmbeddedConversationSessions } from "./unified-conversation.js";

type NativeConversationEntry = Readonly<{
  label: string;
  avatar?: string | null | undefined;
  onRefreshAiAppearance?: (() => Promise<void> | void) | undefined;
  projection?: Extract<ConversationProjectionTarget, { kind: "native" }> | undefined;
  hasSidebar?: boolean | undefined;
  render: (active: boolean, parent?: ConversationSidebarParent) => ReactNode;
}>;

function personalOutputSourceKey(message: PersonalConversationMessage): string {
  return JSON.stringify([message.conversation_id, personalParticipantKey(message.author)]);
}

function personalReplyTarget(message: PersonalConversationMessage): ConversationReplyTarget {
  return { message_id: message.message_id, author_display_name: message.author.display_name, body_text: message.body };
}

function personalSendError(cause: unknown, replying: boolean): string {
  return replying && cause instanceof DesktopRuntimeError && cause.code === "workspace.not_found"
    ? "无法在当前会话核验引用，消息未发送；内容已保留。"
    : personalConversationError(cause);
}

export function localRelatedConversation(
  workspaceId: string,
  self: PersonalConversationAuthor | null,
  contacts: readonly PersonalConversationContact[],
): PersonalConversationContact | undefined {
  if (self?.source_workspace_id !== workspaceId) return undefined;
  return contacts.find(
    (contact) =>
      contact.source_device_id === self.source_device_id &&
      contact.source_workspace_id === workspaceId,
  );
}

export function PersonalConversationWorkspace({
  active,
  workspaceId,
  workspaceName,
  runtimeScope,
  runtime: suppliedRuntime,
  presentation,
  nativeConversation,
  rosterRuntime,
  localHost = false,
  privateConversation,
  onVisibleMessages,
  onProjectionTarget,
  hideAiContacts = false,
  renderBeichenSessions,
  sidebarParent,
}: Readonly<{
  active: boolean;
  workspaceId: string;
  workspaceName: string;
  runtimeScope: string;
  runtime?: PersonalConversationRuntimePort | undefined;
  presentation?: "split" | "contacts" | undefined;
  nativeConversation?: NativeConversationEntry | undefined;
  rosterRuntime?: WorkspaceRosterRuntime | undefined;
  localHost?: boolean | undefined;
  privateConversation: (active: boolean, parent: ConversationSidebarParent) => ReactNode;
  onVisibleMessages?: ConversationVisibleObserver | undefined;
  onProjectionTarget?: ConversationProjectionObserver | undefined;
  hideAiContacts?: boolean | undefined;
  renderBeichenSessions?: RenderEmbeddedConversationSessions | undefined;
  sidebarParent?: ConversationSidebarParent | undefined;
}>) {
  const runtime = useMemo(
    () => suppliedRuntime ?? createPersonalConversationRuntime(),
    [suppliedRuntime],
  );
  return (
    <PersonalConversationSurface
      key={`${runtimeScope}:${workspaceId}`}
      active={active}
      workspaceId={workspaceId}
      workspaceName={workspaceName}
      runtime={runtime}
      presentation={presentation}
      nativeConversation={nativeConversation}
      rosterRuntime={rosterRuntime}
      localHost={localHost}
      relatedConversation={privateConversation}
      onVisibleMessages={onVisibleMessages}
      onProjectionTarget={onProjectionTarget}
      hideAiContacts={hideAiContacts}
      renderBeichenSessions={renderBeichenSessions}
      sidebarParent={sidebarParent}
    />
  );
}

export { personalConversationError } from "../../platform/personal-conversation-runtime.js";

export async function readDirectory(
  runtime: PersonalConversationRuntimePort,
  workspaceId: string,
): Promise<PersonalConversationDirectory> {
  const first = await runtime.directory(workspaceId);
  const contacts = [...first.contacts];
  const cursors = new Set<string>();
  let cursor = first.next_cursor;
  while (cursor !== null) {
    if (cursors.has(cursor) || cursors.size >= 32)
      throw new Error("Invalid personal directory cursor");
    cursors.add(cursor);
    const page = await runtime.directory(workspaceId, cursor);
    if (
      page.public_conversation_id !== first.public_conversation_id ||
      page.directory_revision !== first.directory_revision
    )
      throw new Error("Personal directory changed during pagination");
    contacts.push(...page.contacts);
    cursor = page.next_cursor;
  }
  const ids = new Set<string>();
  for (const entry of contacts) {
    if (ids.has(entry.actor_id)) throw new Error("Duplicate personal actor");
    ids.add(entry.actor_id);
  }
  return { ...first, contacts, next_cursor: null };
}

export function PersonalConversationSurface({
  active = true,
  workspaceId,
  workspaceName,
  runtime,
  presentation = "split",
  nativeConversation,
  relatedConversation,
  rosterRuntime,
  localHost = false,
  onVisibleMessages,
  onProjectionTarget,
  managedSession,
  hideAiContacts = false,
  renderBeichenSessions,
  sidebarParent,
}: Readonly<{
  active?: boolean;
  workspaceId: string;
  workspaceName: string;
  runtime: PersonalConversationRuntimePort;
  presentation?: "split" | "contacts" | undefined;
  nativeConversation?: NativeConversationEntry | undefined;
  relatedConversation?: ((active: boolean, parent: ConversationSidebarParent) => ReactNode) | undefined;
  rosterRuntime?: WorkspaceRosterRuntime | undefined;
  localHost?: boolean | undefined;
  onVisibleMessages?: ConversationVisibleObserver | undefined;
  onProjectionTarget?: ConversationProjectionObserver | undefined;
  managedSession?: ConversationSessionSummary | undefined;
  hideAiContacts?: boolean | undefined;
  renderBeichenSessions?: RenderEmbeddedConversationSessions | undefined;
  sidebarParent?: ConversationSidebarParent | undefined;
}>) {
  const managedId = managedSession?.session.conversation_id;
  const managedActorId = managedSession?.target.kind === "actor" ? managedSession.target.actor_id : undefined;
  const [view, setView] = useState<"native" | "shared" | "related" | "sessions">(
    nativeConversation === undefined || nativeConversation.hasSidebar ? "shared" : "native",
  );
  const contactsLayout = useConversationContactsResize(active && managedId === undefined, presentation);
  const { mobilePane, showPane } = contactsLayout;
  const [sessionActorId, setSessionActorId] = useState<string | null>(null);
  const [showMembers, setShowMembers] = useState(false);
  const hasNativeConversation = nativeConversation !== undefined;
  const hasRelatedConversation = relatedConversation !== undefined;
  const useSourceSidebar = view === "sessions" || (view === "related" && hasRelatedConversation) ||
    (view === "native" && nativeConversation?.hasSidebar === true);
  useEffect(() => {
    if (
      (view === "native" && !hasNativeConversation) ||
      (view === "related" && !hasRelatedConversation)
    )
      setView("shared");
  }, [view, hasNativeConversation, hasRelatedConversation]);
  const [directory, setDirectory] =
    useState<PersonalConversationDirectory | null>(null);
  const [cachedConversations, setCachedConversations] = useState<readonly ConversationDisplayCacheEntry[]>([]);
  const [sourceReady, setSourceReady] = useState(localHost);
  const [self, setSelf] = useState<PersonalConversationAuthor | null>(null);
  const [groups, setGroups] = useState<readonly PersonalConversationGroup[]>(
    [],
  );
  const [canManageGroups, setCanManageGroups] = useState(false);
  const [bindingFence, setBindingFence] = useState<string | null>(null);
  const [pendingGroups, setPendingGroups] = useState<
    readonly PersonalConversationGroupIntent[]
  >([]);
  const [selectedId, setSelectedId] = useState<string | null>(managedId ?? null);
  const [profiles, setProfiles] = useState<
    ReadonlyMap<string, PersonalConversationProfile>
  >(new Map());
  const [messageWindow, setMessageWindow] = useState<PersonalConversationMessageWindow>({
    messages: [], olderCursor: null, needsPageBoundary: false,
  });
  const { messages, olderCursor } = messageWindow;
  const [pending, setPending] = useState<readonly PersonalConversationIntent[]>(
    [],
  );
  const [contentPending, setContentPending] = useState<readonly PersonalConversationContentIntent[]>([]);
  const [filePending, setFilePending] = useState<readonly PersonalConversationFileIntent[]>([]);
  const [fileSupport, setFileSupport] = useState<"unknown" | "supported" | "unsupported">("unknown");
  const [pickingFiles, setPickingFiles] = useState(false);
  const [pickingImages,setPickingImages]=useState(false);
  const [browsingEarlier, setBrowsingEarlier] = useState(false);
  const browsingEarlierRef = useRef(false);
  const [mediaSupport, setMediaSupport] = useState<"unknown" | "supported" | "unsupported">("unknown");
  const [presentationSource, setPresentationSource] = useState<Readonly<{
    runtime: PersonalConversationRuntimePort;
    workspaceId: string;
    conversationId: string;
    bindingFence: string;
  }> | null>(null);
  const [loading, setLoading] = useState(true);
  const [refreshing, setRefreshing] = useState(false);
  const [query, setQuery] = useState("");
  const bodyActive =
    active && (managedId !== undefined || !contactsLayout.singlePane || mobilePane === "chat");
  const bodyActiveRef = useRef(bodyActive);
  bodyActiveRef.current = bodyActive;
  const [error, setError] = useState<string | null>(null);
  const mounted = useRef(false);
  const generation = useRef(0);
  const selectedRef = useRef(selectedId);
  const viewRef = useRef(view);
  viewRef.current = view;
  const historyGeneration = useRef(0);
  const historyAnchors = useRef(new Map<string, string | null>());
  const durableOutputPrefixes = useRef(new Set<string>());
  const cacheBindings = useRef(new Map<string, string>());
  const cachedMessages = useRef(new Map<string, readonly PersonalConversationMessage[]>());
  const cacheWriteFlights = useRef(new Map<string, Promise<void>>());
  const cacheDescriptions = useRef(new Map<string, Pick<ConversationDisplayCacheEntry, "display_title" | "conversation_kind">>());
  const pendingFlight = useRef<Promise<void> | null>(null);
  const refreshFlight = useRef<{ generation: number; promise: Promise<void> } | null>(null);
  const profilesRef = useRef(profiles);
  profilesRef.current = profiles;
  selectedRef.current = selectedId;
  const composer = useConversationComposer(
    runtime,
    workspaceId,
    `personal:${selectedId ?? "none"}`,
  );
  const replyScope = useRef({ authority: composer.authority, bindingFence, view });
  useLayoutEffect(() => {
    const previous = replyScope.current;
    if (previous.authority !== composer.authority || previous.bindingFence !== bindingFence || previous.view !== view) {
      previous.authority.setReplyingTo((current) => current?.binding_fence === previous.bindingFence ? null : current);
      replyScope.current = { authority: composer.authority, bindingFence, view };
    }
  }, [composer.authority, bindingFence, view]);
  const selectedContact =
    directory?.contacts.find((entry) => managedId === undefined ? entry.conversation_id === selectedId : entry.actor_id === managedActorId) ??
    null;
  const sessionActor = directory?.contacts.find((entry) => entry.actor_id === sessionActorId && entry.actor_kind === "ai");
  const sessionTarget = useMemo(() => sessionActorId === null ? null : { kind: "actor" as const, actor_id: sessionActorId }, [sessionActorId]);
  const sessionPort = useMemo(() => runtime.sessionDirectory?.(workspaceId), [runtime, workspaceId]);
  // Existing related/history entries may read the default thread, but new AI sends require a selected session.
  const readOnly = managedSession?.capabilities.send === false || (renderBeichenSessions !== undefined && selectedContact?.actor_kind === "ai");
  const selectedGroup =
    groups.find((entry) => entry.conversation_id === selectedId) ?? null;
  const selectedCached = cachedConversations.find((entry) => entry.conversation_id === selectedId);
  const isPublic =
    directory !== null && directory.public_conversation_id === selectedId;
  const selectedProfile =
    selectedContact === null
      ? undefined
      : profiles.get(profileKey(selectedContact));
  const title = isPublic
    ? "工作区公屏"
    : (selectedGroup?.display_name ??
      selectedProfile?.display_name ??
      selectedContact?.display_name ??
      selectedCached?.display_title ??
      "未确认会话");
  const knownConversation =
    sourceReady && (isPublic || selectedContact !== null || selectedGroup !== null);
  const canReply = bodyActive && view === "shared" && !readOnly && knownConversation && self !== null &&
    presentationSource?.runtime === runtime && presentationSource.workspaceId === workspaceId &&
    presentationSource.conversationId === selectedId && presentationSource.bindingFence === bindingFence;
  const replyingTo = composer.replyingTo?.binding_fence === bindingFence ? composer.replyingTo : null;
  const visibleRows = useMemo(() => messages.filter((entry) => entry.conversation_id === selectedId), [messages, selectedId]);
  const rowsById = useMemo(() => new Map(visibleRows.map((entry) => [entry.message_id, entry])), [visibleRows]);
  const presentedMessages = useMemo(() => presentFrameworkOutputs(visibleRows, (entry) => entry.body,
    (entry) => entry.author.actor_kind === "ai", personalOutputSourceKey), [visibleRows]);
  const messageScroll = useConversationMessageScroll(
    bodyActive && view === "shared" && selectedId !== null ? JSON.stringify([workspaceId, bindingFence, selectedId]) : null,
    visibleRows,
    browsingEarlier,
  );
  const { anchorPrepend, followLatest } = messageScroll;
  const markdownInput = useConversationMarkdownInput({
    scopeKey: JSON.stringify([workspaceId, bindingFence, selectedId]),
    draft: composer.draft,
    setDraft: composer.setDraft,
    disabled: !bodyActive || readOnly || composer.sending || self === null || !knownConversation,
  });

  useEffect(() => {
    if (localHost || runtime.listDisplayCache === undefined) return;
    let current = true;
    void runtime.listDisplayCache(workspaceId).then((entries) => {
      if (!current) return;
      setCachedConversations(entries);
      for (const entry of entries) cacheDescriptions.current.set(entry.conversation_id, entry);
      setSelectedId((existing) => existing ?? entries[0]?.conversation_id ?? null);
    }).catch(() => undefined);
    return () => { current = false; };
  }, [runtime, workspaceId, localHost]);

  const loadHistory = useCallback(
    async (conversationId: string, cursor: string | null, replace: boolean) => {
      const ticket = historyGeneration.current;
      const isCurrent = () => mounted.current && ticket === historyGeneration.current && selectedRef.current === conversationId;
      if (replace && !localHost && runtime.readDisplayCache !== undefined) {
        try {
          const cached = await runtime.readDisplayCache(workspaceId, conversationId);
          if (!isCurrent()) return;
          cacheBindings.current.set(conversationId, cached.binding_fence);
          cachedMessages.current.set(conversationId, cached.messages);
          historyAnchors.current.set(conversationId, cached.anchor_message_id);
          if (cached.messages.length > 0) {
            setMessageWindow({ messages: cached.messages, olderCursor: null, needsPageBoundary: true });
            setLoading(false);
          }
        } catch {
          // A cache failure cannot substitute another source or stop a source read.
        }
      }
      const [capabilities, presentation] = await Promise.all([
        runtime.contentCapabilities?.(workspaceId) ?? null,
        runtime.presentationCapabilities?.(workspaceId).catch(() => null) ?? null,
      ]);
      const presentationBinding = presentation?.version === 1 && presentation.reply_to_message_id === true &&
        presentation.message_parts === true && runtime.presentationHistory !== undefined
        ? (await runtime.context(workspaceId)).binding_fence : null;
      let files: ConversationFilesCapabilitiesV1 | null = null;
      try {
        files = await runtime.fileCapabilities?.(workspaceId) ?? null;
        if (isCurrent()) setFileSupport(files === null ? "unsupported" : "supported");
      } catch {
        // File descriptions are optional; the successfully authenticated body stays readable.
      }
      const readPage = async (before: string | null) => {
        const page = await (presentationBinding !== null
          ? runtime.presentationHistory!(workspaceId, conversationId, before)
          : capabilities !== null && runtime.contentHistory !== undefined
            ? runtime.contentHistory(workspaceId, conversationId, before)
            : runtime.history(workspaceId, conversationId, before)).catch((cause) => {
          if (isCurrent()) setPresentationSource(null);
          throw cause;
        });
        let metadata: ConversationFileMetadataPageV1 | null = null;
        if (files !== null && runtime.fileMetadata !== undefined && page.messages.length > 0) {
          try {
            metadata = await runtime.fileMetadata(workspaceId, conversationId, page.messages.map((entry) => entry.message_id));
          } catch {
            // Keep the source's legacy file marker until the next original refresh.
          }
        }
        const byId = new Map(metadata?.messages.map((entry) => [entry.message_id, entry.files]) ?? []);
        return { ...page, messages: page.messages.map((entry) => byId.has(entry.message_id)
          ? { ...entry, files: byId.get(entry.message_id)! } : entry), nextCursor: page.next_cursor };
      };
      const history = cursor !== null ? await readPage(cursor).then((page) => ({
        messages: page.messages, latestPage: page, oldestPage: page, anchorKey: historyAnchors.current.get(conversationId) ?? null,
      })) : await readConversationHistoryWindow<
        PersonalConversationMessage,
        PersonalConversationHistory & Readonly<{ nextCursor: string | null }>,
        string
      >(historyAnchors.current.get(conversationId) ?? null, readPage, (entry) => entry.message_id, isCurrent,
        (items) => needsEarlierFrameworkOutput(items, durableOutputPrefixes.current, personalOutputSourceKey));
      if (history === null || !isCurrent()) return;
      setMediaSupport(capabilities === null ? "unsupported" : "supported");
      setPresentationSource(presentationBinding === null ? null : { runtime, workspaceId, conversationId, bindingFence: presentationBinding });
      for (const entry of history.messages) {
        if (entry.response_ordinal !== 0) continue;
        const key = frameworkOutputKey(entry, personalOutputSourceKey);
        if (key !== undefined) durableOutputPrefixes.current.add(key);
      }
      if (cursor !== null) {
        anchorPrepend();
        browsingEarlierRef.current = true;
        setBrowsingEarlier(true);
      }
      setMessageWindow((current) =>
        mergePersonalMessageWindow(current, history.messages, conversationId,
          cursor === null ? "latest" : "earlier", history, replace, browsingEarlierRef.current),
      );
      if (cursor === null) historyAnchors.current.set(conversationId, history.anchorKey);
      if (!localHost && cursor === null) {
        const merged = mergePersonalMessages(cachedMessages.current.get(conversationId) ?? [], history.messages, conversationId).messages.slice(-160);
        cachedMessages.current.set(conversationId, merged);
        const binding = cacheBindings.current.get(conversationId);
        const description = cacheDescriptions.current.get(conversationId);
        if (binding !== undefined && description !== undefined && runtime.writeDisplayCache !== undefined) {
          const previous = cacheWriteFlights.current.get(conversationId) ?? Promise.resolve();
          let tracked: Promise<void>;
          tracked = previous.catch(() => undefined).then(() => runtime.writeDisplayCache!(
            workspaceId, conversationId, binding, merged, description.display_title, description.conversation_kind,
          )).catch(() => undefined).finally(() => {
            if (cacheWriteFlights.current.get(conversationId) === tracked) cacheWriteFlights.current.delete(conversationId);
          });
          cacheWriteFlights.current.set(conversationId, tracked);
        }
      }
    },
    [anchorPrepend, runtime, workspaceId, localHost],
  );

  const reconcile = useCallback((): Promise<void> => {
    if (pendingFlight.current !== null) return pendingFlight.current;
    const ticket = generation.current;
    let tracked: Promise<void>;
    tracked = Promise.all([reconcilePersonalPending(runtime, workspaceId), reconcilePersonalContentPending(runtime, workspaceId), reconcilePersonalFilePending(runtime, workspaceId)])
      .then(([result, contentResult, fileResult]) => {
        if (!mounted.current || ticket !== generation.current) return;
        setPending(result.unresolved);
        setContentPending(contentResult.unresolved);
        setFilePending(fileResult.unresolved);
        const published=[...result.published,...contentResult.published,...fileResult.published];
        for (const message of published) {
          const onlyPart = message.content?.parts.length === 1 ? message.content.parts[0] : undefined;
          if (onlyPart?.kind === "attachment" && onlyPart.attachment.metadata.sticker != null) continue;
          const authority = conversationThreadAuthority(
            runtime,
            workspaceId,
            `personal:${message.conversation_id}`,
          );
          const snapshot = authority.snapshot();
          const replyId = message.reply_to_message_id ?? null;
          if (snapshot.sending || (snapshot.replyingTo?.message_id ?? null) !== replyId) continue;
          if (message.files !== undefined && snapshot.files.length > 0 &&
            conversationFileLegacyBody(snapshot.draft.trim(), snapshot.files) === message.body &&
            canonicalConversationJson(snapshot.files) === canonicalConversationJson(message.files)) {
            authority.beginSend();
            authority.finishSend(true, snapshot.draft.trim(), replyId, undefined, snapshot.files);
          } else if (message.files === undefined && message.content === undefined && snapshot.files.length === 0 &&
            snapshot.attachments.length === 0 && snapshot.draft.trim() === message.body) {
            authority.beginSend();
            authority.finishSend(true, message.body, replyId);
          } else if (message.content !== undefined && snapshot.attachments.length > 0) {
            try {
              const submitted=composeHumanConversationContent(snapshot.draft.trim(),snapshot.attachments);
              if (canonicalConversationJson(submitted) === canonicalConversationJson(message.content)) {
                authority.beginSend();
                authority.finishSend(true,snapshot.draft.trim(),replyId,snapshot.attachments);
              }
            } catch {
              // A newer draft does not belong to the acknowledged original intent.
            }
          }
        }
        const conversationId = selectedRef.current;
        if (conversationId !== null && !browsingEarlierRef.current)
          setMessageWindow((current) =>
            mergePersonalMessageWindow(current, published, conversationId),
          );
      })
      .finally(() => {
        if (pendingFlight.current === tracked) pendingFlight.current = null;
      });
    pendingFlight.current = tracked;
    return tracked;
  }, [runtime, workspaceId]);

  const refreshDirectory = useCallback(async () => {
    const ticket = generation.current;
    const [next, context, nextGroups] = await Promise.all([
      readDirectory(runtime, workspaceId),
      runtime.context(workspaceId),
      readPersonalGroups(runtime, workspaceId),
    ]);
    if (!mounted.current || ticket !== generation.current) return;
    setDirectory(next);
    setProfiles((existing) => {
      const current = new Map<string, PersonalConversationProfile>();
      for (const contact of next.contacts) {
        const key = profileKey(contact);
        const profile = existing.get(key);
        if (profile?.revision === contact.profile_revision) current.set(key, profile);
      }
      return current;
    });
    setSelf(context.native_author);
    setCanManageGroups(context.can_manage_groups);
    setBindingFence(context.binding_fence);
    setGroups(nextGroups);
    setSourceReady(true);
    cacheDescriptions.current.set(next.public_conversation_id, { display_title: "工作区公屏", conversation_kind: "public_room" });
    for (const entry of next.contacts) cacheDescriptions.current.set(entry.conversation_id, { display_title: entry.display_name, conversation_kind: "direct" });
    for (const entry of nextGroups) cacheDescriptions.current.set(entry.conversation_id, { display_title: entry.display_name, conversation_kind: "group" });
    if (managedId !== undefined) {
      if (next.contacts.some((entry) => entry.actor_id === managedActorId)) setSelectedId(managedId);
      else setSelectedId(null);
      return;
    }
    setSelectedId((current) =>
      current !== null &&
      (current === next.public_conversation_id ||
        next.contacts.some((entry) => entry.conversation_id === current) ||
        nextGroups.some((entry) => entry.conversation_id === current))
        ? current
        : next.public_conversation_id,
    );
  }, [runtime, workspaceId, managedId, managedActorId]);

  const reconcileGroups = useCallback(async () => {
    const ticket = generation.current;
    const unresolved = await reconcilePersonalGroupPending(
      runtime,
      workspaceId,
    );
    if (mounted.current && ticket === generation.current)
      setPendingGroups(unresolved);
  }, [runtime, workspaceId]);

  const refresh = useCallback(() => {
    const ticket = generation.current;
    const running = refreshFlight.current;
    if (running?.generation === ticket) return running.promise;
    const selected = selectedRef.current;
    const promise = Promise.allSettled([
      refreshDirectory(),
      reconcile(),
      reconcileGroups(),
      selected === null ||
      viewRef.current !== "shared" ||
      !bodyActiveRef.current
        ? Promise.resolve()
        : loadHistory(selected, null, false),
    ]).then((results) => {
      if (!mounted.current || ticket !== generation.current) return;
      if (results[0]?.status === "rejected" && !localHost) setSourceReady(false);
      const failed = results.findIndex((result) => result.status === "rejected");
      const failure = results[failed];
      setError(
        failure?.status === "rejected"
          ? personalConversationError(failure.reason, failed === 1 || failed === 2 ? "receipt" : "read")
          : null,
      );
      setLoading(false);
    }).finally(() => {
      if (refreshFlight.current?.promise === promise) refreshFlight.current = null;
    });
    refreshFlight.current = { generation: ticket, promise };
    return promise;
  }, [refreshDirectory, reconcile, reconcileGroups, loadHistory, localHost]);

  useEffect(() => {
    mounted.current = true;
    const poller = createCompletionDrivenPoller(refresh, 8_000);
    if (active) poller.start();
    return () => {
      mounted.current = false;
      generation.current += 1;
      historyGeneration.current += 1;
      poller.stop();
    };
  }, [active, refresh]);

  useEffect(() => {
    if (!bodyActive || view !== "shared" || selectedId === null) return;
    historyGeneration.current += 1;
    durableOutputPrefixes.current.clear();
    setPresentationSource(null);
    cachedMessages.current.clear();
    cacheBindings.current.clear();
    setMessageWindow({ messages: [], olderCursor: null, needsPageBoundary: false });
    browsingEarlierRef.current = false;
    setBrowsingEarlier(false);
    setLoading(true);
    void loadHistory(selectedId, null, true)
      .catch((cause) => {
        if (mounted.current && selectedRef.current === selectedId)
          setError(personalConversationError(cause, "read"));
      })
      .finally(() => {
        if (mounted.current && selectedRef.current === selectedId)
          setLoading(false);
      });
  }, [bodyActive, view, selectedId, loadHistory]);

  useEffect(() => {
    if (!active || directory === null) return;
    let current = true;
    for (const contact of directory.contacts) {
      const key = profileKey(contact);
      const previous = profilesRef.current.get(key);
      if (previous?.revision === contact.profile_revision) continue;
      void runtime
        .profile(workspaceId, contact, previous?.revision)
        .then((profile) => {
          if (!current || !mounted.current || profile.not_modified) return;
          setProfiles((existing) => new Map(existing).set(key, profile));
        })
        .catch((cause) => {
          if (current && mounted.current)
            setError(personalConversationError(cause, "read"));
        });
    }
    return () => {
      current = false;
    };
  }, [active, directory, runtime, workspaceId]);

  const nativeWorkspaceId = nativeConversation?.projection?.workspaceId;
  const nativeConversationId = nativeConversation?.projection?.conversationId;
  useEffect(() => {
    if (view === "related" || view === "sessions" || (view === "native" && nativeConversationId === undefined)) return;
    onVisibleMessages?.(null);
    onProjectionTarget?.(
      bodyActive &&
        view === "native" &&
        nativeWorkspaceId !== undefined &&
        nativeConversationId !== undefined
        ? {
            kind: "native",
            workspaceId: nativeWorkspaceId,
            conversationId: nativeConversationId,
          }
        : bodyActive && view === "shared" && selectedId !== null && (isPublic || managedId !== undefined) && runtime.livePoll !== undefined
          ? { kind: "personal-thread", workspaceId, conversationId: selectedId, runtime }
          : null,
    );
    return () => {
      onVisibleMessages?.(null);
      onProjectionTarget?.(null);
    };
  }, [
    bodyActive,
    view,
    nativeWorkspaceId,
    nativeConversationId,
    selectedId,
    isPublic,
    managedId,
    workspaceId,
    runtime,
    onVisibleMessages,
    onProjectionTarget,
  ]);

  const send = async (event: FormEvent<HTMLFormElement>) => {
    event.preventDefault();
    const body = composer.draft.trim();
    const sentAttachments=composer.attachments;
    const sentFiles = composer.files;
    const replyId = replyingTo?.message_id;
    if (sentFiles.length > 0 && selectedContact?.actor_kind === "ai") {
      setError("当前北辰私聊暂不支持普通附件，内容已保留。");
      return;
    }
    if (
      readOnly || selectedId === null ||
      !knownConversation ||
      (replyId !== undefined && !canReply) ||
      (body.length === 0 && sentAttachments.length === 0 && sentFiles.length === 0) ||
      self === null
    )
      return;
    const lease = composer.authority.beginSend();
    if (lease === null) return;
    const conversationId = selectedId;
    const ticket = generation.current;
    let accepted = false;
    try {
      const content = sentAttachments.length === 0 ? null : composeHumanConversationContent(body,sentAttachments);
      if (sentFiles.length > 0 && (runtime.publishFiles === undefined || fileSupport !== "supported" || content !== null))
        throw new Error("当前会话暂不能发送这些附件。");
      if (content !== null && (mediaSupport !== "supported" || runtime.publishContent === undefined)) throw new Error("Conversation media is unavailable");
      const reply = replyId === undefined ? {} : { reply_to_message_id: replyId };
      const leaseTarget = replyId === undefined ? [workspaceId, conversationId] : [workspaceId, conversationId, replyId];
      const mutationId = lease.keyFor(sentFiles.length > 0
        ? canonicalConversationJson([...leaseTarget, body, sentFiles])
        : content === null
        ? JSON.stringify([...leaseTarget, body])
        : canonicalConversationJson([...leaseTarget,content]));
      const result = sentFiles.length > 0
        ? await runtime.publishFiles!(workspaceId, { conversation_id: conversationId, mutation_id: mutationId, text: body, files: sentFiles, ...reply })
        : content === null
        ? await runtime.publish(workspaceId, {conversation_id:conversationId,mutation_id:mutationId,body,...reply})
        : await runtime.publishContent!(workspaceId,{conversation_id:conversationId,mutation_id:mutationId,content,...reply});
      accepted = result.status === "published";
      if (
        mounted.current &&
        ticket === generation.current &&
        selectedRef.current === conversationId &&
        result.status === "published"
      ) {
        const wasBrowsingEarlier = browsingEarlierRef.current;
        if (wasBrowsingEarlier) {
          browsingEarlierRef.current = false;
          setBrowsingEarlier(false);
          historyAnchors.current.delete(conversationId);
        }
        followLatest();
        setMessageWindow((current) =>
          mergePersonalMessageWindow(wasBrowsingEarlier
            ? { messages: [], olderCursor: null, needsPageBoundary: true } : current, [result.message], conversationId),
        );
        setError(null);
      }
    } catch (cause) {
      if (mounted.current && ticket === generation.current && selectedRef.current === conversationId)
        setError(personalSendError(cause, replyId !== undefined));
    } finally {
      composer.authority.finishSend(accepted, body, replyId ?? null, sentAttachments, sentFiles);
      if (mounted.current && ticket === generation.current)
        void reconcile().catch((cause) =>
          setError(personalConversationError(cause)),
        );
    }
  };

  const sendSticker = async ({ contentAttachment }: ConversationStickerStage) => {
    if (readOnly || selectedId === null || !knownConversation || self === null ||
      mediaSupport !== "supported" || runtime.publishContent === undefined)
      throw new Error("Conversation media is unavailable");
    const authority = composer.authority;
    const lease = authority.beginSend();
    if (lease === null) throw new Error("Conversation is sending");
    const conversationId = selectedId;
    const ticket = generation.current;
    let accepted = false;
    try {
      const content = composeHumanConversationContent("", [contentAttachment]);
      const mutationId = lease.keyFor(canonicalConversationJson([workspaceId, conversationId, content]));
      const result = await runtime.publishContent(workspaceId, { conversation_id: conversationId, mutation_id: mutationId, content });
      accepted = result.status === "published";
      if (mounted.current && ticket === generation.current && selectedRef.current === conversationId && result.status === "published") {
        const wasBrowsingEarlier = browsingEarlierRef.current;
        if (wasBrowsingEarlier) {
          browsingEarlierRef.current = false;
          setBrowsingEarlier(false);
          historyAnchors.current.delete(conversationId);
        }
        followLatest();
        setMessageWindow((current) => mergePersonalMessageWindow(wasBrowsingEarlier
          ? { messages: [], olderCursor: null, needsPageBoundary: true } : current, [result.message], conversationId));
        setError(null);
      }
      return accepted;
    } catch (cause) {
      if (mounted.current && ticket === generation.current && selectedRef.current === conversationId)
        setError(personalConversationError(cause));
      throw cause;
    } finally {
      authority.finishMutation(accepted);
      if (mounted.current && ticket === generation.current)
        void reconcile().catch((cause) => setError(personalConversationError(cause)));
    }
  };

  const retry = async (intent: PersonalConversationIntent) => {
    if (intent.request.reply_to_message_id !== undefined && !canReply) return;
    const authority = conversationThreadAuthority(
      runtime,
      workspaceId,
      `personal:${intent.request.conversation_id}`,
    );
    if (authority.beginSend() === null) return;
    const ticket = generation.current;
    let accepted = false;
    try {
      const result = await runtime.publish(workspaceId, intent.request);
      accepted = result.status === "published";
      if (
        mounted.current &&
        ticket === generation.current &&
        result.status === "published"
      ) {
        if (selectedRef.current === intent.request.conversation_id)
          setMessageWindow((current) =>
            mergePersonalMessageWindow(
              current,
              [result.message],
              intent.request.conversation_id,
            ),
          );
        setError(null);
      }
    } catch (cause) {
      if (mounted.current && ticket === generation.current && selectedRef.current === intent.request.conversation_id)
        setError(personalSendError(cause, intent.request.reply_to_message_id !== undefined));
    } finally {
      const snapshot = authority.snapshot();
      const replyId = intent.request.reply_to_message_id ?? null;
      if ((snapshot.replyingTo?.message_id ?? null) === replyId && snapshot.attachments.length === 0 && snapshot.files.length === 0)
        authority.finishSend(accepted, intent.request.body, replyId);
      else authority.finishMutation(accepted);
      if (mounted.current && ticket === generation.current)
        void reconcile().catch((cause) =>
          setError(personalConversationError(cause)),
        );
    }
  };
  const retryContent = async (intent: PersonalConversationContentIntent) => {
    if (runtime.publishContent === undefined) return;
    const original=intent.request.request;
    if (original.reply_to_message_id !== undefined && !canReply) return;
    const authority=conversationThreadAuthority(runtime,workspaceId,`personal:${original.conversation_id}`);
    if (authority.beginSend() === null) return;
    const ticket=generation.current;
    let accepted=false;
    try {
      const result=await runtime.publishContent(workspaceId,{conversation_id:original.conversation_id,mutation_id:original.mutation_id,
        content:intent.request.content,...(original.reply_to_message_id === undefined ? {} : { reply_to_message_id: original.reply_to_message_id })});
      accepted=result.status === "published";
      if (mounted.current && ticket === generation.current && result.status === "published" && selectedRef.current === original.conversation_id)
        setMessageWindow((current) => mergePersonalMessageWindow(current,[result.message],original.conversation_id));
    } catch (cause) {
      if (mounted.current && ticket === generation.current && selectedRef.current === original.conversation_id)
        setError(personalSendError(cause, original.reply_to_message_id !== undefined));
    } finally {
      authority.finishMutation(accepted);
      if (mounted.current && ticket === generation.current) void reconcile().catch((cause) => setError(personalConversationError(cause)));
    }
  };

  const select = (conversationId: string) => {
    setView("shared");
    setSelectedId(conversationId);
    showPane("chat");
  };
  const selectContact = (contact: PersonalConversationContact) => {
    if (contact.actor_kind !== "ai" || renderBeichenSessions === undefined) {
      select(contact.conversation_id);
      return;
    }
    setSessionActorId(contact.actor_id);
    setView("sessions");
    showPane("chat");
  };
  const localRelated =
    nativeConversation === undefined
      ? undefined
      : localRelatedConversation(workspaceId, self, directory?.contacts ?? []);
  const search = query.trim().toLocaleLowerCase();
  const showNative =
    nativeConversation !== undefined &&
    `${nativeConversation.label} 本机`
      .toLocaleLowerCase()
      .includes(search);
  const showPublic = directory !== null && "工作区公屏 同源工作区".includes(search);
  const contacts = (directory?.contacts ?? []).filter(
    (entry) =>
      !hideAiContacts && entry !== localRelated &&
      `${profiles.get(profileKey(entry))?.display_name ?? entry.display_name} ${entry.display_name} ${entry.source_device_id} ${entry.source_workspace_id}`
        .toLocaleLowerCase()
        .includes(search),
  );
  const roster = useWorkspaceRoster(
    rosterRuntime,
    { kind: "personal", workspaceId, localHost },
    active && !useSourceSidebar && !showMembers && contacts.length > 0 && managedId === undefined &&
      (!contactsLayout.singlePane || mobilePane === "contacts"),
  );
  // A connected device may not have enabled its assistant. Never match by name.
  const contactDevices = useMemo(() => {
    const labels = new Map<string, string>();
    for (const row of roster?.rows ?? []) {
      const actor = row.personalActor;
      if (!actor) continue;
      const status = !actor.accepting ? "未接收" : row.state === "disconnected" ? "离线" : "";
      labels.set(profileKey(actor), status ? `${status} · ${row.label}` : row.label);
    }
    return labels;
  }, [roster]);
  const visibleGroups = groups.filter((entry) =>
    entry.display_name
      .toLocaleLowerCase()
      .includes(search),
  );
  const visibleCached = cachedConversations.filter((entry) =>
    (!hideAiContacts || entry.conversation_kind !== "direct") &&
    entry.conversation_id !== directory?.public_conversation_id &&
    !directory?.contacts.some((contact) => contact.conversation_id === entry.conversation_id) &&
    !groups.some((group) => group.conversation_id === entry.conversation_id) &&
    entry.display_title.toLocaleLowerCase().includes(search));
  const showLocalHistory = localRelated !== undefined && "本机北辰的工作区会话 历史".includes(search);
  const selectedPending = pending.filter(
    (intent) => intent.request.conversation_id === selectedId,
  );
  const selectedContentPending=contentPending.filter((intent) => intent.request.request.conversation_id === selectedId);
  const selectedFilePending = filePending.filter((intent) => intent.request.request.conversation_id === selectedId);
  const pickFiles = async () => {
    if (pickingFiles || pickingImages || composer.sending || !knownConversation) return;
    const authority = composer.authority;
    setPickingFiles(true);
    try {
      authority.addFiles(await selectConversationFiles(4 - authority.snapshot().files.length));
    } catch (cause) {
      setError(cause instanceof Error ? cause.message : "附件未添加，请重试。");
    } finally {
      setPickingFiles(false);
    }
  };

  const pickImages = async (pasted?: File) => {
    if (pickingImages || pickingFiles || !active) return;
    const authority = composer.authority;
    const { sending, files, attachments } = authority.snapshot();
    if (sending || !knownConversation || mediaSupport !== "supported" || runtime.publishContent === undefined || files.length > 0) {
      if (pasted !== undefined) setError("当前会话暂不能添加图片。");
      return;
    }
    if (attachments.length >= 4) {
      if (pasted !== undefined) setError("每条消息最多添加 4 张图片。");
      return;
    }
    setPickingImages(true);
    try {
      const selected = pasted === undefined ? await selectConversationImages(4 - attachments.length) : [await preparePastedConversationImage(pasted)];
      if (authority.snapshot().files.length > 0) throw new Error("图片和普通附件不能放在同一条消息中。");
      for (const attachment of selected) authority.addAttachment(attachment);
    } catch (cause) {
      if (mounted.current && selectedRef.current === selectedId) setError(pasted === undefined && cause instanceof Error
        ? cause.message : "图片未添加。请使用 PNG、JPEG、WebP 或 GIF 图片，每张不超过 32 MB。");
    } finally { setPickingImages(false); }
  };
  const handleRefresh = async () => {
    if (refreshing) return;
    setRefreshing(true);
    try {
      const results = await Promise.allSettled([
        refresh(),
        Promise.resolve().then(() => nativeConversation?.onRefreshAiAppearance?.()),
      ]);
      const failed = results.find((result) => result.status === "rejected");
      if (mounted.current && failed?.status === "rejected")
        setError(personalConversationError(failed.reason, "read"));
    } finally {
      if (mounted.current) setRefreshing(false);
    }
  };
  const returnToLatest = async () => {
    if (selectedId === null || loading) return;
    historyGeneration.current += 1;
    durableOutputPrefixes.current.clear();
    historyAnchors.current.delete(selectedId);
    browsingEarlierRef.current = false;
    setBrowsingEarlier(false);
    followLatest();
    setMessageWindow({ messages: [], olderCursor: null, needsPageBoundary: false });
    setLoading(true);
    try {
      await loadHistory(selectedId, null, true);
    } catch (cause) {
      setError(personalConversationError(cause, "read"));
    } finally {
      if (mounted.current) setLoading(false);
    }
  };
  const hasMessageSource = (entry: PersonalConversationMessage) => bodyActive && sourceReady &&
    !messageWindow.needsPageBoundary && entry.conversation_id === selectedId;
  const replyContext = (id: string | undefined) => {
    if (id === undefined) return null;
    const original = rowsById.get(id);
    return <ConversationReplyContext target={original === undefined ? null : personalReplyTarget(original)} />;
  };
  const beginReply = (entry: PersonalConversationMessage) => {
    if (!canReply || bindingFence === null || composer.sending || markdownInput.tools.composing() || !hasMessageSource(entry)) return;
    composer.setReplyingTo({ ...personalReplyTarget(entry), binding_fence: bindingFence });
    markdownInput.textarea.ref.current?.focus({ preventScroll: true });
  };
  const cancelReply = () => {
    if (composer.sending || markdownInput.tools.composing()) return;
    composer.setReplyingTo(null);
    markdownInput.textarea.ref.current?.focus({ preventScroll: true });
  };
  const sourceParent: ConversationSidebarParent = {
    label: "返回个人工作区对话",
    onBack: () => { setView("shared"); showPane("contacts"); },
  };
  return (
    <section
      ref={contactsLayout.surfaceRef}
      className="conversation-module personal-conversation"
      aria-label="个人工作区对话"
      data-mobile-pane={mobilePane}
      data-presentation={presentation}
      data-managed={managedId !== undefined}
      data-single-pane={managedId === undefined && contactsLayout.singlePane ? "true" : undefined}
      data-contacts-compact={contactsLayout.compact ? "true" : undefined}
      data-resizing-contacts={contactsLayout.resizing ? "true" : undefined}
      style={contactsLayout.style}
    >
      {useSourceSidebar ? <div className="conversation-sidebar__scope">
        {view === "related" && relatedConversation !== undefined ? relatedConversation(active, sourceParent)
          : view === "native" && nativeConversation !== undefined ? nativeConversation.render(active, sourceParent)
          : renderBeichenSessions && sessionActor && sessionTarget && sessionPort ? renderBeichenSessions({
            active, authority: "personal", workspaceId, target: sessionTarget, port: sessionPort, parent: sourceParent,
            name: profiles.get(profileKey(sessionActor))?.display_name ?? sessionActor.display_name,
            renderSession: (summary, detailActive) => <PersonalConversationSurface key={summary.session.conversation_id}
              active={detailActive} workspaceId={workspaceId} workspaceName={workspaceName} runtime={runtime}
              rosterRuntime={rosterRuntime} localHost={localHost} managedSession={summary}
              onVisibleMessages={onVisibleMessages} onProjectionTarget={onProjectionTarget} />,
          }) : <>
            <ConversationSidebarHeader title="北辰会话" parent={sourceParent} />
            <p className="conversation-module__state" role="status">会话来源暂不可用</p>
          </>}
      </div> : <>
      {managedId === undefined && <aside id={contactsLayout.contactsId} className="conversation-module__contacts" aria-label="个人工作区会话列表">
        <ConversationSidebarHeader title={showMembers ? "成员名单" : "对话"} subtitle={workspaceName}
          parent={showMembers ? { label: "返回会话列表", onBack: () => setShowMembers(false) } : sidebarParent}>
          <ConversationContactActions>{(close) => <>
            <ConversationContactAction
              label="刷新对话与回执"
              disabled={refreshing}
              onClick={() => { void handleRefresh(); close(); }}
            >
              {refreshing ? (
                <LoaderCircle className="spin" size={16} />
              ) : (
                <RefreshCw size={16} />
              )}
            </ConversationContactAction>
            <PersonalGroupToolbar
              runtime={runtime}
              workspaceId={workspaceId}
              self={self}
              canManage={canManageGroups}
              onCreated={async (group) => {
                await refreshDirectory();
                select(group.conversation_id);
              }}
            />
            {view !== "shared" || selectedGroup === null ? null : (
              <>
                <PersonalGroupMembersMenu
                  runtime={runtime}
                  workspaceId={workspaceId}
                  group={selectedGroup}
                />
                {self !== null &&
                personalParticipantKey(self) ===
                  personalParticipantKey(selectedGroup.creator) ? (
                  <PersonalGroupDissolveButton
                    runtime={runtime}
                    workspaceId={workspaceId}
                    group={selectedGroup}
                    onDissolved={() => {
                      setGroups((current) =>
                        current.filter(
                          (entry) =>
                            entry.conversation_id !==
                            selectedGroup.conversation_id,
                        ),
                      );
                      setSelectedId(directory?.public_conversation_id ?? null);
                    }}
                  />
                ) : null}
              </>
            )}
          </>}</ConversationContactActions>
        </ConversationSidebarHeader>
        {!showMembers && <label className="conversation-module__search">
          <Search size={15} aria-hidden="true" />
          <span className="visually-hidden">搜索联系人与群聊</span>
          <input
            type="search"
            value={query}
            placeholder="搜索联系人与群聊"
            onChange={(event) => setQuery(event.currentTarget.value)}
          />
          {query === "" ? null : (
            <button
              type="button"
              title="清除搜索"
              aria-label="清除搜索"
              onClick={() => setQuery("")}
            >
              <X size={13} />
            </button>
          )}
        </label>}
        <div className="conversation-module__contact-list">
          {showMembers && rosterRuntime !== undefined ? (
            <WorkspaceMemberList
              runtime={rosterRuntime}
              active={active}
              source={{ kind: "personal", workspaceId, localHost }}
            />
          ) : (
            <>
              <div className="conversation-sidebar__links">
                {relatedConversation && <ConversationSidebarLink label="其他已有会话" icon={<History size={16} aria-hidden="true" />}
                  onClick={() => { setView("related"); setShowMembers(false); }} />}
                {rosterRuntime && <ConversationSidebarLink label="成员名单" icon={<Users size={16} aria-hidden="true" />}
                  onClick={() => setShowMembers(true)} />}
              </div>
              {!showNative || nativeConversation === undefined ? null : (
                <PersonalContact
                  active={
                    view === "native" ||
                    (view === "shared" && selectedContact === localRelated)
                  }
                  label={nativeConversation.label}
                  meta="本机"
                  icon={nativeConversation.avatar ? (
                    <img className="conversation-module__contact-avatar" src={nativeConversation.avatar} alt="" />
                  ) : <Bot size={19} />}
                  onClick={() => {
                    setView("native");
                    showPane("chat");
                  }}
                />
              )}
              {directory === null ? (
                <p className="conversation-module__state">
                  {loading ? "正在读取工作区" : "工作区暂不可用"}
                </p>
              ) : showPublic ? (
                <PersonalContact
                  active={view === "shared" && isPublic}
                  label="工作区公屏"
                  meta="同源工作区"
                  icon={<Users size={19} />}
                  onClick={() => select(directory.public_conversation_id)}
                />
              ) : null}
              {contacts.length > 0 && <p className="conversation-module__group-label">联系人</p>}
              {contacts.map((entry) => (
                <PersonalContact
                  key={profileKey(entry)}
                  active={view === "shared" && selectedId !== null && entry.conversation_id === selectedId}
                  label={
                    profiles.get(profileKey(entry))?.display_name ??
                    entry.display_name
                  }
                  meta={contactDevices.get(profileKey(entry)) ?? entry.source_device_id.slice(0, 8)}
                  icon={
                    profiles.get(profileKey(entry))?.avatar_data_url ? (
                      <img
                        className="conversation-module__contact-avatar"
                        src={
                          profiles.get(profileKey(entry))?.avatar_data_url ?? ""
                        }
                        alt=""
                      />
                    ) : (
                      <Bot size={19} />
                    )
                  }
                  onClick={() => selectContact(entry)}
                />
              ))}
              {visibleGroups.length > 0 && <p className="conversation-module__group-label">群聊</p>}
              {visibleGroups.map((entry) => (
                <PersonalContact
                  key={entry.conversation_id}
                  active={
                    view === "shared" && entry.conversation_id === selectedId
                  }
                  label={entry.display_name}
                  meta={`${entry.member_count} 位成员`}
                  icon={<Users size={19} />}
                  onClick={() => select(entry.conversation_id)}
                />
              ))}
              {(visibleCached.length > 0 || showLocalHistory) && <p className="conversation-module__group-label">历史</p>}
              {showLocalHistory && localRelated && <PersonalContact label="本机北辰的工作区会话" meta="历史会话"
                active={view === "shared" && selectedId === localRelated.conversation_id}
                icon={<History size={19} />} onClick={() => select(localRelated.conversation_id)} />}
              {visibleCached.map((entry) => <PersonalContact
                key={`cached:${entry.conversation_id}`}
                active={view === "shared" && selectedId === entry.conversation_id}
                label={entry.display_title}
                meta="缓存会话"
                icon={<History size={19} />}
                onClick={() => select(entry.conversation_id)}
              />)}
              {search !== "" && !showNative && !showPublic && !showLocalHistory &&
              contacts.length === 0 && visibleGroups.length === 0 && visibleCached.length === 0 ? (
                <p className="conversation-module__search-empty">
                  没有匹配的联系人或群聊
                </p>
              ) : null}
              {pending.length === 0 ? null : (
                <>
                  <p className="conversation-module__group-label">未确认发送</p>
                  {pending.map((intent) => (
                    <PersonalContact
                      key={intent.request.mutation_id}
                      active={intent.request.conversation_id === selectedId}
                      label={intent.request.body}
                      meta="待检查回执"
                      icon={<RotateCw size={17} />}
                      onClick={() => select(intent.request.conversation_id)}
                    />
                  ))}
                </>
              )}
              <PersonalGroupPendingList
                runtime={runtime}
                workspaceId={workspaceId}
                intents={pendingGroups}
                bindingFence={bindingFence}
                onReconciled={async () => {
                  await Promise.all([refreshDirectory(), reconcileGroups()]);
                }}
              />
            </>
          )}
        </div>
      </aside>}
      {managedId === undefined && <hr className="conversation-module__splitter" {...contactsLayout.separator} />}
      <div className="conversation-module__chat">
        <button
          ref={contactsLayout.backRef}
          className="conversation-module__mobile-back"
          type="button"
          aria-controls={contactsLayout.contactsId}
          title="返回会话列表"
          onClick={() => showPane("contacts")}
        >
          <ChevronLeft size={18} aria-hidden="true" />
          <span>返回会话列表</span>
        </button>
        {view === "native" && nativeConversation !== undefined ? (
          nativeConversation.render(bodyActive)
        ) : (
          <>
            <ConversationMessageViewport
              scroll={messageScroll}
              label={title}
              onLoadLatest={browsingEarlier ? () => void returnToLatest() : undefined}
              loadingEarlier={browsingEarlier && loading}
            >
              {!sourceReady && visibleRows.length > 0 ? <p className="conversation-module__state" role="status">缓存会话</p> : null}
              {olderCursor === null || selectedId === null ? null : (
                <button
                  className="conversation-module__older"
                  type="button"
                  disabled={loading}
                  onClick={() => {
                    setLoading(true);
                    void loadHistory(selectedId, olderCursor, false)
                      .catch((cause) =>
                        setError(personalConversationError(cause, "read")),
                      )
                      .finally(() => {
                        if (mounted.current) setLoading(false);
                      });
                  }}
                >
                  查看更早消息
                </button>
              )}
              {loading ? (
                <p className="conversation-module__state" role="status">
                  正在读取消息
                </p>
              ) : visibleRows.length === 0 ? (
                <p className="conversation-module__state">暂无消息</p>
              ) : null}
              {presentedMessages.map(({ message: entry, text, segments, responseId, ...delivery }) => {
                const profile = sourceReady && entry.author.actor_kind === "ai"
                  ? profiles.get(profileKey(entry.author))
                  : undefined;
                return <article
                  key={responseId === null ? entry.message_id : frameworkOutputKey(entry, personalOutputSourceKey)}
                  className="conversation-module__message"
                  data-assistant={entry.author.actor_kind === "ai"}
                  data-self={
                    self !== null &&
                    entry.author.actor_id === self.actor_id &&
                    entry.author.source_device_id === self.source_device_id &&
                    entry.author.source_workspace_id ===
                      self.source_workspace_id
                  }
                >
                  <ConversationMessageAuthor
                    identityKey={JSON.stringify(["personal", workspaceId, personalParticipantKey(entry.author)])}
                    displayName={entry.author.display_name}
                    detail={`${entry.author.actor_kind === "ai" ? "AI" : "真人"} · ${entry.author.source_device_id.slice(0, 8)}`}
                    detailTitle={entry.author.source_device_id}
                    avatarDataUrl={profile === undefined ? entry.author.avatar_data_url : profile.avatar_data_url}
                    createdAtMs={entry.created_at_ms}
                  />
                  {replyContext(entry.reply_to_message_id)}
                  <ConversationMessageContent
                    assistant={entry.author.actor_kind === "ai"}
                    workspaceId={workspaceId}
                    scope="personal"
                    contentComplete={delivery.contentComplete}
                    segments={segments.map((segment) => ({
                      content: segment.content, legacyText: segment.body, files: segment.files,
                      conversationId: segment.conversation_id, messageId: segment.message_id,
                      sourceReady: hasMessageSource(segment),
                    }))}
                  />
                  <FrameworkOutputDeliveryNotice {...delivery} />
                  <footer>
                    <ConversationMessageCopy partial={!delivery.contentComplete}
                      text={delivery.contentComplete ? text : segments.map((segment) => segment.body).join("\n")} />
                    {canReply && hasMessageSource(entry) && (responseId === null || entry.response_ordinal === 0) ? (
                      <button type="button" aria-label={`回复${entry.author.display_name}`} title="回复此消息" disabled={composer.sending}
                        onMouseDown={(event) => { if (markdownInput.tools.composing()) event.preventDefault(); }} onClick={() => beginReply(entry)}>
                        <Quote size={13} aria-hidden="true" />
                      </button>
                    ) : null}
                  </footer>
                </article>;
              })}
              {selectedPending.map((intent) => (
                <article
                  className="personal-conversation__pending"
                  key={intent.request.mutation_id}
                >
                  <strong>发送结果待确认</strong>
                  <p>{intent.request.body}</p>
                  {replyContext(intent.request.reply_to_message_id)}
                  <span>{intent.request.author.display_name}</span>
                  <button
                    type="button"
                    title="检查原消息回执"
                    aria-label="检查原消息回执"
                    disabled={composer.sending || refreshing}
                    onClick={() => void handleRefresh()}
                  >
                    <RefreshCw size={16} />
                  </button>
                  <button
                    type="button"
                    title="重试原消息"
                    aria-label="重试原消息"
                    disabled={composer.sending || (intent.request.reply_to_message_id !== undefined && !canReply)}
                    onClick={() => void retry(intent)}
                  >
                    <RotateCw size={16} />
                  </button>
                </article>
              ))}
              {selectedContentPending.map((intent) => <article className="personal-conversation__pending" key={intent.request.request.mutation_id}>
                <strong>发送结果待确认</strong>
                <p>{intent.request.request.body}</p>
                {replyContext(intent.request.request.reply_to_message_id)}
                <span>{intent.request.request.author.display_name}</span>
                <button type="button" title="检查原消息回执" aria-label="检查原消息回执" disabled={composer.sending || refreshing} onClick={() => void handleRefresh()}><RefreshCw size={16} /></button>
                <button type="button" title="重试原消息" aria-label="重试原消息" disabled={composer.sending || runtime.publishContent === undefined ||
                  (intent.request.request.reply_to_message_id !== undefined && !canReply)} onClick={() => void retryContent(intent)}><RotateCw size={16} /></button>
              </article>)}
              {selectedFilePending.map((intent) => <article className="personal-conversation__pending" key={intent.request.request.mutation_id}>
                <strong>发送结果待确认</strong>
                <p>{intent.request.request.body}</p>
                {replyContext(intent.request.request.reply_to_message_id)}
                <span>{intent.request.request.author.display_name}</span>
                <button type="button" title="检查原消息回执" aria-label="检查原消息回执" disabled={composer.sending || refreshing}
                  onClick={() => void handleRefresh()}><RefreshCw size={16} /></button>
              </article>)}
            </ConversationMessageViewport>
            {!readOnly && <form
              className="conversation-module__composer"
              onSubmit={(event) => void send(event)}
            >
              {composer.files.length === 0 && composer.attachments.length === 0 && replyingTo === null ? null : (
                <div className="conversation-module__composer-drafts">
                  <ConversationImageDrafts attachments={composer.attachments} disabled={composer.sending || pickingImages} onRemove={composer.removeAttachment}/>
                  <ConversationFileDrafts files={composer.files} disabled={composer.sending || pickingFiles} onRemove={composer.removeFile} />
                  {replyingTo === null ? null : <ConversationReplyDraft target={replyingTo} disabled={composer.sending} onCancel={cancelReply} />}
                </div>
              )}
              <div className="conversation-module__composer-toolbar" role="toolbar" aria-label="消息工具">
                <ConversationMarkdownTools key={markdownInput.scopeKey} {...markdownInput.tools} />
                <button type="button" className="conversation-module__composer-button" aria-label="添加图片"
                  title={mediaSupport === "supported" ? "添加图片" : mediaSupport === "unknown" ? "正在确认图片能力" : "对方尚不支持图片消息"}
                  disabled={composer.sending || pickingImages || pickingFiles || !knownConversation || mediaSupport !== "supported" ||
                    runtime.publishContent === undefined || composer.attachments.length>=4 || composer.files.length>0} onClick={() => void pickImages()}>
                  {pickingImages ? <LoaderCircle className="spin" size={16}/> : <ImagePlus size={16}/>}</button>
                <button type="button" className="conversation-module__composer-button" aria-label="添加附件"
                  title={selectedContact?.actor_kind === "ai" ? "北辰私聊暂不支持普通附件" : fileSupport === "supported" ? "添加附件" : fileSupport === "unknown" ? "正在确认附件能力" : "对方尚不支持附件消息"}
                  disabled={composer.sending || pickingFiles || pickingImages || !knownConversation || fileSupport !== "supported" ||
                    runtime.publishFiles === undefined || selectedContact?.actor_kind === "ai" || composer.files.length >= 4 || composer.attachments.length > 0}
                  onClick={() => void pickFiles()}>
                  {pickingFiles ? <LoaderCircle className="spin" size={16} /> : <Paperclip size={16} />}
                </button>
                <ConversationStickerPicker
                  triggerClassName="conversation-module__composer-button"
                  scopeKey={JSON.stringify([workspaceId,bindingFence,selectedId])}
                  disabledTitle={mediaSupport === "unknown" ? "正在确认图片消息能力" : mediaSupport === "unsupported" ? "对方尚不支持图片消息" : "当前对话暂不能添加表情包"}
                  disabled={composer.sending || self === null || !knownConversation || mediaSupport !== "supported" || runtime.publishContent === undefined}
                  onSelect={sendSticker}
                />
                <button type="button" className="conversation-module__composer-button" disabled
                  aria-label="语音输入" title="语音仅支持本机北辰对话">
                  <Mic size={16} aria-hidden="true" />
                </button>
              </div>
              <div className="conversation-module__composer-input">
                <textarea
                  key={markdownInput.scopeKey}
                  {...markdownInput.textarea}
                  aria-label={`发送给${title}`}
                  placeholder="写一条消息"
                  maxLength={4_000}
                  rows={2}
                  value={composer.draft}
                  disabled={
                    composer.sending || self === null || !knownConversation
                  }
                  onPaste={(event) => {
                    const image = clipboardImageFromPaste(event.nativeEvent);
                    if (image === null) return;
                    event.preventDefault();
                    void pickImages(image);
                  }}
                  onKeyDown={(event) => {
                    if (markdownInput.handleKeyDown(event)) return;
                    if (event.key === "Escape" && replyingTo !== null && !composer.sending &&
                      !event.currentTarget.form?.querySelector(".conversation-markdown-trigger[aria-expanded='true']")) {
                      event.preventDefault();
                      event.stopPropagation();
                      cancelReply();
                    } else if (event.key === "Enter" && !event.shiftKey) {
                      event.preventDefault();
                      event.currentTarget.form?.requestSubmit();
                    }
                  }}
                />
              </div>
              <div className="conversation-module__composer-footer">
                <span className="conversation-module__composer-meta">{composer.draft.length}/4000</span>
                <div className="conversation-module__composer-actions">
                  <button
                    type="submit"
                    className="conversation-module__composer-button conversation-module__send"
                    title="发送消息"
                    aria-label="发送消息"
                    disabled={
                      composer.sending ||
                      self === null ||
                      !knownConversation ||
                      (replyingTo !== null && !canReply) ||
                      pickingFiles ||
                      pickingImages ||
                      (composer.draft.trim() === "" && composer.attachments.length === 0 && composer.files.length === 0)
                    }
                  >
                    {composer.sending ? (
                      <LoaderCircle className="spin" size={18} />
                    ) : (
                      <Send size={18} />
                    )}
                  </button>
                </div>
              </div>
            </form>}
          </>
        )}
        {error === null ? null : (
          <p className="conversation-module__error" role="alert">
            {error}
          </p>
        )}
      </div>
      </>}
    </section>
  );
}

function profileKey(contact: Pick<PersonalConversationAuthor, "actor_id" | "source_device_id" | "source_workspace_id">): string {
  return JSON.stringify([
    contact.actor_id,
    contact.source_device_id,
    contact.source_workspace_id,
  ]);
}

function PersonalContact({
  active,
  label,
  meta,
  icon,
  onClick,
}: Readonly<{
  active: boolean;
  label: string;
  meta: string;
  icon: ReactNode;
  onClick: () => void;
}>) {
  return (
    <button
      className="conversation-module__contact"
      type="button"
      aria-current={active ? "page" : undefined}
      title={`${label} · ${meta}`}
      onClick={onClick}
    >
      <span className="conversation-module__avatar" aria-hidden="true">
        {icon}
      </span>
      <span>
        <strong>{label}</strong>
        <small>{meta}</small>
      </span>
    </button>
  );
}
