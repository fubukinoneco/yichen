import {
  Bot,
  ChevronLeft,
  Circle,
  LoaderCircle,
  MessageSquareText,
  Mic,
  History,
  Paperclip,
  ImagePlus,
  Quote,
  RefreshCw,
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
  useMemo,
  useRef,
  useState,
} from "react";

import type {
  ServerConversationMember,
  ServerConversationMessage,
  ServerConversationMessageTarget,
  ServerConversationThreadSummary,
  WorkspacePageDeclaration,
} from "../../../../../.tmp/yichen-contracts/index.js";
import { DESKTOP_CONVERSATION_SESSION_ID } from "../../ai/conversation-history-scope.js";
import { remoteConversationDirectory, type ConversationSessionSummary } from "../../platform/conversation-session-runtime.js";
import { effectAttributes } from "../../design/effects.js";
import { WorkspaceMemberList } from "../../components/server/workspace-member-list.js";
import type { AuthenticatedServerRuntimeBundle } from "../../platform/authenticated-server-runtime-bundle.js";
import { createCompletionDrivenPoller } from "../../platform/completion-driven-poller.js";
import {
  continuousDisplayedThreadSequence,
  readConversationHistoryWindow,
  type ConversationDisplayCacheEntry,
} from "../../platform/conversation-history-window.js";
import {
  cancelFrameworkRun,
  type FrameworkInteractionAnswer,
  type FrameworkProfile,
  type FrameworkRun,
  frameworkConversationError,
  frameworkConversationReadDeferred,
  readFrameworkProfile,
  readFrameworkRunWindow,
  respondFrameworkInteraction,
} from "../../platform/framework-conversation-runtime.js";
import type { GuestConversationActor } from "../../platform/guest-conversation-actors.js";
import {
  acceptLocalServerPage,
  createLocalServerPageAuthorityState,
  failLocalServerPageRead,
  type LocalServerPageAuthorityState,
} from "../../platform/local-server-page-authority.js";
import type { PersonalConversationRuntimePort } from "../../platform/personal-conversation-runtime.js";
import {
  createPersonalDeviceProjectionPorts,
  personalDeviceProjectionPresence,
  usePersonalDeviceProjectionSource,
} from "../../platform/personal-device-projection-runtime.js";
import type { WorkspaceCapabilityRuntimePort } from "../../platform/remote-capability-runtime.js";
import { RemoteMutationKeyLease } from "../../platform/remote-capability-runtime.js";
import {
  listAllConversationDirectory,
  listAllConversationThreads,
  type ServerConversationHistoryMessage,
  type ServerConversationHistoryPage,
  type ServerConversationRuntimePort,
} from "../../platform/server-conversation-runtime.js";
import type { ServerPresenceCoordinatorPort } from "../../platform/server-presence-coordinator.js";
import {
  conversationThreadAuthority,
  useConversationComposer,
} from "./conversation-authority.js";
import { ConversationMarkdownTools, useConversationMarkdownInput } from "./conversation-markdown-input.js";
import { ConversationReplyContext, ConversationReplyDraft } from "./conversation-reply.js";
import { ConversationMessageAuthor } from "./conversation-message-author.js";
import { ConversationMessageViewport, useConversationMessageScroll } from "./conversation-message-viewport.js";
import { useConversationContactsResize } from "./conversation-contacts-resize.js";
import { ConversationContactAction, ConversationContactActions } from "./conversation-contact-actions.js";
import { ConversationSidebarHeader, ConversationSidebarLink, type ConversationSidebarParent } from "./conversation-sidebar.js";
export { clampConversationContactsWidth, conversationContactsWidthBounds, conversationContactsWidthForKey } from "./conversation-contacts-resize.js";
import { ConversationMessageContent, ConversationMessageCopy, ConversationFileDrafts, ConversationImageDrafts } from "./conversation-message-content.js";
import { preparePastedConversationImage, selectConversationFiles, selectConversationImages } from "../../platform/conversation-media-runtime.js";
import { clipboardImageFromPaste } from "../../platform/conversation-attachment-ingress.js";
import { ConversationStickerPicker } from "./conversation-sticker-picker.js";
import type { ConversationStickerStage } from "../../platform/conversation-sticker-runtime.js";
import { composeHumanConversationContent } from "../../platform/conversation-content.js";
import { DesktopRuntimeError } from "../../platform/ipc-client.js";
import {
  ConversationGroupToolbar,
  ConversationMembersMenu,
  canManageConversationGroups,
} from "./conversation-group-controls.js";
import {
  frameworkOutputKey,
  needsEarlierFrameworkOutput,
  presentFrameworkOutputs,
  frameworkQuestionVisible,
} from "./framework-conversation-state.js";
import { FrameworkOutputDeliveryNotice } from "./framework-output-delivery-notice.js";
import { FrameworkRunControls } from "./framework-run-controls.js";
import { PersonalConversationWorkspace } from "./personal-conversation.js";
import type { ConversationProjectionObserver } from "./projection-target.js";
import { RemoteBeichenConversation } from "./remote-beichen-conversation.js";
import { ServerConversationIdentity } from "./server-conversation-identity.js";
import type { RenderEmbeddedConversationSessions } from "./unified-conversation.js";
import {
  type ConversationVisibleObserver,
  type ConversationVisibleOwnership,
  projectVisibleServerConversation,
  useVisibleConversationObserver,
} from "./visible-conversation.js";

type ContactId = "beichen" | "server:public" | `server:${string}`;
type BeichenAvailability =
  | "available"
  | "owner_disabled"
  | "identity_mapping_unavailable"
  | "hidden";

export type ConversationSurfaceProps = Readonly<{
  active?: boolean;
  presentation?: "split" | "contacts";
  beichenConversation: ReactNode | ((active: boolean, parent?: ConversationSidebarParent) => ReactNode);
  beichenEnabled: boolean;
  beichenHasSidebar?: boolean | undefined;
  sidebarParent?: ConversationSidebarParent | undefined;
  assistantName: string;
  assistantAvatar: string | null;
  onRefreshAiAppearance?: (() => Promise<void> | void) | undefined;
  serverRuntimes: AuthenticatedServerRuntimeBundle;
  workspacePage: WorkspacePageDeclaration;
  onVisibleMessages?: ConversationVisibleObserver | undefined;
  visibleMessageOwnership?: ConversationVisibleOwnership | undefined;
  onProjectionTarget?: ConversationProjectionObserver | undefined;
  personalRuntime?: PersonalConversationRuntimePort | undefined;
  hideAiContacts?: boolean | undefined;
  managedSession?: ConversationSessionSummary | undefined;
  renderBeichenSessions?: RenderEmbeddedConversationSessions | undefined;
}>;

export {
  type CompletionDrivenPoller,
  type CompletionDrivenPollScheduler,
  createCompletionDrivenPoller,
} from "../../platform/completion-driven-poller.js";

export function conversationRefreshErrorMessage(cause: unknown): string {
  if (typeof cause === "string" && cause.trim() !== "") return cause;
  return frameworkConversationError(cause, "刷新失败，请稍后重试");
}

export function ConversationSurface(props: ConversationSurfaceProps) {
  if (
    props.workspacePage.kind === "local_personal" ||
    props.workspacePage.kind === "trusted_device"
  ) {
    return (
      <PersonalConversationWorkspace
        key={`${props.serverRuntimes.runtimeScope}:${props.workspacePage.workspace_id}`}
        active={props.active ?? true}
        workspaceId={props.workspacePage.workspace_id}
        workspaceName={props.workspacePage.display_name}
        runtimeScope={props.serverRuntimes.runtimeScope}
        runtime={
          props.personalRuntime ?? props.serverRuntimes.personalConversation
        }
        rosterRuntime={props.serverRuntimes.roster}
        localHost={props.workspacePage.kind === "local_personal"}
        nativeConversation={
          props.workspacePage.kind === "local_personal" && props.beichenEnabled
            ? {
                label: props.assistantName,
                avatar: props.assistantAvatar,
                onRefreshAiAppearance: props.onRefreshAiAppearance,
                hasSidebar: props.beichenHasSidebar,
                projection: props.renderBeichenSessions ? undefined : {
                  kind: "native",
                  workspaceId: props.workspacePage.workspace_id,
                  conversationId: DESKTOP_CONVERSATION_SESSION_ID,
                },
                render: (bodyActive, parent) =>
                  typeof props.beichenConversation === "function"
                    ? props.beichenConversation(bodyActive, parent)
                    : props.beichenConversation,
              }
            : undefined
        }
        presentation={props.presentation}
        sidebarParent={props.sidebarParent}
        onVisibleMessages={props.onVisibleMessages}
        onProjectionTarget={props.onProjectionTarget}
        hideAiContacts={props.hideAiContacts}
        renderBeichenSessions={props.renderBeichenSessions}
        privateConversation={(bodyActive, parent) => (
          <ConversationSurfaceRuntime {...props} active={bodyActive} sidebarParent={parent}
            beichenEnabled={props.workspacePage.kind === "local_personal" ? false : props.beichenEnabled} />
        )}
      />
    );
  }
  return (
    <ConversationSurfaceRuntime
      key={props.serverRuntimes.runtimeScope}
      {...props}
    />
  );
}

function ConversationSurfaceRuntime(props: ConversationSurfaceProps) {
  const localCapability = props.serverRuntimes.localServerCapability;
  const trusted = props.workspacePage.kind === "trusted_device";
  const source = usePersonalDeviceProjectionSource(
    props.serverRuntimes.remoteCapability,
    props.workspacePage.workspace_id,
    trusted && (props.active ?? true),
  );
  const sourcePorts = useMemo(
    () =>
      createPersonalDeviceProjectionPorts(
        props.serverRuntimes.remoteCapability,
        props.workspacePage.workspace_id,
        source?.serverWorkspaceId ?? null,
      ),
    [
      props.serverRuntimes.remoteCapability,
      props.workspacePage.workspace_id,
      source?.serverWorkspaceId,
    ],
  );
  const [localServerPage, setLocalServerPage] =
    useState<LocalServerPageAuthorityState>(() =>
      createLocalServerPageAuthorityState(),
    );
  useEffect(() => {
    if (props.workspacePage.kind !== "local_personal") {
      setLocalServerPage(createLocalServerPageAuthorityState());
      return;
    }
    let active = true;
    const refresh = async () => {
      await localCapability
        .page()
        .then((page) => {
          if (active) {
            setLocalServerPage((current) =>
              acceptLocalServerPage(current, page),
            );
          }
        })
        .catch(() => {
          if (active) setLocalServerPage(failLocalServerPageRead);
        });
    };
    const poller = createCompletionDrivenPoller(refresh, 15_000);
    if (props.active) {
      poller.start();
    } else {
      void poller.refresh();
    }
    return () => {
      active = false;
      poller.stop();
    };
  }, [localCapability, props.active, props.workspacePage.kind]);
  const remoteServer = props.workspacePage.kind === "server";
  const serverPage = trusted
    ? (source?.page ?? null)
    : remoteServer
      ? props.workspacePage
      : localServerPage.page;
  const serverRuntime = trusted
    ? sourcePorts.conversation
    : remoteServer
      ? props.serverRuntimes.remoteConversation
      : props.serverRuntimes.localServerConversation;
  const presenceCoordinator = trusted
    ? personalDeviceProjectionPresence
    : remoteServer
      ? props.serverRuntimes.remotePresence
      : props.serverRuntimes.localServerPresence;
  return (
    <ConversationSurfaceSession
      key={`${props.serverRuntimes.runtimeScope}:${props.workspacePage.workspace_id}:${serverPage?.workspace_id ?? "none"}`}
      {...props}
      serverPage={serverPage}
      serverRuntime={serverRuntime}
      presenceCoordinator={presenceCoordinator}
      capabilityRuntime={trusted ? sourcePorts.capability : undefined}
      assistantName={trusted ? "北辰" : props.assistantName}
      assistantAvatar={trusted ? null : props.assistantAvatar}
      onRefreshAiAppearance={trusted ? undefined : props.onRefreshAiAppearance}
      beichenConversation={
        trusted && props.renderBeichenSessions === undefined
          ? (active) => (
              <RemoteBeichenConversation
                runtime={props.serverRuntimes.remoteCapability}
                workspaceId={props.workspacePage.workspace_id}
                active={active}
                onVisibleMessages={props.onVisibleMessages}
                visibleMessageOwnership={props.visibleMessageOwnership}
              />
            )
          : props.beichenConversation
      }
    />
  );
}

