import {
  Bot,
  Check,
  ChevronDown,
  ChevronRight,
  CircleAlert,
  Download,
  FileAudio,
  File as FileIcon,
  FileImage,
  FileVideo,
  LoaderCircle,
  Mic,
  Plus,
  RefreshCw,
  Send,
  Square,
  X,
} from "lucide-react";
import {
  type DragEvent,
  type FormEvent,
  type KeyboardEvent,
  type ReactNode,
  useCallback,
  useEffect,
  useLayoutEffect,
  useMemo,
  useRef,
  useState,
} from "react";
import type { ActivityContextEnvelope } from "../../../../.tmp/yichen-contracts/index.js";
import { ConversationNativeAttachment } from "../ai/conversation-content.js";
import {
  type ConversationScrollAnchor,
  conversationScrollTarget,
} from "../ai/ai-conversation-scroll.js";
import {
  canAcceptAiAttachmentBatch,
  canAcceptAiAttachmentCount,
  menuKeyboardAction,
  opensMenuFromTrigger,
  pointInsideBounds,
} from "../ai/ai-floating-interaction.js";
import {
  AI_ATTACHMENT_MAX_COUNT,
  assistantQuestionVisible,
  type AiAttachmentMediaKind,
  type AiConversationAttachment,
  type AiConversationBlock,
  type AiConversationMessage,
  type AiConversationProgress,
  type AiConversationSubagent,
  type AiFloatingAction,
  type AiFloatingState,
} from "../ai/ai-floating-state.js";
import { effectAttributes } from "../design/effects.js";
import { ConversationStickerPicker } from "../modules/conversation/conversation-sticker-picker.js";
import { composeHumanConversationContent, conversationContentLegacyBody } from "../platform/conversation-content.js";
import {
  type ConversationVisibleObserver,
  type ConversationVisibleOwnership,
  projectVisibleAiConversation,
  useVisibleConversationObserver,
} from "../modules/conversation/visible-conversation.js";
import { listenForSystemFileDragEvents } from "../platform/system-file-picker-runtime.js";
import {
  VoiceRecorder,
  type VoiceRecordingPart,
} from "../speech/audio-capture.js";
import { ManualVoiceController, type ManualVoiceStatus } from "../speech/manual-voice-controller.js";
import { voiceOwnership } from "../speech/voice-ownership.js";
import { beichenRuntime } from "../platform/beichen-runtime.js";
import { voiceStatusText } from "../speech/voice-status-text.js";
import "../modules/conversation/conversation-surface.css";

export type AiAttachmentPickerKind = AiAttachmentMediaKind;

type AttachmentContextMenu = Readonly<{
  attachment: AiConversationAttachment;
  x: number;
  y: number;
}>;

const attachmentChoices: ReadonlyArray<
  Readonly<{
    kind: AiAttachmentPickerKind;
    label: string;
    icon: typeof FileIcon;
  }>
> = [
  { kind: "file", label: "文件", icon: FileIcon },
  { kind: "image", label: "图片", icon: FileImage },
  { kind: "audio", label: "音频", icon: FileAudio },
  { kind: "video", label: "视频", icon: FileVideo },
];

export type AiConversationSurfaceProps = Readonly<{
  active?: boolean;
  onRegisterVisibleConversation?:
    | ((historyScope: string) => () => void)
    | undefined;
  onVisibleMessages?: ConversationVisibleObserver | undefined;
  visibleConversationContext?:
    | Readonly<{
        workspaceId: string;
        ownership: ConversationVisibleOwnership | undefined;
      }>
    | undefined;
  repairMode?: boolean;
  richMediaEnabled?: boolean;
  automaticVoiceEnabled?: boolean;
  state: AiFloatingState;
  activityContext: ActivityContextEnvelope;
  dispatch: (action: AiFloatingAction) => void;
  onSend: (
    text: string,
    attachments: ReadonlyArray<AiConversationAttachment>,
    activityContext: ActivityContextEnvelope,
    includeCurrentPageInfo: boolean,
    preserveComposer?: boolean,
  ) => Promise<void | boolean>;
  onVoiceCaptured: (
    wav: Uint8Array,
    durationMs: number,
    activityContext: ActivityContextEnvelope,
    includeCurrentPageInfo: boolean,
    parts?: ReadonlyArray<VoiceRecordingPart>,
  ) => Promise<void>;
  onRespondInteraction: (
    decision: "accepted" | "rejected" | "cancelled",
    activityContext: ActivityContextEnvelope,
    includeCurrentPageInfo: boolean,
  ) => Promise<void>;
  onLoadOlderMessages: () => Promise<void>;
  onRefreshAppearance: () => Promise<void> | void;
  onCancel: (requestId: string) => Promise<void>;
  onPickAttachments: (kind: AiAttachmentPickerKind) => Promise<void>;
  onDropPaths: (paths: ReadonlyArray<string>) => Promise<void>;
  onRemoveAttachment: (attachment: AiConversationAttachment) => Promise<void>;
  onSaveAttachment: (attachment: AiConversationAttachment) => Promise<void>;
}>;

export type AiConversationBindings = Omit<
  AiConversationSurfaceProps,
  "active" | "activityContext"
> & Readonly<{
  activityStore?: import("../platform/beichen-activity-store.js").BeichenActivityStore | undefined;
  onSendPlanningAnalysis?: (text: string, activityContext: ActivityContextEnvelope) => Promise<boolean>;
}>;

export function AiConversationSurface(props: AiConversationSurfaceProps) {
  return <AiConversationLayer {...props} />;
}

function AiConversationLayer({
  active = true,
  repairMode = false,
  richMediaEnabled = true,
  automaticVoiceEnabled = false,
  state,
  activityContext,
  dispatch,
  onSend,
  onVoiceCaptured,
  onRespondInteraction,
  onLoadOlderMessages,
  onCancel,
  onPickAttachments,
  onDropPaths,
  onRemoveAttachment,
  onSaveAttachment,
  onVisibleMessages,
  visibleConversationContext,
  onRegisterVisibleConversation,
}: AiConversationSurfaceProps) {
  const panelRef = useRef<HTMLElement>(null);
  const dropPathsRef = useRef(onDropPaths);
  const nativeDragItemCount = useRef(0);
  const attachmentMenuRef = useRef<HTMLDivElement>(null);
  const attachmentMenuTriggerRef = useRef<HTMLButtonElement>(null);
  const attachmentMenuInitialIndex = useRef(0);
  const contextMenuRef = useRef<HTMLDivElement>(null);
  const contextMenuTriggerRef = useRef<HTMLElement | null>(null);
  const [attachmentMenuOpen, setAttachmentMenuOpen] = useState(false);
  const [contextMenu, setContextMenu] = useState<AttachmentContextMenu | null>(
    null,
  );
  const [manualVoiceStatus, setManualVoiceStatus] = useState<ManualVoiceStatus>({ phase: "idle", durationMs: 0, code: null });
  const recordingVoice = manualVoiceStatus.phase === "recording" || manualVoiceStatus.phase === "starting";
  const voiceSubmitting = manualVoiceStatus.phase === "sending";
  const voiceError = manualVoiceStatus.code === null ? null : voiceStatusText(manualVoiceStatus.code);
  const manualVoice = useRef<ManualVoiceController | null>(null);
  const voiceCallbackRef = useRef(onVoiceCaptured);
  const activityContextRef = useRef(activityContext);
  const currentPageInfoEnabledRef = useRef(state.currentPageInfoEnabled);
  const voicePlaybackCooldownTimer = useRef<ReturnType<
    typeof setTimeout
  > | null>(null);
  const [playingVoiceAudioIds, setPlayingVoiceAudioIds] = useState<
    ReadonlySet<string>
  >(new Set());
  const [voicePlaybackCooling, setVoicePlaybackCooling] = useState(false);
  const [interactionClockMs, setInteractionClockMs] = useState(() =>
    Date.now(),
  );
  const conversationScrollRef = useRef<HTMLDivElement>(null);
  const conversationContentRef = useRef<HTMLDivElement>(null);
  const conversationAtBottom = useRef(true);
  const conversationContextRef = useRef<string | null>(null);
  const prependAnchorRef = useRef<
    | (ConversationScrollAnchor &
        Readonly<{
          element: HTMLElement | null;
          elementTop: number | null;
        }>)
    | null
  >(null);
  const visible = active;
  useEffect(() => {
    if (
      !active ||
      state.conversationView !== "conversation" ||
      state.historyScope === null
    )
      return;
    return onRegisterVisibleConversation?.(state.historyScope);
  }, [
    active,
    state.conversationView,
    state.historyScope,
    onRegisterVisibleConversation,
  ]);
  const visibleConversation = useMemo(
    () =>
      onVisibleMessages === undefined ||
      visibleConversationContext === undefined
        ? undefined
        : projectVisibleAiConversation({
            active,
            workspaceId: visibleConversationContext.workspaceId,
            ownership: visibleConversationContext.ownership,
            state: {
              historyScope: state.historyScope,
              activeSessionId: state.activeSessionId,
              conversationView: state.conversationView,
              messages: state.messages,
              activeRequestId: state.activeRequestId,
              pendingRequestIds: state.pendingRequestIds,
              assistantName: state.assistantName,
            },
          }),
    [
      active,
      onVisibleMessages,
      visibleConversationContext,
      state.historyScope,
      state.activeSessionId,
      state.conversationView,
      state.messages,
      state.activeRequestId,
      state.pendingRequestIds,
      state.assistantName,
    ],
  );
  useVisibleConversationObserver(onVisibleMessages, visibleConversation);
  const interactionExpiryUnixMs =
    state.pendingInteraction?.expiresAtUnixMs ?? null;
  const requestInteractionExpiryUnixMs = state.requestInteractions.reduce<
    number | null
  >((earliest, item) => {
    const expiry = item.interaction.expiresAtUnixMs;
    return item.expired || expiry === null
      ? earliest
      : earliest === null
        ? expiry
        : Math.min(earliest, expiry);
  }, interactionExpiryUnixMs);
  useEffect(() => {
    if (!visible) return;
    const advanceClock = () => {
      const now = Date.now();
      setInteractionClockMs(now);
      dispatch({ type: "ai.interaction_clock_changed", nowUnixMs: now });
    };
    advanceClock();
    if (requestInteractionExpiryUnixMs === null) return;
    const delay = Math.min(
      Math.max(requestInteractionExpiryUnixMs - Date.now() + 25, 0),
      2_147_000_000,
    );
    const timer = setTimeout(advanceClock, delay);
    return () => clearTimeout(timer);
  }, [dispatch, requestInteractionExpiryUnixMs, visible]);
  const interactionExpired =
    interactionExpiryUnixMs !== null &&
    interactionExpiryUnixMs <= interactionClockMs;
  const pendingQuestionVisible = state.pendingInteraction !== null && state.requestInteractions.some(item =>
    item.interaction.runId === state.pendingInteraction?.runId && item.interaction.interactionId === state.pendingInteraction?.interactionId
      && assistantQuestionVisible(state.messages, item.requestId, item.interaction));
  const canAcceptAttachments =
    richMediaEnabled &&
    state.interactionResponseRequestId === null &&
    !interactionExpired &&
    state.pendingInteraction?.kind !== "confirmation" &&
    canAcceptAiAttachmentBatch(state, 1);
  const voicePlaybackBlocked =
    playingVoiceAudioIds.size > 0 ||
    voicePlaybackCooling;
  const cancellableRequestId =
    state.activeRequestId ?? state.pendingRequestIds[0] ?? null;

  const activitySurfaceId = activityContext.projection.surface.surface_id;
  const conversationContext = [
    state.activeSessionId ?? "new",
    activitySurfaceId,
  ].join(":");

  const syncConversationScroll = useCallback(() => {
    const viewport = conversationScrollRef.current;
    if (viewport === null || !visible) {
      return;
    }
    const anchor = prependAnchorRef.current;
    const target = conversationScrollTarget({
      scrollTop: viewport.scrollTop,
      scrollHeight: viewport.scrollHeight,
      messageCount: state.messages.length,
      firstMessageId: state.messages[0]?.id ?? null,
      contextChanged: conversationContextRef.current !== conversationContext,
      followingBottom: conversationAtBottom.current,
      historyLoading: state.historyLoading,
      anchor,
      ...(anchor?.element?.isConnected && anchor.elementTop !== null
        ? {
            anchorOffsetDelta:
              anchor.element.getBoundingClientRect().top -
              viewport.getBoundingClientRect().top -
              anchor.elementTop,
          }
        : {}),
    });
    if (target.scrollTop !== null) viewport.scrollTop = target.scrollTop;
    conversationAtBottom.current = target.followingBottom;
    if (target.clearAnchor) prependAnchorRef.current = null;
    conversationContextRef.current = conversationContext;
  }, [conversationContext, state.historyLoading, state.messages, visible]);
  useLayoutEffect(syncConversationScroll, [syncConversationScroll]);
  const scrollSyncRef = useRef(syncConversationScroll);
  scrollSyncRef.current = syncConversationScroll;
  useEffect(() => {
    const viewport = conversationScrollRef.current;
    const content = conversationContentRef.current;
    if (
      !visible ||
      viewport === null ||
      content === null ||
      typeof ResizeObserver === "undefined"
    )
      return;
    const observer = new ResizeObserver(() => scrollSyncRef.current());
    observer.observe(viewport);
    observer.observe(content);
    return () => observer.disconnect();
  }, [visible]);

  const beginVoiceAudioPlayback = useCallback((attachmentId: string) => {
    if (voicePlaybackCooldownTimer.current !== null) {
      clearTimeout(voicePlaybackCooldownTimer.current);
      voicePlaybackCooldownTimer.current = null;
    }
    setVoicePlaybackCooling(false);
    setPlayingVoiceAudioIds((current) => {
      if (current.has(attachmentId)) return current;
      const next = new Set(current);
      next.add(attachmentId);
      return next;
    });
  }, []);

  const completeVoiceAudioPlayback = useCallback(
    (attachmentId: string) => {
      setPlayingVoiceAudioIds((current) => {
        if (!current.has(attachmentId)) return current;
        const next = new Set(current);
        next.delete(attachmentId);
        return next;
      });
      setVoicePlaybackCooling(true);
      if (voicePlaybackCooldownTimer.current !== null) {
        clearTimeout(voicePlaybackCooldownTimer.current);
      }
      voicePlaybackCooldownTimer.current = setTimeout(() => {
        voicePlaybackCooldownTimer.current = null;
        setVoicePlaybackCooling(false);
      }, 650);
    },
    [],
  );

  useEffect(() => {
    voiceCallbackRef.current = onVoiceCaptured;
    activityContextRef.current = activityContext;
    currentPageInfoEnabledRef.current = state.currentPageInfoEnabled;
  }, [activityContext, onVoiceCaptured, state.currentPageInfoEnabled]);

  useEffect(() => {
    const controller = new ManualVoiceController({
      ownership: voiceOwnership,
      ready: async () => {
        const status = await beichenRuntime.llmRoleStatus();
        return status.roles.stt.enabled && status.roles.stt.availability === "ready";
      },
      recorder: (onProgress, onLimit) => new VoiceRecorder({ onProgress, onLimit }),
      send: (recording) => voiceCallbackRef.current(recording.wav, recording.durationMs,
        activityContextRef.current, currentPageInfoEnabledRef.current, recording.parts),
      status: setManualVoiceStatus,
    });
    manualVoice.current = controller;
    return () => { if (manualVoice.current === controller) manualVoice.current = null; void controller.cancel(); };
  }, []);
  useEffect(() => { if (!active || !richMediaEnabled) void manualVoice.current?.cancel(); }, [active, richMediaEnabled]);

  useEffect(() => {
    if (
      automaticVoiceEnabled ||
      state.pendingAutoPlayAudioAttachmentIds.length === 0
    ) {
      return;
    }
    dispatch({ type: "ai.audio_autoplay_cleared" });
  }, [dispatch, automaticVoiceEnabled, state.pendingAutoPlayAudioAttachmentIds]);

  useEffect(
    () => () => {
      if (voicePlaybackCooldownTimer.current !== null) {
        clearTimeout(voicePlaybackCooldownTimer.current);
        voicePlaybackCooldownTimer.current = null;
      }
    },
    [],
  );

  useEffect(() => {
    dropPathsRef.current = onDropPaths;
  }, [onDropPaths]);

  useEffect(() => {
    if (richMediaEnabled) return;
    setAttachmentMenuOpen(false);
    setContextMenu(null);
    dispatch({ type: "ai.drop_active_changed", active: false });
  }, [dispatch, richMediaEnabled]);

  useEffect(() => {
    if (!visible) return;
    let alive = true;
    let unlisten: (() => void) | undefined;
    void listenForSystemFileDragEvents((event) => {
      if (!alive) return;
      if (event.type === "leave" || event.position === null) {
        nativeDragItemCount.current = 0;
        dispatch({ type: "ai.drop_active_changed", active: false });
        return;
      }
      if (event.type === "enter") {
        nativeDragItemCount.current = event.paths.length;
      }
      const incomingCount =
        event.type === "drop"
          ? event.paths.length
          : nativeDragItemCount.current;
      const inside =
        richMediaEnabled &&
        canAcceptAiAttachmentCount(
          state.activeRequestId,
          state.stagingAttachments,
          state.pendingAttachments.length,
          incomingCount,
        ) &&
        pointInsidePanel(panelRef.current, event.position.x, event.position.y);
      dispatch({
        type: "ai.drop_active_changed",
        active: event.type === "drop" ? false : inside,
      });
      if (event.type === "drop" && inside && event.paths.length > 0) {
        void dropPathsRef.current(event.paths);
      }
      if (event.type === "drop") nativeDragItemCount.current = 0;
    })
      .then((stop) => {
        if (alive) unlisten = stop;
        else stop();
      })
      .catch(() => {
        // Browser-only development has no native drag channel.
      });
    return () => {
      alive = false;
      unlisten?.();
      dispatch({ type: "ai.drop_active_changed", active: false });
    };
  }, [
    dispatch,
    richMediaEnabled,
    state.activeRequestId,
    state.pendingAttachments.length,
    state.stagingAttachments,
    visible,
  ]);

  useEffect(() => {
    if (!attachmentMenuOpen) return;
    const items = attachmentMenuRef.current?.querySelectorAll("button");
    if (items === undefined || items.length === 0) return;
    const requested = attachmentMenuInitialIndex.current;
    items[requested < 0 ? items.length - 1 : requested]?.focus();
  }, [attachmentMenuOpen]);

  useEffect(() => {
    if (contextMenu === null) return;
    contextMenuRef.current?.querySelector("button")?.focus();
  }, [contextMenu]);

  useEffect(() => {
    if (!attachmentMenuOpen && contextMenu === null) return;
    const closeMenus = () => {
      setAttachmentMenuOpen(false);
      setContextMenu(null);
    };
    document.addEventListener("pointerdown", closeMenus);
    window.addEventListener("blur", closeMenus);
    return () => {
      document.removeEventListener("pointerdown", closeMenus);
      window.removeEventListener("blur", closeMenus);
    };
  }, [attachmentMenuOpen, contextMenu]);

  function closeAttachmentMenu(restoreFocus: boolean) {
    setAttachmentMenuOpen(false);
    if (restoreFocus) attachmentMenuTriggerRef.current?.focus();
  }

  function closeContextMenu(restoreFocus: boolean) {
    setContextMenu(null);
    if (restoreFocus) contextMenuTriggerRef.current?.focus();
  }

  function handleMenuKeyDown(
    event: KeyboardEvent<HTMLElement>,
    menu: HTMLElement | null,
    close: () => void,
  ) {
    const items = Array.from(
      menu?.querySelectorAll<HTMLButtonElement>('[role="menuitem"]') ?? [],
    );
    const active = document.activeElement;
    const currentIndex =
      active instanceof HTMLButtonElement ? items.indexOf(active) : -1;
    const action = menuKeyboardAction(event.key, currentIndex, items.length);
    if (action === null) return;
    event.preventDefault();
    if (action.type === "close") close();
    else items[action.index]?.focus();
  }

  function submit(event: FormEvent<HTMLFormElement>) {
    event.preventDefault();
    const text = state.draft.trim();
    if (
      (text.length === 0 && state.pendingAttachments.length === 0) ||
      (!richMediaEnabled && state.pendingAttachments.length > 0) ||
      interactionExpired ||
      state.stagingAttachments
    ) {
      return;
    }
    void onSend(
      text,
      richMediaEnabled ? state.pendingAttachments : [],
      activityContext,
      state.currentPageInfoEnabled,
    );
  }

  function submitOnEnter(event: KeyboardEvent<HTMLTextAreaElement>) {
    if (
      event.key === "Enter" &&
      !event.shiftKey &&
      !event.nativeEvent.isComposing
    ) {
      event.preventDefault();
      event.currentTarget.form?.requestSubmit();
    }
  }

  function dragOverPanel(event: DragEvent<HTMLElement>) {
    if (!event.dataTransfer.types.includes("Files")) return;
    event.preventDefault();
    const canAcceptDrop =
      richMediaEnabled &&
      canAcceptAiAttachmentBatch(state, draggedFileCount(event.dataTransfer));
    event.dataTransfer.dropEffect = canAcceptDrop ? "copy" : "none";
    dispatch({
      type: "ai.drop_active_changed",
      active: canAcceptDrop,
    });
  }

  function dropOnPanel(event: DragEvent<HTMLElement>) {
    if (!event.dataTransfer.types.includes("Files")) return;
    event.preventDefault();
    dispatch({ type: "ai.drop_active_changed", active: false });
    if ("__TAURI_INTERNALS__" in window) return;
    const paths = Array.from(event.dataTransfer.files).flatMap((file) => {
      const path = (file as File & { path?: string }).path;
      return typeof path === "string" && path.length > 0 ? [path] : [];
    });
    if (richMediaEnabled && canAcceptAiAttachmentBatch(state, paths.length)) {
      void onDropPaths(paths);
    }
  }

  function openAttachmentContextMenu(
    event: React.MouseEvent<HTMLElement>,
    attachment: AiConversationAttachment,
  ) {
    event.preventDefault();
    const bounds = panelRef.current?.getBoundingClientRect();
    if (bounds === undefined) return;
    contextMenuTriggerRef.current = event.currentTarget;
    setAttachmentMenuOpen(false);
    setContextMenu({
      attachment,
      x: Math.max(8, Math.min(event.clientX - bounds.left, bounds.width - 160)),
      y: Math.max(42, Math.min(event.clientY - bounds.top, bounds.height - 52)),
    });
  }

  const maySend =
    !state.stagingAttachments &&
    state.interactionResponseRequestId === null &&
    !interactionExpired &&
    state.pendingInteraction?.kind !== "confirmation" &&
    (richMediaEnabled
      ? state.draft.trim().length > 0 || state.pendingAttachments.length > 0
      : state.draft.trim().length > 0 && state.pendingAttachments.length === 0);
  const mayAttach = canAcceptAttachments;

  return (
    <div
      className="ai-conversation-surface-host"
      data-open={visible}
      data-presentation="embedded"
    >
      {visible ? (
        <aside
          ref={panelRef}
          className="ai-conversation-surface-panel"
          aria-label="北辰对话"
          data-activity-kind={activityContext.projection.surface.kind}
          data-activity-id={activityContext.projection.surface.surface_id}
          data-authorized-object-count={
            activityContext.authorized_objects.length
          }
          data-drop-active={state.dropActive}
          onDragEnter={dragOverPanel}
          onDragOver={dragOverPanel}
          onDragLeave={(event) => {
            if (
              event.relatedTarget instanceof Node &&
              event.currentTarget.contains(event.relatedTarget)
            ) {
              return;
            }
            dispatch({ type: "ai.drop_active_changed", active: false });
          }}
          onDrop={dropOnPanel}
        >
          <div
            className="ai-conversation"
            aria-live="polite"
            ref={conversationScrollRef}
            onScroll={(event) => {
              const viewport = event.currentTarget;
              conversationAtBottom.current =
                viewport.scrollHeight -
                  viewport.scrollTop -
                  viewport.clientHeight <
                48;
              const anchor = prependAnchorRef.current;
              if (anchor !== null) {
                prependAnchorRef.current = {
                  ...anchor,
                  scrollTop: viewport.scrollTop,
                  elementTop: anchor.element?.isConnected
                    ? anchor.element.getBoundingClientRect().top -
                      viewport.getBoundingClientRect().top
                    : null,
                };
              }
            }}
          >
            <div ref={conversationContentRef}>
              {state.messages.length === 0 && !state.historyLoading ? (
                <div className="ai-conversation-empty">
                  <Bot size={26} strokeWidth={1.5} aria-hidden="true" />
                  <p>{state.assistantName}</p>
                  <small>直接开始对话</small>
                </div>
              ) : (
                <div className="ai-message-list">
                  {state.messagesCursor === null ? null : (
                    <button
                      type="button"
                      className="ai-history-load"
                      disabled={state.historyLoading}
                      onClick={() => {
                        const viewport = conversationScrollRef.current;
                        if (viewport !== null) {
                          const element =
                            viewport.querySelector<HTMLElement>(
                              "[data-message-id]",
                            );
                          prependAnchorRef.current = {
                            firstMessageId: state.messages[0]?.id ?? null,
                            messageCount: state.messages.length,
                            scrollHeight: viewport.scrollHeight,
                            scrollTop: viewport.scrollTop,
                            element,
                            elementTop:
                              element === null
                                ? null
                                : element.getBoundingClientRect().top -
                                  viewport.getBoundingClientRect().top,
                          };
                          conversationAtBottom.current = false;
                        }
                        void onLoadOlderMessages();
                      }}
                      {...effectAttributes("press_feedback")}
                    >
                      {state.historyLoading ? "加载中" : "加载更早的 30 条"}
                    </button>
                  )}
                  {state.messages.map((message, messageIndex) => (
                    <div
                      key={message.id}
                      className="ai-message"
                      data-role={message.role}
                      data-message-id={message.id}
                      data-request-id={message.requestId}
                    >
                      <strong>
                        {message.role === "user" ? (
                          "我"
                        ) : message.role === "system" ? (
                          "系统"
                        ) : (
                          <>
                            {state.assistantAvatar === null ? null : (
                              <img
                                className="ai-message-avatar"
                                src={state.assistantAvatar}
                                alt=""
                              />
                            )}
                            {state.assistantName}
                          </>
                        )}
                      </strong>
                      <MessageBlocks
                        blocks={message.blocks}
                        role={message.role}
                        cotEnabled={state.cotEnabled}
                        renderAttachment={(attachment) => (
                          <AttachmentList
                            attachments={[attachment]}
                            interactive={message.role === "assistant"}
                            onAudioPlaybackStart={beginVoiceAudioPlayback}
                            onAudioPlaybackComplete={completeVoiceAudioPlayback}
                            onContextMenu={openAttachmentContextMenu}
                            onSaveAttachment={onSaveAttachment}
                          />
                        )}
                      />
                      {message.errorCode == null ? null : (
                        <p className="ai-conversation-error" role="alert">
                          {conversationErrorText(message.errorCode)}
                        </p>
                      )}
                      {message.role !== "assistant" ||
                      state.messages
                        .slice(messageIndex + 1)
                        .some(
                          (item) =>
                            item.role === "assistant" &&
                            item.requestId === message.requestId,
                        )
                        ? null
                        : state.requestInteractions
                            .filter(
                              (item) =>
                                item.requestId === message.requestId &&
                                item.interaction !== state.pendingInteraction,
                            )
                            .map((item) => (
                              <div
                                className="ai-conversation-status"
                                key={item.interaction.interactionId}
                              >
                                <strong>
                                  {item.expired
                                    ? "交互已过期"
                                    : item.interaction.kind === "confirmation"
                                      ? "等待确认"
                                      : "等待输入"}
                                </strong>
                                {assistantQuestionVisible(state.messages, item.requestId, item.interaction) ? null : <p>{item.interaction.prompt}</p>}
                              </div>
                            ))}
                      <AttachmentList
                        attachments={message.attachments.filter((attachment) =>
                          !message.blocks.some((block) =>
                            block.kind === "attachment" &&
                            block.attachment.attachmentId === attachment.attachmentId,
                          ),
                        )}
                        interactive={message.role === "assistant"}
                        onAudioPlaybackStart={beginVoiceAudioPlayback}
                        onAudioPlaybackComplete={completeVoiceAudioPlayback}
                        onContextMenu={openAttachmentContextMenu}
                        onSaveAttachment={onSaveAttachment}
                      />
                    </div>
                  ))}
                </div>
              )}
              {state.historyLoading && state.messages.length === 0 ? (
                <p className="ai-conversation-status">正在加载对话</p>
              ) : null}
              {state.cotEnabled && state.cotTruncated ? (
                <small className="ai-cot-truncation" role="status">
                  CoT 调试记录已截断
                </small>
              ) : null}
              {state.statusText === null ? null : (
                <p className="ai-conversation-status">{state.statusText}</p>
              )}
              {state.errorCode === null ||
              (state.errorRequestId !== null &&
                state.messages.some(
                  (message) =>
                    message.requestId === state.errorRequestId &&
                    message.errorCode === state.errorCode,
                )) ? null : (
                <p className="ai-conversation-error" role="alert">
                  {conversationErrorText(state.errorCode)}
                </p>
              )}
              {voiceError === null ? null : (
                <p className="ai-conversation-error" role="alert">
                  {voiceError}
                </p>
              )}
              {recordingVoice ? <p className="ai-conversation-error" role="status" aria-live="polite">
                {manualVoiceStatus.phase === "starting" ? "正在准备麦克风" : `正在录音 ${Math.floor(manualVoiceStatus.durationMs / 60_000)}:${String(Math.floor(manualVoiceStatus.durationMs / 1000) % 60).padStart(2, "0")}，上限 16:00`}
              </p> : null}
              {manualVoiceStatus.phase === "retained" ? <p className="ai-conversation-error" role="status">录音已保留，等待重试发送。</p> : null}
            </div>
          </div>
          {state.pendingInteraction === null ? null : (
            <section
              className="ai-interaction-request"
              aria-label={
                state.pendingInteraction.kind === "confirmation"
                  ? "等待确认"
                  : "等待输入"
              }
            >
              {pendingQuestionVisible || state.pendingInteraction.subject === null ? null : (
                <strong>{state.pendingInteraction.subject}</strong>
              )}
              {pendingQuestionVisible ? null : <p>{state.pendingInteraction.prompt}</p>}
              {interactionExpired ? (
                <p className="ai-conversation-error" role="alert">
                  当前交互已过期，等待任务状态刷新。
                </p>
              ) : null}
              <div className="ai-interaction-actions">
                {state.pendingInteraction.kind === "confirmation" ? (
                  <>
                    <button
                      type="button"
                      title="确认执行"
                      disabled={
                        state.activeRequestId !== null ||
                        state.interactionResponseRequestId !== null ||
                        interactionExpired
                      }
                      onClick={() =>
                        void onRespondInteraction(
                          "accepted",
                          activityContext,
                          state.currentPageInfoEnabled,
                        )
                      }
                      {...effectAttributes("press_feedback")}
                    >
                      <Check size={15} aria-hidden="true" />
                      <span>确认</span>
                    </button>
                    <button
                      type="button"
                      title="拒绝本次操作"
                      disabled={
                        state.activeRequestId !== null ||
                        state.interactionResponseRequestId !== null ||
                        interactionExpired
                      }
                      onClick={() =>
                        void onRespondInteraction(
                          "rejected",
                          activityContext,
                          state.currentPageInfoEnabled,
                        )
                      }
                      {...effectAttributes("press_feedback")}
                    >
                      <X size={15} aria-hidden="true" />
                      <span>拒绝</span>
                    </button>
                  </>
                ) : null}
                <button
                  type="button"
                  title="取消当前任务"
                  disabled={
                    state.activeRequestId !== null ||
                    state.interactionResponseRequestId !== null ||
                    interactionExpired
                  }
                  onClick={() =>
                    void onRespondInteraction(
                      "cancelled",
                      activityContext,
                      state.currentPageInfoEnabled,
                    )
                  }
                  {...effectAttributes("press_feedback")}
                >
                  <Square size={14} aria-hidden="true" />
                  <span>取消任务</span>
                </button>
              </div>
            </section>
          )}
          <form className="conversation-module__composer ai-composer" onSubmit={submit}>
            {state.pendingAttachments.length === 0 ? null : (
              <div className="conversation-module__composer-drafts">
                <ul className="ai-pending-attachments" aria-label="待发送附件">
                  {state.pendingAttachments.map((attachment) => (
                    <li
                      className="ai-pending-attachment"
                      key={attachment.attachmentId}
                    >
                      <AttachmentIcon kind={attachment.mediaKind} size={16} />
                      <span title={attachment.displayName}>
                        {attachment.displayName}
                      </span>
                      <button
                        type="button"
                        aria-label={`移除 ${attachment.displayName}`}
                        title="移除"
                        disabled={state.activeRequestId !== null}
                        onClick={() => void onRemoveAttachment(attachment)}
                        {...effectAttributes("press_feedback")}
                      >
                        <X size={13} aria-hidden="true" />
                      </button>
                    </li>
                  ))}
                </ul>
              </div>
            )}
            <div className="conversation-module__composer-toolbar" role="toolbar" aria-label="消息工具">
              <div
                className="ai-attachment-picker"
                onPointerDown={(event) => event.stopPropagation()}
              >
                <button
                  ref={attachmentMenuTriggerRef}
                  type="button"
                  className="conversation-module__composer-button"
                  aria-label="添加附件"
                  title={
                    repairMode
                      ? "安全修复模式仅支持文字"
                      : richMediaEnabled
                        ? "添加附件"
                        : "北辰富媒体能力尚未就绪"
                  }
                  aria-haspopup="menu"
                  aria-expanded={attachmentMenuOpen}
                  disabled={!mayAttach}
                  onClick={() => {
                    attachmentMenuInitialIndex.current = 0;
                    setAttachmentMenuOpen((open) => !open);
                  }}
                  onKeyDown={(event) => {
                    if (!opensMenuFromTrigger(event.key)) return;
                    event.preventDefault();
                    attachmentMenuInitialIndex.current =
                      event.key === "ArrowUp" ? -1 : 0;
                    setAttachmentMenuOpen(true);
                  }}
                  {...effectAttributes("press_feedback")}
                >
                  {state.stagingAttachments ? (
                    <LoaderCircle
                      className="ai-attachment-spinner"
                      size={17}
                      aria-hidden="true"
                    />
                  ) : (
                    <Plus size={18} aria-hidden="true" />
                  )}
                </button>
                <ConversationStickerPicker
                  triggerClassName="conversation-module__composer-button"
                  scopeKey={JSON.stringify([state.historyScope, state.activeSessionId])}
                  disabled={!richMediaEnabled || state.stagingAttachments || interactionExpired ||
                    state.interactionResponseRequestId !== null || state.pendingInteraction?.kind === "confirmation" ||
                    recordingVoice || voiceSubmitting}
                  onSelect={({ attachment, contentAttachment }) => onSend(
                    conversationContentLegacyBody(composeHumanConversationContent("", [contentAttachment])),
                    [attachment], activityContext, state.currentPageInfoEnabled, true,
                  )}
                />
                {attachmentMenuOpen ? (
                  <div
                    ref={attachmentMenuRef}
                    className="ai-attachment-menu"
                    role="menu"
                    onKeyDown={(event) =>
                      handleMenuKeyDown(event, attachmentMenuRef.current, () =>
                        closeAttachmentMenu(true),
                      )
                    }
                  >
                    {attachmentChoices.map((choice) => {
                      const ChoiceIcon = choice.icon;
                      return (
                        <button
                          key={choice.kind}
                          type="button"
                          role="menuitem"
                          onClick={() => {
                            closeAttachmentMenu(false);
                            void onPickAttachments(choice.kind);
                          }}
                          {...effectAttributes("press_feedback")}
                        >
                          <ChoiceIcon size={16} aria-hidden="true" />
                          <span>{choice.label}</span>
                        </button>
                      );
                    })}
                  </div>
                ) : null}
              </div>
              <button
                type="button"
                className="conversation-module__composer-button ai-voice-button"
                aria-label={
                  voiceSubmitting
                    ? "正在发送语音"
                    : recordingVoice
                      ? "停止录音并发送"
                      : manualVoiceStatus.phase === "retained" ? "重试发送已录语音" : "开始录音"
                }
                title={
                  repairMode
                    ? "安全修复模式仅支持文字"
                    : !richMediaEnabled
                      ? "北辰语音能力尚未就绪"
                      : recordingVoice ? "停止录音并发送" : manualVoiceStatus.phase === "retained" ? "重试发送已录语音" : "开始录音"
                }
                data-recording={recordingVoice}
                disabled={
                  interactionExpired ||
                  state.pendingInteraction?.kind === "confirmation" ||
                  state.stagingAttachments ||
                  voiceSubmitting ||
                  voicePlaybackBlocked ||
                  !richMediaEnabled
                }
                onClick={() => void manualVoice.current?.toggle()}
                onContextMenu={(event) => event.preventDefault()}
                {...effectAttributes("press_feedback")}
              >
                {voiceSubmitting ? (
                  <LoaderCircle
                    className="ai-attachment-spinner"
                    size={16}
                    aria-hidden="true"
                  />
                ) : recordingVoice ? <Square size={16} aria-hidden="true" /> : manualVoiceStatus.phase === "retained" ? <RefreshCw size={16} aria-hidden="true" /> : (
                  <Mic size={16} aria-hidden="true" />
                )}
              </button>
              {manualVoiceStatus.phase === "retained" ? <button type="button" className="conversation-module__composer-button"
                aria-label="丢弃已录语音" title="丢弃已录语音" onClick={() => void manualVoice.current?.cancel()}>
                <X size={16} aria-hidden="true" />
              </button> : null}
            </div>
            <div className="conversation-module__composer-input">
              <textarea
                aria-label="对话输入"
                placeholder={
                  repairMode
                    ? "输入文字以获取安全修复指导"
                    : interactionExpired
                      ? "当前交互已过期"
                      : state.pendingInteraction?.kind === "input"
                        ? state.pendingInteraction.prompt
                        : state.pendingInteraction?.kind === "confirmation"
                          ? "请先确认或拒绝当前操作"
                          : state.pendingAttachments.length > 0
                            ? "可补充说明，或直接发送附件"
                            : "发消息给北辰"
                }
                value={state.draft}
                disabled={
                  interactionExpired ||
                  state.pendingInteraction?.kind === "confirmation"
                }
                onChange={(event) =>
                  dispatch({
                    type: "ai.draft_changed",
                    value: event.target.value,
                  })
                }
                onKeyDown={submitOnEnter}
              />
            </div>
            <div className="conversation-module__composer-footer">
              <label
                className="conversation-module__composer-meta ai-current-page-toggle"
                title="关闭时不会传递当前页面的内容或对象授权"
              >
                <input
                  type="checkbox"
                  checked={state.currentPageInfoEnabled}
                  onChange={(event) =>
                    dispatch({
                      type: "ai.current_page_info_changed",
                      enabled: event.target.checked,
                    })
                  }
                />
                <span>传递当前页信息</span>
              </label>
              <div className="conversation-module__composer-actions">
                {cancellableRequestId !== null ? (
                  <button
                    type="button"
                    className="conversation-module__composer-button conversation-module__send"
                    aria-label="停止生成"
                    title="停止生成"
                    onClick={() => void onCancel(cancellableRequestId)}
                    {...effectAttributes("press_feedback")}
                  >
                    <Square size={15} aria-hidden="true" />
                  </button>
                ) : null}
                <button
                  type="submit"
                  className="conversation-module__composer-button conversation-module__send"
                  aria-label="发送消息"
                  title="发送"
                  disabled={!maySend}
                  {...effectAttributes("press_feedback")}
                >
                  <Send size={16} aria-hidden="true" />
                </button>
              </div>
            </div>
          </form>
          {state.dropActive ? (
            <div className="ai-drop-overlay" aria-hidden="true">
              <Plus size={22} />
              <span>松开以添加到本次对话</span>
            </div>
          ) : null}
          {contextMenu === null ? null : (
            <div
              ref={contextMenuRef}
              className="ai-attachment-context-menu"
              role="menu"
              style={{ left: contextMenu.x, top: contextMenu.y }}
              onPointerDown={(event) => event.stopPropagation()}
              onKeyDown={(event) =>
                handleMenuKeyDown(event, contextMenuRef.current, () =>
                  closeContextMenu(true),
                )
              }
            >
              <button
                type="button"
                role="menuitem"
                onClick={() => {
                  const attachment = contextMenu.attachment;
                  closeContextMenu(false);
                  void onSaveAttachment(attachment);
                }}
                {...effectAttributes("press_feedback")}
              >
                <Download size={15} aria-hidden="true" />
                <span>另存为...</span>
              </button>
            </div>
          )}
        </aside>
      ) : null}
    </div>
  );
}