function ConversationSurfaceSession(props: ConversationSurfaceProps &
  Readonly<{
    serverPage: WorkspacePageDeclaration | null;
    serverRuntime: ServerConversationRuntimePort;
    presenceCoordinator: ServerPresenceCoordinatorPort;
    capabilityRuntime?: WorkspaceCapabilityRuntimePort | undefined;
  }>) {
  const {
    active = true,
    presentation = "split",
    beichenConversation,
    beichenEnabled,
    assistantName,
    assistantAvatar,
    onRefreshAiAppearance,
    workspacePage,
    serverPage,
    serverRuntime,
    presenceCoordinator,
    serverRuntimes,
    onVisibleMessages,
    onProjectionTarget,
    capabilityRuntime,
    hideAiContacts = false,
    managedSession,
    renderBeichenSessions,
    beichenHasSidebar,
    sidebarParent,
  } = props;
  const workspaceId = serverPage?.workspace_id ?? workspacePage.workspace_id;
  const serverEnabled =
    serverPage !== null && workspaceConversationAvailable(serverPage);
  const beichenAvailability = resolveBeichenAvailability(
    workspacePage,
    beichenEnabled,
  );
  const showBeichen = !hideAiContacts && beichenAvailability !== "hidden";
  const managedId = managedSession?.session.conversation_id;
  const managedContact: ContactId | null = managedSession?.target.kind === "member" ? `server:${managedSession.target.member_id}` : null;
  const readOnly = managedSession?.capabilities.send === false;
  const frameworkRuntime =
    capabilityRuntime ??
    (workspacePage.kind === "server"
      ? serverRuntimes.remoteCapability
      : serverRuntimes.localServerCapability);
  const [frameworkProfile, setFrameworkProfile] =
    useState<FrameworkProfile | null>(null);
  const frameworkProfileRef = useRef<FrameworkProfile | null>(null);
  const [serverMembers, setServerMembers] = useState<
    ReadonlyArray<ServerConversationMember>
  >([]);
  // A host hides the duplicate local contact, not the server's group participant.
  const members = useMemo(
    () => conversationDirectoryMembers(serverMembers, workspacePage.kind === "local_personal"),
    [serverMembers, workspacePage.kind],
  );
  const [currentIdentity, setCurrentIdentity] = useState<Readonly<{
    runtime: ServerConversationRuntimePort;
    workspaceId: string;
    businessAccountId: string | undefined;
    frameworkMemberId: string | undefined;
  }> | null>(null);
  const [threads, setThreads] = useState<
    ReadonlyArray<ServerConversationThreadSummary>
  >([]);
  const [cachedConversations, setCachedConversations] = useState<readonly ConversationDisplayCacheEntry[]>([]);
  const [selectedContact, setSelectedContact] = useState<ContactId>(() =>
    managedContact ?? (serverEnabled && !(presentation === "contacts" && showBeichen)
      ? "server:public"
      : "beichen"),
  );
  const contacts = useConversationContactsResize(active && managedId === undefined, presentation);
  const { mobilePane, showPane, surfaceRef } = contacts;
  const bodyActive = active && (managedId !== undefined || !contacts.singlePane || mobilePane === "chat");
  const [messageWindow, setMessageWindow] = useState<ServerMessageWindow>({ messages: [], olderCursor: null });
  const { messages, olderCursor } = messageWindow;
  const [frameworkRuns, setFrameworkRuns] = useState<
    ReadonlyArray<FrameworkRun> | undefined
  >(undefined);
  const frameworkRunsRef = useRef(frameworkRuns);
  const [frameworkStateError, setFrameworkStateError] = useState<string | null>(
    null,
  );
  const {
    draft,
    setDraft,
    replyingTo,
    setReplyingTo,
    sending,
    authority: composerAuthority,
    commitRevision,
    attachments: selectedAttachments,
    files: selectedFiles,
    removeFile,
  } = useConversationComposer(serverRuntime, workspaceId, managedId === undefined ? selectedContact : `server:thread:${managedId}`);
  const { commitRevision: directoryCommitRevision } = useConversationComposer(
    serverRuntime,
    workspaceId,
    "server:directory",
  );
  const [contactQuery, setContactQuery] = useState("");
  const [showMembers, setShowMembers] = useState(false);
  const [showSessionSidebar, setShowSessionSidebar] = useState(false);
  const [loading, setLoading] = useState(serverEnabled);
  const [guestActors, setGuestActors] = useState<GuestConversationActor[]>([]);
  const [refreshing, setRefreshing] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [mediaSupport, setMediaSupport] = useState<"unknown"|"supported"|"unsupported">("unknown");
  const [fileSupport, setFileSupport] = useState<"unknown" | "supported" | "unsupported">("unknown");
  const [pickingFiles, setPickingFiles] = useState(false);
  const [pickingImages,setPickingImages]=useState(false);
  const [browsingEarlier, setBrowsingEarlier] = useState(false);
  const browsingEarlierRef = useRef(false);
  const [serverAccessInvalidated, setServerAccessInvalidated] = useState(false);
  const mountedRef = useRef(true);
  const directoryLoadRef = useRef(0);
  const directoryInFlightRef = useRef<Promise<void> | null>(null);
  const messageLoadRef = useRef(0);
  const historyAnchorRef = useRef<string | null>(null);
  const cacheBindingsRef = useRef(new Map<string, string>());
  const cacheMessagesRef = useRef(new Map<string, readonly ServerConversationHistoryMessage[]>());
  const cacheWriteFlightsRef = useRef(new Map<string, Promise<void>>());
  const cacheDescriptionsRef = useRef(new Map<string, Pick<ConversationDisplayCacheEntry, "display_title" | "conversation_kind">>());
  const durableMessageKeysRef = useRef(new Set<string>());
  const durableOutputPrefixesRef = useRef(new Set<string>());
  const serverRuntimeRef = useRef(serverRuntime);
  const frameworkRuntimeRef = useRef(frameworkRuntime);
  const messageSourceFlightsRef = useRef(
    new Map<string, Promise<ServerConversationHistoryPage>>(),
  );
  const readInFlightRef = useRef(new Map<string, number>());
  const selectedContactRef = useRef(selectedContact);
  const selectedThreadIdRef = useRef<string | null>(null);
  const sendingRef = useRef(false);
  serverRuntimeRef.current = serverRuntime;
  frameworkRuntimeRef.current = frameworkRuntime;
  frameworkRunsRef.current = frameworkRuns;
  selectedContactRef.current = selectedContact;
  useEffect(() => {
    let current=true;
    setMediaSupport("unknown");
    setFileSupport("unknown");
    if (serverEnabled) void serverRuntime.contentCapabilities?.(workspaceId).then((capabilities) => {
      if (current) setMediaSupport(capabilities == null ? "unsupported" : "supported");
    }).catch(() => undefined);
    if (serverEnabled) void serverRuntime.fileCapabilities?.(workspaceId).then((capabilities) => {
      if (current) setFileSupport(capabilities == null ? "unsupported" : "supported");
    }).catch(() => undefined);
    return () => { current=false; };
  },[serverEnabled,serverRuntime,workspaceId]);
  useEffect(() => {
    if (workspacePage.kind === "local_personal" || serverRuntime.listDisplayCache === undefined) return;
    let current = true;
    void serverRuntime.listDisplayCache(workspaceId).then((entries) => {
      if (!current) return;
      setCachedConversations(entries);
      for (const entry of entries) cacheDescriptionsRef.current.set(entry.conversation_id, entry);
    }).catch(() => undefined);
    return () => { current = false; };
  }, [serverRuntime, workspaceId, workspacePage.kind]);
  const currentBusinessAccountId =
    workspacePage.kind === "server" &&
    serverEnabled &&
    !serverAccessInvalidated &&
    currentIdentity?.runtime === serverRuntime &&
    currentIdentity.workspaceId === workspaceId
      ? currentIdentity.businessAccountId
      : undefined;

  const refreshDirectory = useCallback(
    (quiet = false): Promise<void> => {
      if (!serverEnabled || !mountedRef.current || serverRuntimeRef.current !== serverRuntime)
        return Promise.resolve();
      if (directoryInFlightRef.current !== null) {
        return directoryInFlightRef.current;
      }
      const request = ++directoryLoadRef.current;
      const stale = () =>
        !mountedRef.current ||
        request !== directoryLoadRef.current ||
        serverRuntimeRef.current !== serverRuntime;
      if (!quiet) setLoading(true);
      let tracked: Promise<void>;
      tracked = Promise.all([
        listAllConversationDirectory(workspaceId, serverRuntime),
        listAllConversationThreads(workspaceId, serverRuntime),
      ])
        .then(async ([directoryPage, threadPage]) => {
          if (stale()) return;
          const rawDirectory = directoryPage.members;
          const guests = rawDirectory.some(
            (member) => member.role_id === "guest_framework",
          )
            ? ((await serverRuntime.guestActors?.(workspaceId)) ?? [])
            : [];
          if (stale()) return;
          const directory = conversationDirectoryMembers(
            rawDirectory,
            workspacePage.kind === "local_personal",
          );
          const activeThreads = filterConversationThreadsForMembers(
            threadPage,
            directory,
          );
          for (const thread of activeThreads) cacheDescriptionsRef.current.set(thread.thread_id, {
            display_title: thread.display_name, conversation_kind: thread.kind,
          });
          const nextContact = managedContact ?? reconcileConversationContact(
            selectedContactRef.current,
            directory,
            activeThreads,
          );
          if (nextContact !== selectedContactRef.current) {
            conversationThreadAuthority(
              serverRuntime,
              workspaceId,
              selectedContactRef.current,
            ).setReplyingTo(null);
            messageLoadRef.current += 1;
            selectedContactRef.current = nextContact;
            selectedThreadIdRef.current =
              threadForContact(activeThreads, nextContact)?.thread_id ?? null;
            setMessageWindow({ messages: [], olderCursor: null });
            historyAnchorRef.current = null;
            durableMessageKeysRef.current.clear();
            durableOutputPrefixesRef.current.clear();
            setFrameworkRuns(undefined);
            frameworkRunsRef.current = undefined;
            setFrameworkStateError(null);
          }
          setServerMembers(rawDirectory);
          setCurrentIdentity({
            runtime: serverRuntime,
            workspaceId,
            businessAccountId: directoryPage.current_business_account_id,
            frameworkMemberId: rawDirectory.find((member) => member.role_id === "framework")?.member_id,
          });
          setGuestActors(guests);
          setThreads((current) =>
            activeThreads.map((thread) =>
              mergeThreadReadState(
                current.find(
                  (previous) => previous.thread_id === thread.thread_id,
                ),
                thread,
              ),
            ),
          );
          setSelectedContact(nextContact);
          setServerAccessInvalidated(false);
          setError(null);
        })
        .catch((cause) => {
          if (!stale()) {
            setCurrentIdentity(null);
            if (conversationAccessInvalidated(cause)) {
              conversationThreadAuthority(
                serverRuntime,
                workspaceId,
                selectedContactRef.current,
              ).setReplyingTo(null);
              const nextContact = managedContact ?? (selectedContactRef.current.startsWith(
                "server:",
              )
                ? "server:public"
                : selectedContactRef.current);
              messageLoadRef.current += 1;
              selectedContactRef.current = nextContact;
              selectedThreadIdRef.current = null;
              setServerMembers([]);
              setGuestActors([]);
              setThreads([]);
              setMessageWindow({ messages: [], olderCursor: null });
              historyAnchorRef.current = null;
              durableMessageKeysRef.current.clear();
              durableOutputPrefixesRef.current.clear();
              setFrameworkRuns(undefined);
              frameworkRunsRef.current = undefined;
              setFrameworkStateError(null);
              setSelectedContact(nextContact);
              setServerAccessInvalidated(true);
              setError("当前身份已不能使用该工作区对话。");
            } else if (!quiet) {
              setError("服务器对话暂时不可用，请检查连接或角色权限。");
            }
          }
        })
        .finally(() => {
          if (directoryInFlightRef.current === tracked) {
            directoryInFlightRef.current = null;
          }
          if (!stale() && !quiet) setLoading(false);
        });
      directoryInFlightRef.current = tracked;
      return tracked;
    },
    [serverEnabled, serverRuntime, workspaceId, workspacePage.kind, managedContact],
  );

  const refreshFrameworkProfile = useCallback(async () => {
    if (!serverEnabled) return;
    try {
      const profile = await readFrameworkProfile(
        frameworkRuntime,
        workspaceId,
        true,
        frameworkProfileRef.current,
      );
      if (
        !mountedRef.current ||
        frameworkRuntimeRef.current !== frameworkRuntime
      )
        return;
      frameworkProfileRef.current = profile;
      setFrameworkProfile(profile);
    } catch (cause) {
      if (!frameworkConversationReadDeferred(cause)) throw cause;
    }
  }, [frameworkRuntime, serverEnabled, workspaceId]);

  useEffect(() => {
    void refreshFrameworkProfile().catch(() => {});
  }, [refreshFrameworkProfile]);

  async function handleRefresh() {
    if (refreshing) return;
    const current = () => mountedRef.current && serverRuntimeRef.current === serverRuntime;
    setRefreshing(true);
    setError(null);
    try {
      if (serverEnabled) {
        await refreshDirectory();
        if (!current()) return;
        await refreshFrameworkProfile();
        if (!current()) return;
        const contact = selectedContactRef.current;
        const threadId = selectedThreadIdRef.current;
        if (
          contact.startsWith("server:") &&
          threadId !== null
        )
          await loadMessages(contact, threadId, null, "refresh");
      }
      if (current()) await onRefreshAiAppearance?.();
    } catch (cause) {
      if (current() && !frameworkConversationReadDeferred(cause))
        setError(conversationRefreshErrorMessage(cause));
    } finally {
      if (current()) setRefreshing(false);
    }
  }

  useEffect(() => {
    setShowSessionSidebar(false);
    setSelectedContact(
      managedContact ?? (serverEnabled && !(presentation === "contacts" && showBeichen)
        ? "server:public"
        : "beichen"),
    );
    showPane("contacts");
  }, [serverEnabled, serverRuntime, presentation, showBeichen, managedContact, showPane]);

  // Only a source change retires the shared read. Layout changes keep it in flight.
  useEffect(() => {
    mountedRef.current = true;
    setRefreshing(false);
    void refreshDirectory();
    return () => {
      mountedRef.current = false;
      directoryLoadRef.current += 1;
      directoryInFlightRef.current = null;
      messageSourceFlightsRef.current.clear();
    };
  }, [refreshDirectory]);

  useEffect(() => {
    if (directoryCommitRevision > 0 && active && serverEnabled)
      void refreshDirectory(true);
  }, [directoryCommitRevision, active, serverEnabled, refreshDirectory]);

  useEffect(() => {
    if (!serverEnabled || !active) return;
    const poller = createCompletionDrivenPoller(
      () => refreshDirectory(true),
      8_000,
      undefined,
      serverRuntime.connectionState?.polling(workspaceId),
    );
    poller.start(false);
    const releasePresence = presenceCoordinator.acquireOnline(workspaceId);
    return () => {
      poller.stop();
      releasePresence();
    };
  }, [
    active,
    presenceCoordinator,
    refreshDirectory,
    serverEnabled,
    serverRuntime,
    workspaceId,
  ]);

  const selectedMember = selectedContact.startsWith("server:")
    ? members.find((member) => selectedContact === `server:${member.member_id}`) ?? null
    : null;
  const embeddedSessionsEnabled = renderBeichenSessions !== undefined;
  const managedMemberId = managedId === undefined && embeddedSessionsEnabled &&
    (selectedMember?.role_id === "framework" || selectedMember?.role_id === "guest_framework") ? selectedMember.member_id : null;
  const sessionTarget = useMemo(() => managedMemberId === null ? null : { kind: "member" as const, member_id: managedMemberId }, [managedMemberId]);
  const sessionPort = useMemo(() => remoteConversationDirectory(frameworkRuntime, workspaceId, "server"), [frameworkRuntime, workspaceId]);
  const beichenSidebar = selectedContact === "beichen" && beichenHasSidebar === true &&
    showBeichen && beichenAvailability === "available";
  const usingSessionSidebar = showSessionSidebar &&
    (beichenSidebar || (!serverAccessInvalidated && sessionTarget !== null && selectedMember !== null));
  const listingMembers = showMembers && serverEnabled && !serverAccessInvalidated;
  const selectedThread = useMemo(
    () => managedMemberId !== null ? null : managedId === undefined ? threadForContact(threads, selectedContact) : threads.find((thread) => thread.thread_id === managedId) ?? null,
    [managedMemberId, managedId, selectedContact, threads],
  );
  const selectedCached = selectedContact.startsWith("server:cached:")
    ? cachedConversations.find((entry) => selectedContact === `server:cached:${entry.conversation_id}`)
    : undefined;
  const selectedThreadId = managedId ?? selectedThread?.thread_id ?? selectedCached?.conversation_id ?? null;
  const messageScroll = useConversationMessageScroll(
    bodyActive && !serverAccessInvalidated && sessionTarget === null && selectedThreadId !== null && selectedContact.startsWith("server:")
      ? JSON.stringify([workspaceId, currentBusinessAccountId, selectedContact, selectedThreadId]) : null,
    messages,
    browsingEarlier,
  );
  const { anchorPrepend, followLatest, viewport: messagesElementRef } = messageScroll;
  const sourceReady = workspacePage.kind === "local_personal" ||
    (currentIdentity?.runtime === serverRuntime && currentIdentity.workspaceId === workspaceId);
  const markdownInput = useConversationMarkdownInput({
    scopeKey: JSON.stringify([workspaceId, currentBusinessAccountId ?? null, selectedContact, selectedThreadId]),
    draft,
    setDraft,
    disabled: !bodyActive || readOnly || sending || !sourceReady || selectedCached !== undefined,
  });
  useEffect(() => {
    if (!bodyActive || managedMemberId !== null || (selectedContact === "beichen" && embeddedSessionsEnabled)) return;
    if (selectedContact === "beichen" && showBeichen && beichenAvailability === "available") {
      onProjectionTarget?.(
        workspacePage.kind === "trusted_device"
          ? {
              kind: "personal",
              workspaceId: workspacePage.workspace_id,
              runtime: serverRuntimes.remoteCapability,
            }
          : {
              kind: "native",
              workspaceId: workspacePage.workspace_id,
              conversationId: DESKTOP_CONVERSATION_SESSION_ID,
            },
      );
    } else if (
      selectedContact.startsWith("server:") &&
      selectedThreadId !== null &&
      selectedCached === undefined &&
      !serverAccessInvalidated
    ) {
      onProjectionTarget?.({
        kind: "server",
        workspaceId,
        conversationId: selectedThreadId,
        runtime: frameworkRuntime,
      });
    } else onProjectionTarget?.(null);
    return () => onProjectionTarget?.(null);
  }, [
    bodyActive,
    managedMemberId,
    embeddedSessionsEnabled,
    showBeichen,
    selectedContact,
    selectedThreadId,
    selectedCached,
    beichenAvailability,
    serverAccessInvalidated,
    workspacePage.workspace_id,
    workspacePage.kind,
    serverRuntimes.remoteCapability,
    workspaceId,
    frameworkRuntime,
    onProjectionTarget,
  ]);
  selectedThreadIdRef.current = selectedThreadId;
  const selfMemberId =
    members.find((member) => member.is_self)?.member_id ?? null;
  const authorDirectory = !serverAccessInvalidated && currentIdentity?.runtime === serverRuntime &&
    currentIdentity.workspaceId === workspaceId ? currentIdentity : null;
  const guestAuthorAvatars = useMemo(() => {
    const guestMemberIds = new Set(members.filter((member) => member.role_id === "guest_framework").map((member) => member.member_id));
    return new Map(guestActors.filter((actor) => actor.enabled && guestMemberIds.has(actor.actor_id))
      .map((actor) => [actor.actor_id, actor.avatar_data_url] as const));
  }, [members, guestActors]);
  const selectedFrameworkContact = selectedThread?.peer_role_id === "framework";
  const frameworkStateRelevant =
    selectedFrameworkContact ||
    (frameworkRuns?.length ?? 0) > 0 ||
    messages.some((message) => message.author_role_id === "framework");
  const presentedMessages = useMemo(
    () =>
      presentFrameworkOutputs(
        messages,
        (message) => message.body_text,
        (message) => isServerAssistantRole(message.author_role_id),
        serverOutputSourceKey,
      ),
    [messages],
  );
  const runsByRequest = useMemo(() => {
    const result = new Map<string, FrameworkRun[]>();
    for (const run of frameworkRuns ?? []) {
      const group = result.get(run.request_id) ?? [];
      group.push(run);
      result.set(run.request_id, group);
    }
    return result;
  }, [frameworkRuns]);
  const questionRows = useMemo(() => presentedMessages.map(({ message, segments, text, contentComplete }) => ({
    id: message.message_id, text, contentComplete,
    fragments: segments.flatMap(segment => segment.content?.parts.map(part => part.kind === "text" ? part.text : null) ?? [segment.body_text]),
    assistant: segments.every(segment => segment.author_role_id === "framework"
      && (frameworkProfile?.member_id == null || segment.author_member_id === frameworkProfile.member_id)),
  })), [presentedMessages, frameworkProfile?.member_id]);
  const unattachedFrameworkRuns = useMemo(() => {
    const displayedIds = new Set(messages.map((message) => message.message_id));
    return (frameworkRuns ?? []).filter(
      (run) => !displayedIds.has(run.request_id),
    );
  }, [messages, frameworkRuns]);

  const visibleConversation = useMemo(
    () =>
      onVisibleMessages === undefined || selectedContact === "beichen" || selectedCached !== undefined || managedMemberId !== null
        ? undefined
        : projectVisibleServerConversation({
            active: bodyActive && serverEnabled && !serverAccessInvalidated,
            workspaceId,
            selfMemberId,
            ...(frameworkProfile === null || frameworkProfile.member_id === null
              ? {}
              : { assistantAuthorId: frameworkProfile.member_id }),
            thread: selectedThread,
            messages: presentedMessages.filter(({ segments }) => workspacePage.kind === "local_personal" ||
              segments.every((segment) => durableMessageKeysRef.current.has(segment.message_id)))
              .flatMap(({ message, text, segments, contentComplete }) => contentComplete ? [{ ...message, body_text: text }] : segments),
          }),
    [
      bodyActive,
      frameworkProfile,
      presentedMessages,
      onVisibleMessages,
      selectedContact,
      selectedThread,
      selectedCached,
      managedMemberId,
      selfMemberId,
      serverAccessInvalidated,
      serverEnabled,
      workspaceId,
      workspacePage.kind,
    ],
  );
  useVisibleConversationObserver(onVisibleMessages, visibleConversation);

  const loadMessages = useCallback(
    (
      contact: ContactId,
      threadId: string,
      before: number | null,
      mode: "replace" | "prepend" | "refresh",
    ): Promise<void> => {
      if (!mountedRef.current || serverRuntimeRef.current !== serverRuntime)
        return Promise.resolve();
      const token = ++messageLoadRef.current;
      const isCurrent = () =>
        mountedRef.current &&
        serverRuntimeRef.current === serverRuntime &&
        token === messageLoadRef.current &&
        selectedContactRef.current === contact &&
        selectedThreadIdRef.current === threadId;
      const readSourcePage = async (options: import("../../platform/server-conversation-runtime.js").MessageListOptions) => {
        const capabilities=await serverRuntime.contentCapabilities?.(workspaceId) ?? null;
        if (isCurrent()) setMediaSupport(capabilities === null ? "unsupported" : "supported");
        const page = capabilities !== null && serverRuntime.contentMessages !== undefined
          ? serverRuntime.contentMessages(workspaceId,threadId,options)
          : serverRuntime.messages(workspaceId,threadId,options);
        const history = await page;
        if (options.runCursor != null || history.messages.length === 0 || serverRuntime.fileMetadata === undefined) return history;
        try {
          if (await serverRuntime.fileCapabilities?.(workspaceId) == null) return history;
          const metadata = await serverRuntime.fileMetadata(workspaceId, threadId, history.messages.map((entry) => entry.message_id));
          const byId = new Map(metadata.messages.map((entry) => [entry.message_id, entry.files]));
          return { ...history, messages: history.messages.map((entry) => byId.has(entry.message_id)
            ? { ...entry, files: byId.get(entry.message_id)! } : entry) };
        } catch {
          // Optional file descriptions cannot erase an authenticated history page.
          return history;
        }
      };
      const readPage = (cursor: number | null) => {
        const sourceKey = `${workspaceId}\u0000${threadId}\u0000${cursor ?? "latest"}`;
        let source = messageSourceFlightsRef.current.get(sourceKey);
        if (source === undefined) {
          let tracked: Promise<ServerConversationHistoryPage>;
          tracked = readSourcePage({
              beforeThreadSequence: cursor,
              limit: 60,
            })
            .finally(() => {
              if (messageSourceFlightsRef.current.get(sourceKey) === tracked) {
                messageSourceFlightsRef.current.delete(sourceKey);
              }
            });
          messageSourceFlightsRef.current.set(sourceKey, tracked);
          source = tracked;
        }
        return source;
      };
      const source = (async () => {
        if (mode === "replace" && workspacePage.kind !== "local_personal" && serverRuntime.readDisplayCache !== undefined) {
          try {
            const cached = await serverRuntime.readDisplayCache(workspaceId, threadId);
            if (!isCurrent()) return null;
            cacheBindingsRef.current.set(threadId, cached.binding_fence);
            cacheMessagesRef.current.set(threadId, cached.messages);
            historyAnchorRef.current = cached.anchor_message_id;
            if (cached.messages.length > 0) setMessageWindow({ messages: cached.messages, olderCursor: null });
          } catch {
            // Cache availability never changes source authority or blocks a source read.
          }
        }
        return mode === "prepend"
          ? readPage(before).then((page) => ({
              messages: page.messages,
              latestPage: page,
              oldestPage: page,
              anchorKey: historyAnchorRef.current,
            }))
          : readConversationHistoryWindow(
              historyAnchorRef.current,
              async (cursor) => {
                const page = await readPage(cursor);
                return {
                  ...page,
                  nextCursor: page.next_before_thread_sequence,
                };
              },
              (message: ServerConversationHistoryMessage) => message.message_id,
              isCurrent,
              (items) =>
                needsEarlierFrameworkOutput(
                  items.filter((message) => isServerAssistantRole(message.author_role_id)),
                  durableOutputPrefixesRef.current,
                  serverOutputSourceKey,
                ),
            );
      })();
      return source
        .then(async (history) => {
          if (history === null || !isCurrent()) return;
          const runWindow =
            mode === "prepend"
              ? null
              : await readFrameworkRunWindow<ServerConversationHistoryPage>(
                  history.latestPage,
                  (runCursor, requestIds) =>
                    readSourcePage({
                      beforeThreadSequence: null,
                      limit: 60,
                      runCursor,
                      ...(requestIds === undefined
                        ? {}
                        : { runRequestIds: requestIds }),
                    }),
                  isCurrent,
                );
          if (!isCurrent() || (mode !== "prepend" && runWindow === null))
            return;
          for (const message of history.messages) {
            durableMessageKeysRef.current.add(message.message_id);
            if (message.response_ordinal === 0 && isServerAssistantRole(message.author_role_id)) {
              const key = frameworkOutputKey(message, serverOutputSourceKey);
              if (key !== undefined) durableOutputPrefixesRef.current.add(key);
            }
          }
          if (mode === "prepend") {
            anchorPrepend();
            browsingEarlierRef.current = true;
            setBrowsingEarlier(true);
          }
          setMessageWindow((current) =>
            mergeServerMessageWindow(
              { ...current, messages: current.messages.filter((message) => message.thread_id === threadId) },
              history.messages,
              { direction: mode === "prepend" ? "earlier" : "latest",
                ...(mode === "refresh" ? {} : { cursor: history.oldestPage.next_before_thread_sequence }),
                browsingEarlier: browsingEarlierRef.current, replace: mode === "replace" },
            ),
          );
          if (mode !== "prepend") {
            historyAnchorRef.current = history.anchorKey;
            const stateError = runWindow?.stateError ?? null;
            setFrameworkStateError(stateError);
            if (stateError === null) {
              frameworkRunsRef.current = runWindow?.runs;
              setFrameworkRuns(runWindow?.runs);
            }
          }
          if (workspacePage.kind !== "local_personal" && mode !== "prepend") {
            const merged = mergeMessages(cacheMessagesRef.current.get(threadId) ?? [], history.messages).messages.slice(-160);
            cacheMessagesRef.current.set(threadId, merged);
            const binding = cacheBindingsRef.current.get(threadId);
            const description = cacheDescriptionsRef.current.get(threadId);
            if (binding !== undefined && description !== undefined && serverRuntime.writeDisplayCache !== undefined) {
              const previous = cacheWriteFlightsRef.current.get(threadId) ?? Promise.resolve();
              let tracked: Promise<void>;
              tracked = previous.catch(() => undefined).then(() => serverRuntime.writeDisplayCache!(
                workspaceId, threadId, binding, merged, description.display_title, description.conversation_kind,
              )).catch(() => undefined).finally(() => {
                if (cacheWriteFlightsRef.current.get(threadId) === tracked) cacheWriteFlightsRef.current.delete(threadId);
              });
              cacheWriteFlightsRef.current.set(threadId, tracked);
            }
          }
          if (runWindow?.stateError === null || mode === "prepend")
            setError(null);
        })
        .catch((cause) => {
          if (isCurrent() && !frameworkConversationReadDeferred(cause)) {
            setError(
              frameworkConversationError(
                cause,
                "消息记录加载失败，请稍后重试。",
              ),
            );
          }
        });
    },
    [anchorPrepend, serverRuntime, workspaceId, workspacePage.kind],
  );

  useEffect(() => {
    if (!selectedContact.startsWith("server:")) return;
    cacheMessagesRef.current.clear();
    cacheBindingsRef.current.clear();
    historyAnchorRef.current = null;
    browsingEarlierRef.current = false;
    setBrowsingEarlier(false);
    durableMessageKeysRef.current.clear();
    durableOutputPrefixesRef.current.clear();
    setFrameworkRuns(undefined);
    frameworkRunsRef.current = undefined;
    setFrameworkStateError(null);
    if (selectedThreadId === null) {
      messageLoadRef.current += 1;
      setMessageWindow({ messages: [], olderCursor: null });
      return;
    }
    void loadMessages(selectedContact, selectedThreadId, null, "replace");
  }, [loadMessages, selectedContact, selectedThreadId]);

  useEffect(() => {
    const visibleIds = new Set(messages.map((message) => message.message_id));
    for (const key of durableMessageKeysRef.current) {
      if (!visibleIds.has(key)) durableMessageKeysRef.current.delete(key);
    }
    const visibleResponses = new Set(messages.flatMap((message) => {
      const key = frameworkOutputKey(message, serverOutputSourceKey);
      return key === undefined ? [] : [key];
    }));
    for (const key of durableOutputPrefixesRef.current) {
      if (!visibleResponses.has(key)) durableOutputPrefixesRef.current.delete(key);
    }
  }, [messages]);

  useEffect(() => {
    if (
      !bodyActive ||
      !serverEnabled ||
      serverAccessInvalidated ||
      selectedThreadId === null ||
      !selectedContact.startsWith("server:") ||
      (messagesElementRef.current?.getClientRects().length ?? 0) === 0 ||
      readInFlightRef.current.has(selectedThreadId)
    )
      return;
    const thread = threads.find((item) => item.thread_id === selectedThreadId);
    if (thread === undefined) return;
    // Only durable rows committed to this visible surface prove a read range.
    const displayed = messages.filter((message) =>
      durableMessageKeysRef.current.has(message.message_id),
    );
    const latest = continuousDisplayedThreadSequence(
      displayed,
      thread.last_read_thread_sequence,
    );
    if (latest <= thread.last_read_thread_sequence) return;
    const threadId = selectedThreadId;
    readInFlightRef.current.set(threadId, latest);
    void serverRuntime
      .markRead(workspaceId, threadId, latest, new RemoteMutationKeyLease())
      .then((result) => {
        if (!mountedRef.current || serverRuntimeRef.current !== serverRuntime)
          return;
        setThreads((current) =>
          current.map((item) => {
            if (item.thread_id !== threadId) return item;
            const lastRead = Math.max(
              item.last_read_thread_sequence,
              result.last_read_thread_sequence,
            );
            const latestSequence = Math.max(
              item.latest_thread_sequence,
              latest,
              lastRead,
            );
            return {
              ...item,
              latest_thread_sequence: latestSequence,
              last_read_thread_sequence: lastRead,
              unread_count: Math.max(0, latestSequence - lastRead),
            };
          }),
        );
      })
      .catch(() => undefined)
      .finally(() => {
        if (readInFlightRef.current.get(threadId) === latest)
          readInFlightRef.current.delete(threadId);
      });
  }, [
    bodyActive,
    messages,
    selectedContact,
    selectedThreadId,
    serverAccessInvalidated,
    serverEnabled,
    serverRuntime,
    threads,
    workspaceId,
  ]);

  useEffect(() => {
    if (
      !active ||
      !serverEnabled ||
      !selectedContact.startsWith("server:") ||
      selectedThreadId === null
    ) {
      return;
    }
    const contact = selectedContact;
    const threadId = selectedThreadId;
    const poller = createCompletionDrivenPoller(
      () => loadMessages(contact, threadId, null, "refresh"),
      8_000,
      undefined,
      serverRuntime.connectionState?.polling(workspaceId),
    );
    poller.start(false);
    return () => poller.stop();
  }, [
    active,
    loadMessages,
    selectedContact,
    selectedThreadId,
    serverEnabled,
    serverRuntime,
    workspaceId,
  ]);

  useEffect(() => {
    if (commitRevision === 0 || !active || !serverEnabled) return;
    void refreshDirectory(true).then(() => {
      if (selectedThreadId !== null)
        return loadMessages(selectedContact, selectedThreadId, null, "refresh");
    });
  }, [
    commitRevision,
    active,
    serverEnabled,
    refreshDirectory,
    selectedThreadId,
    selectedContact,
    loadMessages,
  ]);

  async function sendMessage(event: FormEvent<HTMLFormElement>) {
    event.preventDefault();
    const body = draft.trim();
    const sentAttachments=selectedAttachments;
    const sentFiles = selectedFiles;
    if (sentFiles.length > 0 && fileTargetUnsupported) {
      setError("与北辰中枢（AI）私聊时暂不支持普通附件，内容已保留。");
      return;
    }
    if (
      readOnly || sendingRef.current ||
      sending ||
      (body.length === 0 && sentAttachments.length === 0 && sentFiles.length === 0) ||
      Array.from(body).length > 4_000 ||
      !selectedContact.startsWith("server:") || !sourceReady || selectedCached !== undefined
    ) {
      return;
    }
    const target: ServerConversationMessageTarget | null = managedId === undefined ? messageTarget(selectedContact) : { kind: "direct_thread", thread_id: managedId };
    if (target === null) return;
    const contact = selectedContact;
    const replyToMessageId = replyingTo?.message_id ?? null;
    const lease = composerAuthority.beginSend();
    if (lease === null) return;
    let accepted = false;
    sendingRef.current = true;
    try {
      const content=sentAttachments.length === 0 ? null : composeHumanConversationContent(body,sentAttachments);
      if (sentFiles.length > 0 && (fileSupport !== "supported" || serverRuntime.sendFileMessage === undefined || content !== null))
        throw new Error("Conversation files are unavailable");
      if (content !== null && (mediaSupport !== "supported" || serverRuntime.sendContentMessage === undefined)) throw new Error("Conversation media is unavailable");
      const result = sentFiles.length > 0
        ? await serverRuntime.sendFileMessage!(workspaceId, { target, replyToMessageId, text: body, files: sentFiles }, lease)
        : content === null
        ? await serverRuntime.sendMessage(workspaceId,conversationComposeRequest(target,body,replyToMessageId),lease)
        : await serverRuntime.sendContentMessage!(workspaceId,{target,replyToMessageId,content},lease);
      accepted = true;
      if (!mountedRef.current || serverRuntimeRef.current !== serverRuntime)
        return;
      setThreads((current) => mergeThreads(current, result.thread));
      if (selectedContactRef.current === contact) {
        const wasBrowsingEarlier = browsingEarlierRef.current;
        if (wasBrowsingEarlier) {
          browsingEarlierRef.current = false;
          setBrowsingEarlier(false);
          historyAnchorRef.current = null;
        }
        if (selectedThreadIdRef.current === result.message.thread_id) followLatest();
        setDraft((current) => (current.trim() === body ? "" : current));
        setReplyingTo((current) =>
          current?.message_id === replyToMessageId ? null : current,
        );
        setMessageWindow((current) => mergeServerMessageWindow(wasBrowsingEarlier
          ? { messages: [], olderCursor: null } : current, [result.message]));
        setError(null);
      }
    } catch (cause) {
      if (
        mountedRef.current &&
        serverRuntimeRef.current === serverRuntime &&
        selectedContactRef.current === contact
      ) {
        setError(cause instanceof DesktopRuntimeError && cause.code === "conversation.target_offline"
          ? "对方的北辰中枢（AI）当前不在线，消息未发送；内容已保留。"
          : cause instanceof DesktopRuntimeError && cause.code === "conversation.files_target_unsupported"
            ? "与北辰中枢（AI）私聊时暂不支持普通附件，内容已保留。"
          : cause instanceof DesktopRuntimeError && cause.safeParams?.send_dispatched === false
            ? "本次未派发消息，原内容已保留。" : "消息发送结果待确认，请刷新原会话。");
      }
    } finally {
      sendingRef.current = false;
      composerAuthority.finishSend(accepted, body, replyToMessageId, sentAttachments, sentFiles);
    }
  }

  async function sendSticker({ contentAttachment }: ConversationStickerStage) {
    if (readOnly || sendingRef.current || sending || !sourceReady || selectedCached !== undefined || mediaSupport !== "supported" ||
      serverRuntime.sendContentMessage === undefined || !selectedContact.startsWith("server:"))
      throw new Error("Conversation media is unavailable");
    const target: ServerConversationMessageTarget | null = managedId === undefined ? messageTarget(selectedContact) : { kind: "direct_thread", thread_id: managedId };
    if (target === null) throw new Error("Conversation target is unavailable");
    const contact = selectedContact;
    const authority = composerAuthority;
    const lease = authority.beginSend();
    if (lease === null) throw new Error("Conversation is sending");
    sendingRef.current = true;
    let accepted = false;
    try {
      const content = composeHumanConversationContent("", [contentAttachment]);
      const result = await serverRuntime.sendContentMessage(workspaceId, { target, replyToMessageId: null, content }, lease);
      accepted = true;
      if (!mountedRef.current || serverRuntimeRef.current !== serverRuntime) return true;
      setThreads((current) => mergeThreads(current, result.thread));
      if (selectedContactRef.current === contact) {
        const wasBrowsingEarlier = browsingEarlierRef.current;
        if (wasBrowsingEarlier) {
          browsingEarlierRef.current = false;
          setBrowsingEarlier(false);
          historyAnchorRef.current = null;
        }
        if (selectedThreadIdRef.current === result.message.thread_id) followLatest();
        setMessageWindow((current) => mergeServerMessageWindow(wasBrowsingEarlier
          ? { messages: [], olderCursor: null } : current, [result.message]));
        setError(null);
      }
      return true;
    } catch (cause) {
      if (mountedRef.current && serverRuntimeRef.current === serverRuntime && selectedContactRef.current === contact)
        setError(cause instanceof DesktopRuntimeError && cause.code === "conversation.target_offline"
          ? "对方的北辰中枢（AI）当前不在线，消息未发送；内容已保留。"
          : cause instanceof DesktopRuntimeError && cause.safeParams?.send_dispatched === false
          ? "本次未派发表情消息，文字草稿已保留。" : "表情消息发送结果待确认，请刷新原会话。");
      throw cause;
    } finally {
      sendingRef.current = false;
      authority.finishMutation(accepted);
    }
  }

  async function pickFiles() {
    if (pickingFiles || pickingImages || sending || !sourceReady || selectedCached !== undefined) return;
    const authority = composerAuthority;
    setPickingFiles(true);
    try {
      authority.addFiles(await selectConversationFiles(4 - authority.snapshot().files.length));
    } catch (cause) {
      setError(cause instanceof Error ? cause.message : "附件未添加，请重试。");
    } finally {
      setPickingFiles(false);
    }
  }

  async function pickImages(pasted?: File) {
    if (pickingImages || pickingFiles || !bodyActive) return;
    const authority = composerAuthority;
    const { sending, files, attachments } = authority.snapshot();
    if (sending || !sourceReady || selectedCached !== undefined || mediaSupport !== "supported" ||
      serverRuntime.sendContentMessage === undefined || files.length > 0) {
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
      if (mountedRef.current && selectedContactRef.current === selectedContact) setError(pasted === undefined && cause instanceof Error
        ? cause.message : "图片未添加。请使用 PNG、JPEG、WebP 或 GIF 图片，每张不超过 32 MB。");
    } finally { setPickingImages(false); }
  }

  async function performFrameworkRunAction(
    run: FrameworkRun,
    answer: FrameworkInteractionAnswer | null,
    _lease: RemoteMutationKeyLease,
  ): Promise<void> {
    const lease = composerAuthority.beginSend();
    if (lease === null) throw new Error("当前对话已有提交正在处理中。");
    let accepted = false;
    const contact = selectedContact;
    const threadId = selectedThreadId;
    const isCurrent = () =>
      mountedRef.current &&
      frameworkRuntimeRef.current === frameworkRuntime &&
      selectedContactRef.current === contact &&
      selectedThreadIdRef.current === threadId;
    try {
      if (
        !isCurrent() ||
        threadId === null ||
        frameworkRunsRef.current?.find((item) => item.run_id === run.run_id)
          ?.run_handle !== run.run_handle
      )
        throw new Error("请求状态已更新，请刷新后重试。");
      if (answer === null)
        await cancelFrameworkRun(
          frameworkRuntime,
          workspaceId,
          run,
          lease,
          threadId,
        );
      else
        await respondFrameworkInteraction(
          frameworkRuntime,
          workspaceId,
          run,
          answer,
          lease,
          threadId,
        );
      accepted = true;
      if (isCurrent()) await loadMessages(contact, threadId, null, "refresh");
    } catch (cause) {
      if (isCurrent())
        setError(frameworkConversationError(cause, "本次请求操作失败"));
      throw cause;
    } finally {
      composerAuthority.finishMutation(accepted);
    }
  }
  const frameworkRunHandlers = {
    onRespond: (
      run: FrameworkRun,
      answer: FrameworkInteractionAnswer,
      lease: RemoteMutationKeyLease,
    ) => performFrameworkRunAction(run, answer, lease),
    onCancel: (run: FrameworkRun, lease: RemoteMutationKeyLease) =>
      performFrameworkRunAction(run, null, lease),
  };

  function selectContact(contact: ContactId): void {
    setShowSessionSidebar(true);
    setShowMembers(false);
    if (selectedContactRef.current === contact) {
      showPane("chat");
      return;
    }
    messageLoadRef.current += 1;
    selectedContactRef.current = contact;
    selectedThreadIdRef.current =
      threadForContact(threads, contact)?.thread_id ?? null;
    setSelectedContact(contact);
    setMessageWindow({ messages: [], olderCursor: null });
    historyAnchorRef.current = null;
    browsingEarlierRef.current = false;
    setBrowsingEarlier(false);
    durableMessageKeysRef.current.clear();
    durableOutputPrefixesRef.current.clear();
    setFrameworkRuns(undefined);
    frameworkRunsRef.current = undefined;
    setFrameworkStateError(null);
    setError(null);
    showPane("chat");
  }

  async function returnToLatest() {
    if (selectedThreadId === null) return;
    followLatest();
    browsingEarlierRef.current = false;
    setBrowsingEarlier(false);
    historyAnchorRef.current = null;
    durableMessageKeysRef.current.clear();
    durableOutputPrefixesRef.current.clear();
    setMessageWindow({ messages: [], olderCursor: null });
    await loadMessages(selectedContact, selectedThreadId, null, "replace");
  }

  const serverContacts = filterConversationMembers(members, contactQuery);
  const serverGroups = threads.filter(
    (thread) =>
      thread.kind === "group" &&
      thread.display_name
        .toLocaleLowerCase("zh-CN")
        .includes(contactQuery.trim().toLocaleLowerCase("zh-CN")),
  );
  const fileTargetUnsupported = managedId !== undefined || selectedMember?.role_id === "framework" || selectedMember?.role_id === "guest_framework";
  const headerTitle =
    selectedCached !== undefined ? selectedCached.display_title : selectedContact === "server:public"
      ? "服务器公共聊天室"
      : selectedThread?.kind === "group"
        ? selectedThread.display_name
        : (selectedMember?.display_name ?? assistantName);
  const beichenMeta =
    workspacePage.kind === "trusted_device"
      ? workspacePage.display_name
      : beichenAvailability === "available"
        ? "本机智能中枢"
        : beichenAvailability === "owner_disabled"
          ? "服务器主人已停用"
          : "安全身份映射尚未启用";

  const sessionParent: ConversationSidebarParent = {
    label: "返回工作区会话列表",
    onBack: () => { setShowSessionSidebar(false); showPane("contacts"); },
  };

  return (
    <section
      ref={surfaceRef}
      className="conversation-module"
      aria-label="对话模块"
      data-mobile-pane={mobilePane}
      data-presentation={presentation}
      data-managed={managedId !== undefined}
      data-single-pane={managedId === undefined && contacts.singlePane ? "true" : undefined}
      data-contacts-compact={contacts.compact ? "true" : undefined}
      data-resizing-contacts={contacts.resizing ? "true" : undefined}
      style={contacts.style}
    >
      {usingSessionSidebar ? <div className="conversation-sidebar__scope">
        {beichenSidebar && typeof beichenConversation === "function" ? beichenConversation(active, sessionParent)
          : renderBeichenSessions && selectedMember && sessionTarget ? renderBeichenSessions({
            active, authority: "server", workspaceId, target: sessionTarget, port: sessionPort, parent: sessionParent,
            name: selectedMember.display_name,
            renderSession: (summary, detailActive) => <ConversationSurfaceSession {...props} key={summary.session.conversation_id}
              active={detailActive} presentation="split" managedSession={summary} hideAiContacts renderBeichenSessions={undefined} />,
          }) : <>
            <ConversationSidebarHeader title="北辰中枢（AI）会话" parent={sessionParent} />
            <p className="conversation-module__state" role="status">会话来源暂不可用</p>
          </>}
      </div> : <>
      {managedId === undefined && <aside
        id={contacts.contactsId}
        className="conversation-module__contacts"
        aria-label="工作区会话列表"
      >
        <ConversationSidebarHeader title={listingMembers ? "成员名单" : "对话"}
          subtitle={serverPage?.display_name ?? workspacePage.display_name}
          parent={listingMembers ? { label: "返回会话列表", onBack: () => setShowMembers(false) } : sidebarParent}>
          <ConversationContactActions>{(close) => <>
            {serverEnabled &&
            !serverAccessInvalidated &&
            presentation === "split" ? (
              <ConversationGroupToolbar
                runtime={serverRuntime}
                workspaceId={workspaceId}
                members={authorDirectory ? serverMembers : []}
                allowManagement={canManageConversationGroups(
                  serverRuntime,
                  serverRuntimes.localServerConversation,
                  presentation,
                )}
                onCreated={async (group) => {
                  await refreshDirectory();
                  selectContact(`server:group:${group.thread_id}`);
                }}
              />
            ) : null}
            {serverEnabled && !serverAccessInvalidated ? (
              <>
                {selectedThread !== null && selectedThread.kind !== "direct" ? (
                  <ConversationMembersMenu
                    key={selectedThread.thread_id}
                    runtime={serverRuntime}
                    workspaceId={workspaceId}
                    threadId={selectedThread.thread_id}
                    name={headerTitle}
                    allowDissolve={presentation === "split"}
                  />
                ) : null}
              </>
            ) : null}
            <ConversationContactAction
              label={serverEnabled ? "刷新服务器对话" : "刷新 AI 形象与名称"}
              disabled={refreshing || (serverEnabled && loading)}
              onClick={() => { void handleRefresh(); close(); }}
              {...effectAttributes("press_feedback")}
            >
              {refreshing ? (
                <LoaderCircle className="spin" size={16} aria-hidden="true" />
              ) : (
                <RefreshCw size={16} aria-hidden="true" />
              )}
            </ConversationContactAction>
            {currentBusinessAccountId === undefined ? null : (
              <ServerConversationIdentity
                key={`${workspaceId}:${currentBusinessAccountId}`}
                businessAccountId={currentBusinessAccountId}
              />
            )}
          </>}</ConversationContactActions>
        </ConversationSidebarHeader>
        {!listingMembers && serverEnabled && !serverAccessInvalidated ? (
          <label className="conversation-module__search">
            <Search size={15} aria-hidden="true" />
            <span className="visually-hidden">搜索联系人</span>
            <input
              type="search"
              value={contactQuery}
              placeholder="搜索联系人或角色"
              onChange={(event) => setContactQuery(event.currentTarget.value)}
            />
            {contactQuery.length === 0 ? null : (
              <button
                type="button"
                aria-label="清除联系人搜索"
                title="清除搜索"
                onClick={() => setContactQuery("")}
                {...effectAttributes("press_feedback")}
              >
                <X size={13} aria-hidden="true" />
              </button>
            )}
          </label>
        ) : null}
        <div className="conversation-module__contact-list">
          {listingMembers ? (
            <WorkspaceMemberList
              runtime={serverRuntimes.roster}
              active={active}
              source={{
                kind: "server",
                workspaceId,
                localHost:
                  serverRuntime === serverRuntimes.localServerConversation,
              }}
            />
          ) : (
            <>
              {serverEnabled && !serverAccessInvalidated && <div className="conversation-sidebar__links">
                <ConversationSidebarLink label="工作区用户列表" icon={<Users size={16} aria-hidden="true" />}
                  onClick={() => setShowMembers(true)} />
              </div>}
              {showBeichen ? (
                <ContactButton
                  active={selectedContact === "beichen"}
                  icon={
                    assistantAvatar === null ? (
                      <Bot size={19} aria-hidden="true" />
                    ) : (
                      <img
                        className="conversation-module__contact-avatar"
                        src={assistantAvatar}
                        alt=""
                      />
                    )
                  }
                  label={assistantName}
                  meta={beichenMeta}
                  onClick={() => selectContact("beichen")}
                />
              ) : null}
              {cachedConversations.filter((entry) =>
                !threads.some((thread) => thread.thread_id === entry.conversation_id) &&
                entry.display_title.toLocaleLowerCase("zh-CN").includes(contactQuery.trim().toLocaleLowerCase("zh-CN")),
              ).map((entry) => <ContactButton
                key={`cached:${entry.conversation_id}`}
                active={selectedContact === `server:cached:${entry.conversation_id}`}
                icon={<History size={19} />}
                label={entry.display_title}
                meta="缓存会话"
                onClick={() => selectContact(`server:cached:${entry.conversation_id}`)}
              />)}
              {serverEnabled && !serverAccessInvalidated ? (
                <>
                  <p className="conversation-module__group-label">
                    {workspacePage.kind === "trusted_device"
                      ? "共享对话"
                      : "服务器"}
                  </p>
                  <ContactButton
                    active={selectedContact === "server:public"}
                    icon={<Users size={19} aria-hidden="true" />}
                    label="公共聊天室"
                    meta="全体成员"
                    unread={
                      threadForContact(threads, "server:public")
                        ?.unread_count ?? 0
                    }
                    onClick={() => selectContact("server:public")}
                  />
                  {serverGroups.map((thread) => (
                    <ContactButton
                      key={thread.thread_id}
                      active={
                        selectedContact === `server:group:${thread.thread_id}`
                      }
                      icon={<Users size={19} aria-hidden="true" />}
                      label={thread.display_name}
                      meta="群聊"
                      unread={thread.unread_count}
                      onClick={() =>
                        selectContact(`server:group:${thread.thread_id}`)
                      }
                    />
                  ))}
                  {serverContacts.filter((member) => !hideAiContacts || (member.role_id !== "framework" && member.role_id !== "guest_framework")).map((member) => (
                    <ContactButton
                      key={member.member_id}
                      active={selectedContact === `server:${member.member_id}`}
                      icon={
                        guestActors.find(
                          (actor) => actor.actor_id === member.member_id,
                        )?.avatar_data_url ? (
                          <img
                            className="conversation-module__contact-avatar"
                            src={
                              guestActors.find(
                                (actor) => actor.actor_id === member.member_id,
                              )?.avatar_data_url ?? ""
                            }
                            alt=""
                          />
                        ) : member.role_id === "guest_framework" ? (
                          <Bot size={19} aria-hidden="true" />
                        ) : frameworkProfile?.member_id === member.member_id &&
                          frameworkProfile.avatar_data_url ? (
                          <img
                            className="conversation-module__contact-avatar"
                            src={frameworkProfile.avatar_data_url}
                            alt=""
                          />
                        ) : (
                          <MemberAvatar name={member.display_name} />
                        )
                      }
                      label={member.display_name}
                      meta={
                        member.role_id === "framework" ? "" : member.role_label
                      }
                      activeConversation={member.presence !== null}
                      unread={
                        threadForContact(threads, `server:${member.member_id}`)
                          ?.unread_count ?? 0
                      }
                      onClick={() =>
                        selectContact(`server:${member.member_id}`)
                      }
                    />
                  ))}
                  {contactQuery.trim().length > 0 &&
                  serverContacts.length === 0 &&
                  serverGroups.length === 0 ? (
                    <p className="conversation-module__search-empty">
                      没有匹配的联系人
                    </p>
                  ) : null}
                </>
              ) : null}
              {!showBeichen && (!serverEnabled || serverAccessInvalidated) ? (
                <div className="conversation-module__unavailable" role="status">
                  <Users size={22} aria-hidden="true" />
                  <p>当前工作区没有可用联系人。</p>
                  <small>开关北辰中枢（AI）不会影响已开放的服务器成员对话。</small>
                </div>
              ) : null}
            </>
          )}
        </div>
      </aside>}

      {managedId === undefined && <hr className="conversation-module__splitter" {...contacts.separator} />}

      <div className="conversation-module__chat conversation-module__chat--unified">
        <button
          ref={contacts.backRef}
          className="conversation-module__mobile-back"
          type="button"
          aria-controls={contacts.contactsId}
          title="返回服务器联系人"
          onClick={() => showPane("contacts")}
          {...effectAttributes("press_feedback")}
        >
          <ChevronLeft size={18} aria-hidden="true" />
          <span>返回服务器联系人</span>
        </button>
        {serverAccessInvalidated && selectedContact.startsWith("server:") ? (
          <div className="conversation-module__unavailable" role="status">
            <Users size={22} aria-hidden="true" />
            <p>当前身份已不能使用该工作区对话。</p>
          </div>
        ) : beichenSidebar || sessionTarget !== null ? (
          <p className="unified-conversation__empty">选择一个会话</p>
        ) : selectedContact === "beichen" ? (
          showBeichen && beichenAvailability === "available" ? (
            <div className="conversation-module__beichen">
              {typeof beichenConversation === "function"
                ? beichenConversation(
                    bodyActive,
                  )
                : beichenConversation}
            </div>
          ) : (
            <ConversationUnavailable availability={beichenAvailability} />
          )
        ) : (
          <>
            <ConversationMessageViewport
              scroll={messageScroll}
              label={headerTitle}
              onLoadLatest={browsingEarlier ? () => void returnToLatest() : undefined}
            >
              {!sourceReady && messages.length > 0 ? <p className="conversation-module__state" role="status">缓存会话</p> : null}
              {frameworkStateError === null ||
              !frameworkStateRelevant ? null : (
                <p className="conversation-module__state" role="status">
                  请求状态暂缓更新（{frameworkStateError}）
                </p>
              )}
              {selectedFrameworkContact &&
              frameworkRuns === undefined &&
              frameworkStateError === null &&
              messages.length > 0 ? (
                <p className="conversation-module__state" role="status">
                  远端版本尚未提供请求状态与交互回应。
                </p>
              ) : null}
              {olderCursor === null ? null : (
                <button
                  type="button"
                  className="conversation-module__older"
                  onClick={() =>
                    selectedThread === null
                      ? undefined
                      : void loadMessages(
                          selectedContact,
                          selectedThread.thread_id,
                          olderCursor,
                          "prepend",
                        )
                  }
                  {...effectAttributes("press_feedback")}
                >
                  查看更早消息
                </button>
              )}
              {loading && messages.length === 0 ? (
                <p className="conversation-module__state">
                  <LoaderCircle className="spin" size={18} aria-hidden="true" />
                  正在加载联系人
                </p>
              ) : messages.length === 0 ? (
                <div className="conversation-module__empty">
                  <MessageSquareText size={28} aria-hidden="true" />
                  <h3>从一条留言开始</h3>
                  <p>消息以当前服务器角色发送，对方可以看到昵称与角色权限。</p>
                </div>
              ) : (
                presentedMessages.map(
                  ({ message, text, responseId, segments, ...delivery }) => {
                    const assistant = isServerAssistantRole(message.author_role_id);
                    const avatar = authorDirectory === null ? null
                      : message.author_role_id === "guest_framework" ? guestAuthorAvatars.get(message.author_member_id)
                      : message.author_role_id === "framework" && message.author_member_id === authorDirectory.frameworkMemberId &&
                        frameworkProfile?.enabled === true && frameworkProfile.member_id === message.author_member_id
                        ? frameworkProfile.avatar_data_url
                        : null;
                    const hasMessageSource = (segment: ServerConversationHistoryMessage) =>
                      bodyActive && sourceReady && selectedCached === undefined && !serverAccessInvalidated &&
                      selectedThreadId === segment.thread_id && (workspacePage.kind === "local_personal" ||
                        durableMessageKeysRef.current.has(segment.message_id));
                    const referenced =
                      message.reply_to_message_id === null
                        ? null
                        : (messages.find(
                            (candidate) =>
                              candidate.thread_id === message.thread_id && candidate.message_id ===
                              message.reply_to_message_id,
                          ) ?? null);
                    return (
                      <article
                        key={
                          responseId === null
                            ? message.message_id
                            : frameworkOutputKey(message, serverOutputSourceKey)
                        }
                        className="conversation-module__message"
                        data-self={message.author_member_id === selfMemberId}
                        data-assistant={assistant}
                      >
                        <ConversationMessageAuthor
                          identityKey={JSON.stringify(["server", workspaceId, message.author_member_id])}
                          displayName={message.author_display_name}
                          detail={message.author_role_id === "framework" ? undefined : message.author_role_label}
                          avatarDataUrl={avatar}
                          createdAtMs={message.created_at_unix_ms}
                        />
                        {message.reply_to_message_id === null ? null : <ConversationReplyContext target={referenced} />}
                        <ConversationMessageContent workspaceId={workspaceId} scope="server" assistant={assistant}
                          contentComplete={delivery.contentComplete} segments={segments.map((segment) => ({
                            content: segment.content,
                            legacyText: segment.body_text,
                            conversationId: segment.thread_id,
                            messageId: segment.message_id,
                            files: segment.files,
                            sourceReady: hasMessageSource(segment),
                          }))} />
                        <FrameworkOutputDeliveryNotice {...delivery} />
                        <footer>
                          <ConversationMessageCopy partial={!delivery.contentComplete}
                            text={delivery.contentComplete ? text : segments.map((segment) => segment.body_text).join("\n")} />
                          <button
                            type="button"
                            aria-label={`回复${message.author_display_name}`}
                            title="回复此消息"
                            disabled={readOnly || sending || !hasMessageSource(message) || (responseId !== null && message.response_ordinal !== 0)}
                            onClick={() => setReplyingTo(message)}
                            {...effectAttributes("press_feedback")}
                          >
                            <Quote size={13} aria-hidden="true" />
                          </button>
                        </footer>
                        {(workspacePage.kind === "trusted_device"
                          ? []
                          : (runsByRequest.get(message.message_id) ?? [])
                        ).map((run) => (
                          <FrameworkRunControls
                            key={`${run.run_id}:${run.interaction?.interaction_id ?? "none"}`}
                            run={run}
                            questionVisible={frameworkQuestionVisible(run, questionRows)}
                            {...frameworkRunHandlers}
                          />
                        ))}
                      </article>
                    );
                  },
                )
              )}
              {(workspacePage.kind === "trusted_device"
                ? []
                : unattachedFrameworkRuns
              ).map((run) => (
                <FrameworkRunControls
                  key={`${run.run_id}:${run.interaction?.interaction_id ?? "none"}`}
                  run={run}
                  questionVisible={frameworkQuestionVisible(run, questionRows)}
                  {...frameworkRunHandlers}
                />
              ))}
            </ConversationMessageViewport>
            {!readOnly && <form
              className="conversation-module__composer"
              onSubmit={sendMessage}
            >
              {selectedFiles.length === 0 && selectedAttachments.length === 0 && replyingTo === null ? null : (
                <div className="conversation-module__composer-drafts">
                  <ConversationImageDrafts attachments={selectedAttachments} disabled={sending || pickingImages} onRemove={composerAuthority.removeAttachment}/>
                  <ConversationFileDrafts files={selectedFiles} disabled={sending || pickingFiles} onRemove={removeFile} />
                  {replyingTo === null ? null : <ConversationReplyDraft target={replyingTo} disabled={sending} onCancel={() => setReplyingTo(null)} />}
                </div>
              )}
              <div className="conversation-module__composer-toolbar" role="toolbar" aria-label="消息工具">
                <ConversationMarkdownTools key={markdownInput.scopeKey} {...markdownInput.tools} />
                <button type="button" className="conversation-module__composer-button" aria-label="添加图片"
                  title={mediaSupport === "supported" ? "添加图片" : mediaSupport === "unknown" ? "正在确认图片能力" : "对方尚不支持图片消息"}
                  disabled={sending || pickingImages || pickingFiles || !sourceReady || selectedCached !== undefined || mediaSupport !== "supported" ||
                    serverRuntime.sendContentMessage === undefined || selectedAttachments.length>=4 || selectedFiles.length>0} onClick={() => void pickImages()}>
                  {pickingImages ? <LoaderCircle className="spin" size={16}/> : <ImagePlus size={16}/>}</button>
                <button type="button" className="conversation-module__composer-button" aria-label="添加附件"
                  title={fileTargetUnsupported ? "与北辰中枢（AI）私聊时暂不支持普通附件" : fileSupport === "supported" ? "添加附件" : fileSupport === "unknown" ? "正在确认附件能力" : "对方尚不支持附件消息"}
                  disabled={sending || pickingFiles || pickingImages || !sourceReady || selectedCached !== undefined || fileSupport !== "supported" ||
                    serverRuntime.sendFileMessage === undefined || fileTargetUnsupported || selectedFiles.length >= 4 || selectedAttachments.length > 0}
                  onClick={() => void pickFiles()}>
                  {pickingFiles ? <LoaderCircle className="spin" size={16} /> : <Paperclip size={16} />}
                </button>
                <ConversationStickerPicker
                  triggerClassName="conversation-module__composer-button"
                  scopeKey={JSON.stringify([workspaceId,currentBusinessAccountId ?? null,selectedContact])}
                  disabledTitle={mediaSupport === "unknown" ? "正在确认图片消息能力" : mediaSupport === "unsupported" ? "对方尚不支持图片消息" : "当前对话暂不能添加表情包"}
                  disabled={sending || !sourceReady || selectedCached !== undefined || mediaSupport !== "supported" || serverRuntime.sendContentMessage === undefined}
                  onSelect={sendSticker}
                />
                <button type="button" className="conversation-module__composer-button" disabled
                  aria-label="语音输入" title="语音输入仅限与本机的北辰中枢（AI）对话">
                  <Mic size={16} aria-hidden="true" />
                </button>
              </div>
              <div className="conversation-module__composer-input">
                <textarea
                  key={markdownInput.scopeKey}
                  {...markdownInput.textarea}
                  value={draft}
                  maxLength={4_000}
                  rows={2}
                  aria-label={`发送给${headerTitle}`}
                  placeholder={
                    replyingTo === null
                      ? "写一条消息"
                      : `回复 ${replyingTo.author_display_name}`
                  }
                  disabled={sending}
                  onPaste={(event) => {
                    const image = clipboardImageFromPaste(event.nativeEvent);
                    if (image === null) return;
                    event.preventDefault();
                    void pickImages(image);
                  }}
                  onKeyDown={(event) => {
                    if (!markdownInput.handleKeyDown(event) && event.key === "Enter" && !event.shiftKey) {
                      event.preventDefault();
                      event.currentTarget.form?.requestSubmit();
                    }
                  }}
                />
              </div>
              <div className="conversation-module__composer-footer">
                <span className="conversation-module__composer-meta">{Array.from(draft).length}/4000</span>
                <div className="conversation-module__composer-actions">
                  <button
                    type="submit"
                    className="conversation-module__composer-button conversation-module__send"
                    aria-label="发送消息"
                    title="发送"
                    disabled={sending || pickingFiles || pickingImages || !sourceReady || selectedCached !== undefined ||
                      (draft.trim().length === 0 && selectedAttachments.length === 0 && selectedFiles.length === 0)}
                    {...effectAttributes("press_feedback")}
                  >
                    {sending ? (
                      <LoaderCircle
                        className="spin"
                        size={18}
                        aria-hidden="true"
                      />
                    ) : (
                      <Send size={18} aria-hidden="true" />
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

function ContactButton({
  active,
  icon,
  label,
  meta,
  activeConversation = false,
  unread = 0,
  onClick,
}: Readonly<{
  active: boolean;
  icon: React.ReactNode;
  label: string;
  meta: string;
  activeConversation?: boolean;
  unread?: number;
  onClick: () => void;
}>) {
  return (
    <button
      type="button"
      className="conversation-module__contact"
      aria-label={`${label}，${meta}${unread > 0 ? `，${unread} 条未读` : ""}`}
      aria-current={active ? "page" : undefined}
      title={label}
      onClick={onClick}
      {...effectAttributes("press_feedback")}
    >
      <span className="conversation-module__avatar">
        {icon}
        {activeConversation ? (
          <Circle size={8} fill="currentColor" aria-label="对话活跃" />
        ) : null}
      </span>
      <span>
        <strong>{label}</strong>
        <small>{meta}</small>
      </span>
      {unread > 0 ? (
        <b>
          <span aria-hidden="true">{Math.min(unread, 99)}</span>
          <span className="visually-hidden">{unread} 条未读</span>
        </b>
      ) : null}
    </button>
  );
}

function MemberAvatar({ name }: Readonly<{ name: string }>) {
  const initial = Array.from(name.trim()).at(0) ?? "人";
  return <span aria-hidden="true">{initial}</span>;
}

function ConversationUnavailable({
  availability,
}: Readonly<{ availability: BeichenAvailability }>) {
  const serverProjection = availability !== "hidden";
  return (
    <div
      className="conversation-module__empty conversation-module__empty--full"
      role="status"
    >
      <Bot size={30} aria-hidden="true" />
      <h2>
        {availability === "hidden"
          ? "当前没有可用联系人"
          : availability === "owner_disabled"
            ? "服务器已关闭与北辰中枢（AI）的对话"
            : "服务器中的北辰中枢（AI）暂时无法使用"}
      </h2>
      <p>
        {availability === "hidden"
          ? "请启用本机的北辰中枢（AI），或开放、加入支持对话的服务器。"
          : availability === "identity_mapping_unavailable"
            ? "尚未开启安全身份映射，服务器成员的问题不会发给本机的北辰中枢（AI）。"
            : "这只影响北辰中枢（AI）联系人，不会关闭服务器公共聊天室或成员留言。"}
      </p>
      {serverProjection ? <small>服务器成员聊天保持独立可用。</small> : null}
    </div>
  );
}

function resolveBeichenAvailability(
  page: WorkspacePageDeclaration,
  localBeichenEnabled: boolean,
): BeichenAvailability {
  if (page.kind === "local_personal") {
    return localBeichenEnabled ? "available" : "hidden";
  }
  if (page.kind === "trusted_device") return "available";
  // Remote Beichen is a host-side contact, never the local desktop runtime.
  return "hidden";
}

function workspaceConversationAvailable(page: WorkspacePageDeclaration) {
  return (
    page.kind === "server" &&
    page.fixed_modules.some(
      (module) =>
        module.module_id === "server.conversation" &&
        module.availability === "available" &&
        module.service_mode === "workspace_service",
    )
  );
}

function threadForContact(
  threads: ReadonlyArray<ServerConversationThreadSummary>,
  contact: ContactId,
): ServerConversationThreadSummary | null {
  if (contact === "beichen") return null;
  if (contact.startsWith("server:cached:")) return null;
  if (contact === "server:public") {
    return threads.find((thread) => thread.kind === "public_room") ?? null;
  }
  if (contact.startsWith("server:group:"))
    return (
      threads.find(
        (thread) =>
          thread.kind === "group" &&
          thread.thread_id === contact.slice("server:group:".length),
      ) ?? null
    );
  const memberId = contact.slice("server:".length);
  return (
    threads.find(
      (thread) =>
        thread.kind === "direct" && thread.peer_member_id === memberId,
    ) ?? null
  );
}

function messageTarget(
  contact: ContactId,
): ServerConversationMessageTarget | null {
  if (contact.startsWith("server:cached:")) return null;
  if (contact === "server:public") return { kind: "public_room" };
  if (contact.startsWith("server:group:"))
    return { kind: "group", thread_id: contact.slice("server:group:".length) };
  if (contact.startsWith("server:")) {
    return { kind: "direct_member", member_id: contact.slice(7) };
  }
  return null;
}

export function mergeMessages(
  left: ReadonlyArray<ServerConversationMessage>,
  right: ReadonlyArray<ServerConversationMessage>,
  direction: "latest" | "earlier" = "latest",
) {
  const merged = [
    ...new Map(
      [...left, ...right].map((item) => [item.message_id, item]),
    ).values(),
  ].sort((a, b) => a.thread_sequence - b.thread_sequence);
  return { messages: direction === "earlier" ? merged.slice(0, 400) : merged.slice(-400), overflow: merged.length > 400 };
}

export type ServerMessageWindow = Readonly<{
  messages: ReadonlyArray<ServerConversationHistoryMessage>;
  olderCursor: number | null;
}>;

export function mergeServerMessageWindow(
  current: ServerMessageWindow,
  incoming: ReadonlyArray<ServerConversationHistoryMessage>,
  options: Readonly<{
    direction?: "latest" | "earlier";
    cursor?: number | null;
    browsingEarlier?: boolean;
    replace?: boolean;
  }> = {},
): ServerMessageWindow {
  const direction = options.direction ?? "latest";
  if (direction === "latest" && options.browsingEarlier && !options.replace) return current;
  const merged = mergeMessages(current.messages, incoming, direction);
  const head = merged.messages[0];
  const needsHeadCursor = direction === "latest" && (merged.overflow ||
    (current.messages.length === 0 && options.cursor === undefined && head !== undefined && head.thread_sequence > 1));
  return {
    messages: merged.messages,
    olderCursor: needsHeadCursor
      ? head?.thread_sequence ?? null
      : options.cursor === undefined ? current.olderCursor : options.cursor,
  };
}

function mergeThreads(
  current: ReadonlyArray<ServerConversationThreadSummary>,
  next: ServerConversationThreadSummary,
) {
  return [
    mergeThreadReadState(
      current.find((thread) => thread.thread_id === next.thread_id),
      next,
    ),
    ...current.filter((thread) => thread.thread_id !== next.thread_id),
  ].sort(
    (a, b) =>
      b.latest_workspace_event_sequence - a.latest_workspace_event_sequence ||
      a.thread_id.localeCompare(b.thread_id),
  );
}

export function mergeThreadReadState(
  previous: ServerConversationThreadSummary | undefined,
  next: ServerConversationThreadSummary,
): ServerConversationThreadSummary {
  if (previous === undefined) return next;
  const latest =
    previous.latest_thread_sequence > next.latest_thread_sequence
      ? previous
      : next;
  const lastRead = Math.max(
    previous.last_read_thread_sequence,
    next.last_read_thread_sequence,
  );
  return {
    ...next,
    latest_thread_sequence: latest.latest_thread_sequence,
    latest_workspace_event_sequence: latest.latest_workspace_event_sequence,
    last_message_preview: latest.last_message_preview,
    updated_at_unix_ms: Math.max(
      previous.updated_at_unix_ms,
      next.updated_at_unix_ms,
    ),
    last_read_thread_sequence: lastRead,
    unread_count: Math.max(0, latest.latest_thread_sequence - lastRead),
  };
}

export function conversationPresenceLabel(member: ServerConversationMember) {
  if (member.presence === null) return "暂无状态";
  return member.presence.status_text.trim() || "对话活跃";
}

const CONVERSATION_ACCESS_INVALIDATION_CODES = new Set([
  "server.membership_required",
  "server.policy_generation_changed",
  "remote.authentication_rejected",
  "remote.peer_identity_rejected",
  "remote.session_expired",
  "remote.capability_forbidden",
  "remote.capability_disabled",
  "remote.capability_adapter_unavailable",
]);

export function conversationAccessInvalidated(cause: unknown): boolean {
  const code =
    typeof cause === "string"
      ? cause
      : typeof cause === "object" &&
          cause !== null &&
          "code" in cause &&
          typeof cause.code === "string"
        ? cause.code
        : null;
  return code !== null && CONVERSATION_ACCESS_INVALIDATION_CODES.has(code);
}

export function filterConversationThreadsForMembers(
  threads: ReadonlyArray<ServerConversationThreadSummary>,
  members: ReadonlyArray<ServerConversationMember>,
): ReadonlyArray<ServerConversationThreadSummary> {
  const activeMemberIds = new Set(members.map((member) => member.member_id));
  return threads.filter(
    (thread) =>
      thread.kind === "public_room" ||
      thread.kind === "group" ||
      (thread.peer_member_id !== null &&
        activeMemberIds.has(thread.peer_member_id)),
  );
}

export function reconcileConversationContact(
  current: ContactId,
  members: ReadonlyArray<ServerConversationMember>,
  threads?: ReadonlyArray<ServerConversationThreadSummary>,
): ContactId {
  if (current.startsWith("server:group:"))
    return threads === undefined || threadForContact(threads, current) !== null
      ? current
      : "server:public";
  if (!current.startsWith("server:") || current === "server:public") {
    return current;
  }
  const memberId = current.slice("server:".length);
  return members.some(
    (member) => !member.is_self && member.member_id === memberId,
  )
    ? current
    : "server:public";
}

export function conversationDirectoryMembers(
  members: ReadonlyArray<ServerConversationMember>,
  localHost: boolean,
): ReadonlyArray<ServerConversationMember> {
  return localHost
    ? members.filter((member) => member.role_id !== "framework")
    : members;
}

export function filterConversationMembers(
  members: ReadonlyArray<ServerConversationMember>,
  query: string,
): ReadonlyArray<ServerConversationMember> {
  const normalized = query.trim().toLocaleLowerCase("zh-CN");
  return members.filter(
    (member) =>
      !member.is_self &&
      (normalized.length === 0 ||
        `${member.display_name} ${member.role_label}`
          .toLocaleLowerCase("zh-CN")
          .includes(normalized)),
  );
}

export function conversationComposeRequest(
  target: ServerConversationMessageTarget,
  bodyText: string,
  replyToMessageId: string | null,
) {
  return { target, bodyText, replyToMessageId } as const;
}

function isServerAssistantRole(roleId: string): boolean {
  return roleId === "framework" || roleId === "guest_framework";
}

function serverOutputSourceKey(message: ServerConversationHistoryMessage): string {
  return JSON.stringify([message.thread_id, message.author_role_id, message.author_member_id]);
}