function MessageBlocks({
  blocks,
  role,
  cotEnabled,
  renderAttachment,
}: Readonly<{
  blocks: ReadonlyArray<AiConversationBlock>;
  role: AiConversationMessage["role"];
  cotEnabled: boolean;
  renderAttachment: (attachment: AiConversationAttachment) => ReactNode;
}>) {
  const rendered: ReactNode[] = [];
  let progressRun: AiConversationProgress[] = [];
  let key = 0;
  for (const block of blocks) {
    if (block.kind === "attachment") continue;
    if (block.kind === "progress") {
      if (!cotEnabled && block.progress.id.startsWith("reasoning:")) continue;
      progressRun.push(
        cotEnabled || block.progress.reasoning == null
          ? block.progress
          : { ...block.progress, reasoning: null },
      );
      continue;
    }
    if (progressRun.length > 0) {
      rendered.push(<MessageProgress key={key} items={progressRun} />);
      key += 1;
      progressRun = [];
    }
    if (block.kind === "text") {
      // Tool-turn separators belong to the transcript, not the top of a new bubble.
      const text =
        role === "assistant"
          ? block.text.replace(/^(?:[ \t]*\r?\n)+/u, "")
          : block.text;
      if (role === "assistant" ? text.trim().length > 0 : text.length > 0) {
        rendered.push(<p key={key}>{text}</p>);
        key += 1;
      }
    } else {
      rendered.push(<SubagentCard key={key} subagent={block.subagent} />);
      key += 1;
    }
  }
  if (progressRun.length > 0) {
    rendered.push(<MessageProgress key={key} items={progressRun} />);
  }
  for (const kind of ["image","audio","other"]) {
    const attachments=blocks.flatMap((block) => block.kind === "attachment" &&
      (kind === "other" ? !["image","audio"].includes(block.attachment.mediaKind) : block.attachment.mediaKind === kind) ? [block.attachment] : []);
    if (attachments.length>0) rendered.push(<div key={`attachments:${kind}`} className={kind === "image" ? "conversation-content-images" : "conversation-content-files"}>
      {attachments.map((attachment) => <div key={attachment.attachmentId}>{renderAttachment(attachment)}</div>)}</div>);
  }
  return <>{rendered}</>;
}

function MessageProgress({
  items,
}: Readonly<{
  items: ReadonlyArray<AiConversationProgress>;
}>) {
  const first = items[0];
  if (first === undefined) return null;
  if (items.length === 1) {
    return (
      <div className="ai-progress-block">
        <ProgressRow item={first} />
      </div>
    );
  }
  const running = items.some((item) => item.state === "running");
  return (
    <details className="ai-progress-block" open={running}>
      <summary>
        <ProgressRow item={first} disclosure />
      </summary>
      <ol>
        {items.slice(1).map((item) => (
          <li key={item.id}>
            <ProgressRow item={item} />
          </li>
        ))}
      </ol>
    </details>
  );
}

function ProgressRow({ item, disclosure = false }: Readonly<{ item: AiConversationProgress; disclosure?: boolean }>) {
  return (
    <span
      className="ai-progress-row"
      data-state={item.state}
      data-progress-id={item.id}
      data-reasoning-scope={item.reasoning?.scope}
    >
      {item.state === "running" ? (
        <LoaderCircle size={13} aria-hidden="true" />
      ) : item.state === "completed" ? (
        <Check size={13} aria-hidden="true" />
      ) : (
        <CircleAlert size={13} aria-hidden="true" />
      )}
      <span className="ai-progress-copy">
        <span>{item.label}{disclosure ? <ChevronRight className="ai-progress-disclosure" size={14} aria-hidden="true" /> : null}</span>
        {item.detail === null ? null : <code>{item.detail}</code>}
        {item.reasoning == null ? null : (
          <span className="ai-progress-reasoning">
            {item.reasoning.text}
            {item.reasoning.truncated ? <small>已截断</small> : null}
          </span>
        )}
      </span>
    </span>
  );
}

function SubagentCard({
  subagent,
}: Readonly<{ subagent: AiConversationSubagent }>) {
  return (
    <details className="ai-subagent-card" data-state={subagent.state}>
      <summary>
        {subagent.state === "running" ? (
          <LoaderCircle size={13} aria-hidden="true" />
        ) : subagent.state === "completed" ? (
          <Check size={13} aria-hidden="true" />
        ) : (
          <CircleAlert size={13} aria-hidden="true" />
        )}
        <span>
          {subagent.state === "running"
            ? "正在提交子智能体"
            : subagent.state === "completed"
              ? "子智能体已提交"
              : "子智能体提交失败"}
        </span>
        <ChevronDown size={14} aria-hidden="true" />
      </summary>
      <div className="ai-subagent-task">
        <strong>发布的工作</strong>
        <pre>{subagent.task ?? "（没有附带工作内容）"}</pre>
      </div>
    </details>
  );
}

function AttachmentList({
  attachments,
  interactive,
  onAudioPlaybackStart,
  onAudioPlaybackComplete,
  onContextMenu,
  onSaveAttachment,
}: Readonly<{
  attachments: ReadonlyArray<AiConversationAttachment>;
  interactive: boolean;
  onSaveAttachment: (attachment: AiConversationAttachment) => Promise<void>;
  onAudioPlaybackStart: (attachmentId: string) => void;
  onAudioPlaybackComplete: (attachmentId: string) => void;
  onContextMenu: (
    event: React.MouseEvent<HTMLElement>,
    attachment: AiConversationAttachment,
  ) => void;
}>) {
  if (attachments.length === 0) return null;
  return (
    <div className="ai-message-attachments">
      {[...attachments].sort((a,b) => ["image","audio","video","file"].indexOf(a.mediaKind)-["image","audio","video","file"].indexOf(b.mediaKind)).map((attachment) => (
        <AttachmentCard
          key={attachment.attachmentId}
          attachment={attachment}
          interactive={interactive}
          onAudioPlaybackStart={onAudioPlaybackStart}
          onAudioPlaybackComplete={onAudioPlaybackComplete}
          onContextMenu={onContextMenu}
          onSaveAttachment={onSaveAttachment}
        />
      ))}
    </div>
  );
}

function AttachmentCard({
  attachment,
  interactive,
  onAudioPlaybackStart,
  onAudioPlaybackComplete,
  onContextMenu: _onContextMenu,
  onSaveAttachment,
}: Readonly<{
  attachment: AiConversationAttachment;
  interactive: boolean;
  onSaveAttachment: (attachment: AiConversationAttachment) => Promise<void>;
  onAudioPlaybackStart: (attachmentId: string) => void;
  onAudioPlaybackComplete: (attachmentId: string) => void;
  onContextMenu: (
    event: React.MouseEvent<HTMLElement>,
    attachment: AiConversationAttachment,
  ) => void;
}>) {
  const canSave = interactive && attachment.capabilities.includes("save_as");
  return <ConversationNativeAttachment attachment={attachment}
    {...(canSave ? {save:() => onSaveAttachment(attachment)} : {})}
    onPlaybackStart={() => onAudioPlaybackStart(attachment.attachmentId)}
    onPlaybackComplete={() => onAudioPlaybackComplete(attachment.attachmentId)}/>;
}

function AttachmentIcon({
  kind,
  size,
}: Readonly<{ kind: AiAttachmentMediaKind; size: number }>) {
  const Icon =
    kind === "image"
      ? FileImage
      : kind === "audio"
        ? FileAudio
        : kind === "video"
          ? FileVideo
          : FileIcon;
  return <Icon size={size} aria-hidden="true" />;
}

function pointInsidePanel(
  panel: HTMLElement | null,
  x: number,
  y: number,
): boolean {
  if (panel === null) return false;
  return pointInsideBounds(panel.getBoundingClientRect(), x, y);
}

function draggedFileCount(dataTransfer: DataTransfer): number {
  const itemCount = Array.from(dataTransfer.items).filter(
    (item) => item.kind === "file",
  ).length;
  return Math.max(itemCount, dataTransfer.files.length, 1);
}

function conversationErrorText(code: string): string {
  switch (code) {
    case "beichen.not_running":
    case "beichen.not_ready":
    case "beichen.runtime_unavailable":
      return "北辰服务尚未就绪";
    case "beichen.request_timed_out":
      return "等待北辰回复超时";
    case "beichen.voice_playback_failed":
      return "语音播放失败，文字回复仍然保留";
    case "beichen.conversation_busy":
      return "上一条消息仍在处理中";
    case "beichen.conversation_queue_full":
      return "北辰消息队列已满，请稍后再试";
    case "beichen.request_cancelled":
      return "已停止生成";
    case "beichen.conversation_history_unavailable":
      return "对话记录暂时无法加载";
    case "beichen.repair_mode_active":
      return "北辰中枢正处于安全修复模式，正常对话记录暂不可用";
    case "beichen.repair_attachments_forbidden":
      return "安全修复模式仅支持纯文字消息，请移除附件后重试";
    case "beichen.repair_speech_forbidden":
      return "安全修复模式仅支持文字输入";
    case "beichen.repair_guidance_unavailable":
      return "安全修复指导暂不可用";
    case "beichen.attachment_limit_exceeded":
      return `每次最多添加 ${AI_ATTACHMENT_MAX_COUNT} 个附件`;
    case "beichen.attachment_too_large":
      return "附件超过大小限制";
    case "beichen.attachment_stage_failed":
      return "无法读取所选附件";
    case "beichen.attachment_save_failed":
      return "附件保存失败";
    case "beichen.attachment_discard_failed":
      return "附件移除失败";
    default:
      return `消息处理失败（错误码：${code}）`;
  }
}
