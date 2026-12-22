import {
  AudioLines,
  Bot,
  Camera,
  Check,
  ChevronDown,
  ChevronRight,
  CircleAlert,
  CircleMinus,
  Copy,
  FileAudio,
  File as FileIcon,
  FileImage,
  FileVideo,
  Hash,
  LoaderCircle,
  Mic,
  PanelTop,
  Plus,
  RefreshCw,
  Send,
  Smile,
  Square,
  X,
} from "lucide-react";
import {
  type DragEvent,
  type FormEvent,
  type KeyboardEvent,
  type ReactNode,
  useCallback,
  useContext,
  useEffect,
  useId,
  useLayoutEffect,
  useMemo,
  useRef,
  useState,
  useSyncExternalStore,
} from "react";
import type { ActivityContextEnvelope } from "../../../../.tmp/yichen-contracts/index.js";
import { conversationMediaSlots, ConversationMarkdown } from "../ai/conversation-markdown.js";
import { ConversationContentBody, ConversationNativeAttachment } from "../ai/conversation-content.js";
import { ConversationTargets } from "../ai/conversation-targets.js";
import { useNativeVisibleText } from "../ai/native-conversation-visible-text.js";
import { ComputerUsePreviewProvider, ComputerUsePreviews, ReadOnlyAccessNotice } from "../ai/computer-use-previews.js";
import type { AttachmentPreviewPort } from "../ai/ai-attachment-preview.js";
import { canRemoveAiDraftAttachment } from "../ai/ai-attachment-actions.js";
import {
  type ConversationScrollAnchor,
  conversationScrollTarget,
  observeConversationLayout,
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
  AI_INTERACTION_FEEDBACK_MAX_LENGTH,
  assistantQuestionVisible,
  messageText,
  projectNativeVisibleText,
  type AiAttachmentMediaKind,
  type AiConversationAttachment,
  type AiConversationBlock,
  type AiConversationInteraction,
  type AiConversationInteractionTarget,
  type AiConversationMessage,
  type AiConversationProgress,
  type AiConversationSubagent,
  type AiFloatingAction,
  type AiFloatingState,
} from "../ai/ai-floating-state.js";
import { effectAttributes } from "../design/effects.js";
import { beichenAssistantBlockText, beichenCitationBlocks, useBeichenCitationViewVisible, useBeichenMessageCitations,
  type BeichenCitationTarget } from "../modules/conversation/beichen-citations.js";
import { ConversationProgress } from "../modules/conversation/conversation-progress.js";
import { ConversationStickerPicker } from "../modules/conversation/conversation-sticker-picker.js";
import { ConversationMarkdownTools, useConversationMarkdownInput } from "../modules/conversation/conversation-markdown-input.js";
import "../modules/conversation/interactive-message-actions.css";
import { composeHumanConversationContent, conversationContentLegacyBody } from "../platform/conversation-content.js";
import type { NativeChatBrowserSession } from "../platform/chat-browser-runtime.js";
import { openNativeMessageAttachmentPreview } from "../platform/conversation-desktop-targets.js";
import {
  type ConversationVisibleObserver,
  type ConversationVisibleOwnership,
  projectVisibleAiConversation,
  useVisibleConversationObserver,
} from "../modules/conversation/visible-conversation.js";
import { listenForSystemFileDragEvents } from "../platform/system-file-picker-runtime.js";
import { clipboardImageFromPaste } from "../platform/conversation-attachment-ingress.js";
import {
  VoiceRecorder,
  type VoiceRecordingPart,
} from "../speech/audio-capture.js";
import { automaticVoicePreferences, useAutomaticVoicePreferences } from "../speech/automatic-voice-preferences.js";
import { retryAutomaticVoice, useAutomaticVoiceStatus } from "../speech/automatic-voice-status.js";
import { ManualVoiceController, type ManualVoiceStatus } from "../speech/manual-voice-controller.js";
import { voiceOwnership } from "../speech/voice-ownership.js";
import { beichenRuntime } from "../platform/beichen-runtime.js";
import { automaticVoicePhaseText, voiceStatusText } from "../speech/voice-status-text.js";
import "../modules/conversation/conversation-surface.css";

export type AiAttachmentPickerKind = AiAttachmentMediaKind;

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

const idleManualVoice: ManualVoiceStatus = { phase: "idle", durationMs: 0, code: null };

export type AiConversationSurfaceProps = Readonly<{
  active?: boolean;
  readOnly?: boolean;
  copyNativeRequestId?: boolean;
  nativeSessionVerified?: boolean;
  nativeCitationGeneration?: string | undefined;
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
  draftAttachmentsLocked?: boolean;
  automaticVoiceEnabled?: boolean;
  continuousVoicePersonId?: string | undefined;
  state: AiFloatingState;
  activityContext: ActivityContextEnvelope;
  dispatch: (action: AiFloatingAction) => void;
  onSend: (
    text: string,
    attachments: ReadonlyArray<AiConversationAttachment>,
    activityContext: ActivityContextEnvelope,
    includeCurrentPageInfo: boolean,
    preserveComposer?: boolean,
    expectedInteraction?: AiConversationInteractionTarget,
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
    expectedInteraction: AiConversationInteractionTarget,
    decisionFeedback?: string,
  ) => Promise<void>;
  onLoadOlderMessages: () => Promise<void>;
  onRefreshAppearance: () => Promise<void> | void;
  onCancel: (requestId: string) => Promise<void>;
  onPickAttachments: (kind: AiAttachmentPickerKind) => Promise<void>;
  onPasteImage?: (image: File) => Promise<void>;
  onDropPaths: (paths: ReadonlyArray<string>) => Promise<void>;
  onRemoveAttachment: (attachment: AiConversationAttachment) => Promise<void>;
  onSaveAttachment: (attachment: AiConversationAttachment) => Promise<void>;
}>;

export type AiConversationBindings = Omit<
  AiConversationSurfaceProps,
  "active" | "activityContext" | "copyNativeRequestId" | "nativeSessionVerified" | "nativeCitationGeneration"
> & Readonly<{
  onSelectSession?: ((sessionId: string | null) => void) | undefined;
  selectedProjection?: import("../platform/conversation-session-runtime.js").ConversationSessionRef | null | undefined;
  onSelectProjection?: ((session: import("../platform/conversation-session-runtime.js").ConversationSessionRef | null) => void) | undefined;
  sessionDirectoryEpoch?: number | undefined;
  nativeDirectoryReadyWorkspaceId?: string | null | undefined;
  activityStore?: import("../platform/beichen-activity-store.js").BeichenActivityStore | undefined;
  onSendPlanningAnalysis?: (text: string, activityContext: ActivityContextEnvelope) => Promise<boolean>;
}>;

type AiConversationSnapshotProps = Readonly<{
  displayOnly: true;
  state: AiFloatingState;
}>;

export function AiConversationSurface(props: AiConversationSurfaceProps | AiConversationSnapshotProps) {
  if ("displayOnly" in props) return <AiConversationSnapshot state={props.state} />;
  return <AiConversationLayer {...props} />;
}

type ConversationDisplayRow = {
  message: AiConversationMessage;
  processBlocks: AiConversationBlock[] | null;
};

function conversationDisplayRows(messages: readonly AiConversationMessage[]): ConversationDisplayRow[] {
  const rows: ConversationDisplayRow[] = [];
  for (const message of messages) {
    const processOnly = message.role === "assistant" && message.errorCode == null && message.attachments.length === 0
      && message.blocks.some((block) => block.kind === "progress" || block.kind === "subagent")
      && message.blocks.every((block) => block.kind === "progress" || block.kind === "subagent"
        || (block.kind === "text" && !block.text.trim()));
    if (!processOnly) {
      rows.push({ message, processBlocks: null });
      continue;
    }
    const blocks = message.blocks.filter((block) => block.kind !== "text");
    const previous = rows.at(-1);
    if (previous?.processBlocks && previous.message.requestId === message.requestId) {
      previous.processBlocks.push(...blocks);
    } else {
      rows.push({ message, processBlocks: blocks });
    }
  }
  return rows;
}

function ConversationRow({ row, assistantName, assistantAvatar, children }: Readonly<{
  row: ConversationDisplayRow;
  assistantName: string;
  assistantAvatar?: string | null;
  children: ReactNode;
}>) {
  const { message, processBlocks } = row;
  return <div className={processBlocks ? "ai-process-fragment" : "ai-message"}
    data-role={processBlocks ? "process" : message.role} data-message-id={message.id} data-request-id={message.requestId}
    role={processBlocks ? "group" : undefined} aria-label={processBlocks ? "处理进度" : undefined}>
    {processBlocks ? null : <strong>{message.role === "user" ? "我" : message.role === "system" ? "系统" : <>
      {assistantAvatar ? <img className="ai-message-avatar" src={assistantAvatar} alt="" /> : null}{assistantName}
    </>}</strong>}
    {children}
  </div>;
}

type NativeComputerUseTarget = Readonly<{ requestId: string; running: boolean }>;

function NativeComputerUseProgress({ target, items }: Readonly<{
  target: NativeComputerUseTarget;
  items: readonly AiConversationProgress[];
}>) {
  const progress = <ConversationProgress items={items} renderRow={renderBeichenProgressRow} />;
  return <ComputerUsePreviews requestId={target.requestId} fallback={progress}
    renderRecord={(preview) => {
      const record = <NativeComputerUseRecord key={target.running ? "running" : "settled"}
        target={target} items={items}>{preview}</NativeComputerUseRecord>;
      return target.running ? <>{progress}{record}</> : record;
    }} />;
}

function NativeComputerUseRecord({ target, items, children }: Readonly<{
  target: NativeComputerUseTarget;
  items: readonly AiConversationProgress[];
  children: ReactNode;
}>) {
  const [open, setOpen] = useState(false);
  const first = target.running ? undefined : items[0];
  const disclosure = <ChevronRight className="ai-progress-disclosure" size={14} aria-hidden="true" />;
  return <details className="ai-progress-block" data-tool="computer-use-preview" data-request-id={target.requestId} open={open}
    onToggle={(event) => setOpen(event.currentTarget.open)}>
    <summary>{first === undefined ? <span className="ai-progress-row">
      <Camera size={13} aria-hidden="true" />
      <span className="ai-progress-copy">{target.running ? "工具截图" : "处理过程"}{disclosure}</span>
    </span> : renderBeichenProgressRow(first, disclosure)}</summary>
    {open ? target.running ? children : <ol>
      {items.slice(1).map((item) => <li key={item.id}>{renderBeichenProgressRow(item, null)}</li>)}
      <li>
        <span className="ai-progress-row">
          <Camera size={13} aria-hidden="true" />
          <span className="ai-progress-copy">工具截图</span>
        </span>
        {children}
      </li>
    </ol> : null}
  </details>;
}

// The workbench renders loaded data without constructing a second interactive host.
function AiConversationSnapshot({ state }: Readonly<{ state: AiFloatingState }>) {
  const renderAttachment = (attachment: AiConversationAttachment) => (
    <span className="ai-pending-attachment">
      <AttachmentIcon kind={attachment.mediaKind} size={16} />
      <span>{attachment.displayName}</span>
    </span>
  );
  return (
    <div className="ai-conversation-surface-host" data-open="true" data-presentation="embedded">
      <aside className="ai-conversation-surface-panel" aria-label="已加载的北辰中枢（AI）对话">
        <div className="ai-conversation">
          <div className="ai-message-list">
            {conversationDisplayRows(state.messages).map((row) => {
              const { message, processBlocks } = row;
              return <ConversationRow key={message.id} row={row} assistantName={state.assistantName}>
                <MessageBlocks
                  blocks={processBlocks ?? message.blocks}
                  role={message.role}
                  failed={message.errorCode != null}
                  cotEnabled={state.cotEnabled}
                  renderAttachment={renderAttachment}
                />
                {message.errorCode == null ? null : (
                  <p className="ai-conversation-error">{conversationErrorText(message.errorCode)}</p>
                )}
                {message.attachments.filter((attachment) => !message.blocks.some(
                  (block) => block.kind === "attachment" && block.attachment.attachmentId === attachment.attachmentId,
                )).map((attachment) => (
                  <div key={attachment.attachmentId}>{renderAttachment(attachment)}</div>
                ))}
              </ConversationRow>;
            })}
          </div>
        </div>
        <div className="conversation-module__composer ai-composer">
          <div className="conversation-module__composer-input">
            <textarea aria-label="对话输入" placeholder="发消息给北辰中枢（AI）" value={state.draft} disabled />
          </div>
          <div className="conversation-module__composer-toolbar" role="toolbar" aria-label="消息工具">
            <button type="button" className="conversation-module__composer-button" aria-label="添加附件" disabled>
              <Plus size={18} aria-hidden="true" />
            </button>
            <button type="button" className="conversation-module__composer-button" aria-label="表情库" disabled>
              <Smile size={16} aria-hidden="true" />
            </button>
            <button type="button" className="conversation-module__composer-button" aria-label="开始录音" disabled>
              <Mic size={16} aria-hidden="true" />
            </button>
            <button type="button" className="conversation-module__composer-button" aria-label="连续语音" disabled>
              <AudioLines size={16} aria-hidden="true" />
            </button>
            <div className="conversation-module__composer-actions">
              <CurrentViewButton enabled={state.currentPageInfoEnabled} />
              <button type="button" className="conversation-module__composer-button conversation-module__send" aria-label="发送消息" disabled>
                <Send size={16} aria-hidden="true" />
              </button>
            </div>
          </div>
        </div>
      </aside>
    </div>
  );
}

function CurrentViewButton({ enabled, onToggle }: Readonly<{ enabled: boolean; onToggle?: () => void }>) {
  return <button type="button" className="conversation-module__composer-button ai-current-page-toggle"
    aria-label="传递当前视图" aria-pressed={enabled} disabled={onToggle === undefined}
    title={enabled ? "传递当前视图：已开启" : "传递当前视图：已关闭"}
    onClick={onToggle} {...effectAttributes("press_feedback")}>
    <PanelTop size={16} aria-hidden="true" /><span>传递当前视图</span>
  </button>;
}

function NativeCopyButton({ value, kind }: Readonly<{ value: string; kind: "message" | "request" }>) {
  const [result, setResult] = useState<"copied" | "failed" | null>(null);
  useEffect(() => {
    if (result !== "copied") return;
    const timer = window.setTimeout(() => setResult(null), 1_600);
    return () => window.clearTimeout(timer);
  }, [result]);

  async function copy() {
    try {
      await navigator.clipboard.writeText(value);
      setResult("copied");
    } catch {
      setResult("failed");
    }
  }
  const label = kind === "message" ? "复制消息正文" : "复制请求编号";
  const copied = kind === "message" ? "已复制消息正文" : "已复制请求编号";
  const Icon = result === "copied" ? Check : kind === "message" ? Copy : Hash;
  return <>
    <button type="button" aria-label={label} title={result === "copied" ? copied : label}
      onClick={() => { void copy(); }}>
      <Icon size={15} aria-hidden="true" />
    </button>
    <span className="visually-hidden" role="status">{result === "copied" ? copied : ""}</span>
    {result === "failed" ? <span className="interactive-message__action-error" role="alert">无法写入剪贴板。</span> : null}
  </>;
}

function NativeMessageCopyActions({ requestId, text = "" }: Readonly<{ requestId: string; text?: string }>) {
  const hasText = text.trim() !== "";
  // Match the native diagnostics selector without normalizing its value.
  const hasRequestId = requestId.length <= 128 && /^[A-Za-z0-9]/u.test(requestId) && !/[^A-Za-z0-9._:-]/u.test(requestId);
  if (!hasText && !hasRequestId) return null;
  return <span className="interactive-message__actions" role="group" aria-label={hasText ? "消息操作" : "请求诊断"}>
    {hasText ? <NativeCopyButton kind="message" value={text} /> : null}
    {hasRequestId ? <NativeCopyButton kind="request" value={requestId} /> : null}
  </span>;
}

type InteractionDecision = Parameters<AiConversationSurfaceProps["onRespondInteraction"]>[0];

function AiInteractionRequest({
  interaction, questionVisible, hostCommand, expired, disabled, onAnswer, onDecision,
}: Readonly<{
  interaction: AiConversationInteraction;
  questionVisible: boolean;
  hostCommand: boolean;
  expired: boolean;
  disabled: boolean;
  onAnswer: (answer: string) => void;
  onDecision: (decision: InteractionDecision, feedback?: string) => void;
}>) {
  const [feedback, setFeedback] = useState("");
  const overLimit = Array.from(feedback.trim()).length > AI_INTERACTION_FEEDBACK_MAX_LENGTH;
  const confirming = interaction.kind === "confirmation";
  return <section className="ai-interaction-request" data-host-command={hostCommand || undefined}
    aria-label={confirming ? "等待确认" : "等待输入"}>
    {questionVisible || interaction.subject === null ? null : <strong>{interaction.subject}</strong>}
    {questionVisible ? null : <p className="ai-interaction-prompt">{interaction.prompt}</p>}
    <strong className="ai-interaction-system" role="status">{confirming ? "系统 · 等待审批" : "系统 · 等待补充"}</strong>
    {expired ? <p className="ai-conversation-error" role="alert">当前交互已过期，等待任务状态刷新。</p> : null}
    {confirming ? <label className="ai-interaction-feedback">
      理由或附言（可选）
      <textarea rows={2} value={feedback} onChange={(event) => setFeedback(event.target.value)}
        disabled={disabled} aria-invalid={overLimit || undefined} />
    </label> : null}
    {overLimit ? <p className="ai-conversation-error" role="alert">理由或附言最多 {AI_INTERACTION_FEEDBACK_MAX_LENGTH} 字符。</p> : null}
    <div className="ai-interaction-actions">
      {confirming ? <>
        <button type="button" title="确认执行" disabled={disabled || overLimit}
          onClick={() => onDecision("accepted", feedback.trim())} {...effectAttributes("press_feedback")}>
          <Check size={15} aria-hidden="true" />
          <span>同意</span>
        </button>
        <button type="button" title="拒绝本次操作" disabled={disabled || overLimit}
          onClick={() => onDecision("rejected", feedback.trim())} {...effectAttributes("press_feedback")}>
          <X size={15} aria-hidden="true" />
          <span>拒绝</span>
        </button>
      </> : (interaction.options ?? []).map((option, index) => <button type="button" key={index} disabled={disabled}
        onClick={() => onAnswer(option)} {...effectAttributes("press_feedback")}>
        <span>{String.fromCharCode(65 + index)}.</span>
        <span>{option}</span>
      </button>)}
      <button type="button" title="取消当前任务" disabled={disabled}
        onClick={() => onDecision("cancelled")} {...effectAttributes("press_feedback")}>
        <Square size={14} aria-hidden="true" />
        <span>取消任务</span>
      </button>
    </div>
  </section>;
}

function AiConversationLayer({
  active = true,
  readOnly = false,
  copyNativeRequestId = false,
  nativeSessionVerified = false,
  nativeCitationGeneration,
  repairMode = false,
  richMediaEnabled: mediaAvailable = true,
  draftAttachmentsLocked = false,
  automaticVoiceEnabled = false,
  continuousVoicePersonId,
  state,
  activityContext,
  dispatch,
  onSend,
  onVoiceCaptured,
  onRespondInteraction,
  onLoadOlderMessages,
  onCancel,
  onPickAttachments,
  onPasteImage,
  onDropPaths,
  onRemoveAttachment,
  onSaveAttachment,
  onVisibleMessages,
  visibleConversationContext,
  onRegisterVisibleConversation,
}: AiConversationSurfaceProps) {
  const composerInputId = useId();
  const richMediaEnabled = mediaAvailable && !readOnly;
  const previewWorkspaceId = visibleConversationContext?.workspaceId;
  const previewSessionId = state.activeSessionId;
  const nativeHistorySession = useMemo<NativeChatBrowserSession | undefined>(() =>
    repairMode || previewWorkspaceId === undefined || previewSessionId === null ? undefined : {
      authority: "native", source_workspace_id: previewWorkspaceId, conversation_id: previewSessionId,
    }, [repairMode, previewWorkspaceId, previewSessionId]);
  const nativePersonScope = state.historyScope;
  const nativePreviewScope = useMemo(() =>
    !active || !nativeSessionVerified || nativeHistorySession === undefined || nativePersonScope === null ? null : {
      host: "beichen" as const,
      workspace_id: nativeHistorySession.source_workspace_id,
      session_id: nativeHistorySession.conversation_id,
    }, [active, nativeSessionVerified, nativeHistorySession, nativePersonScope]);
  const nativeViewKey = nativePreviewScope === null ? undefined : JSON.stringify([
    "native-beichen", nativePersonScope, nativePreviewScope.workspace_id, nativePreviewScope.session_id,
  ]);
  const openCitationLink = useContext(ConversationTargets)?.openLink;
  const citationVisible = useBeichenCitationViewVisible(nativePreviewScope !== null && nativeCitationGeneration !== undefined &&
    state.conversationView === "conversation" && openCitationLink !== undefined);
  const nativeCitationScope = useMemo(() => !citationVisible || nativePreviewScope === null || nativeCitationGeneration === undefined
    ? undefined : { workspace_id: nativePreviewScope.workspace_id, session_id: nativePreviewScope.session_id },
  [citationVisible, nativePreviewScope, nativeCitationGeneration]);
  const canProjectCitations = nativeCitationScope !== undefined;
  const { messages, activeRequestId, pendingRequestIds, requestInteractions, errorRequestId: lastErrorRequestId, errorCode } = state;
  const citationBlocks = useMemo(() => canProjectCitations ? beichenCitationBlocks(messages, activeRequestId,
    pendingRequestIds, requestInteractions, errorCode === null ? null : lastErrorRequestId) : undefined,
  [canProjectCitations, messages, activeRequestId, pendingRequestIds, requestInteractions, errorCode, lastErrorRequestId]);
  const visibleText = useNativeVisibleText(nativePreviewScope === null || nativePersonScope === null || readOnly ||
    state.conversationView !== "conversation" ? null : {
      ownerId: nativePersonScope,
      workspaceId: nativePreviewScope.workspace_id,
      sessionId: nativePreviewScope.session_id,
    }, state);
  const draftProjection = useMemo(() => projectNativeVisibleText(state, visibleText.snapshot), [state, visibleText.snapshot]);
  const onExpressionFollowUp = nativePreviewScope === null || nativePersonScope === null || readOnly ||
    state.pendingInteraction !== null || state.interactionResponseRequestId !== null ? undefined : (summary: string) => {
      dispatch({ type: "ai.expression_follow_up", scope: nativePersonScope, sessionId: nativePreviewScope.session_id, summary });
    };
  const showNativeMessageActions = active && copyNativeRequestId && nativeHistorySession !== undefined;
  const errorCopyId = showNativeMessageActions && state.errorRequestId === (state.activeRequestId ?? state.lastRequestId)
    ? state.errorRequestId : null;
  const panelRef = useRef<HTMLElement>(null);
  const dropPathsRef = useRef(onDropPaths);
  const nativeDragItemCount = useRef(0);
  const attachmentMenuRef = useRef<HTMLDivElement>(null);
  const attachmentMenuTriggerRef = useRef<HTMLButtonElement>(null);
  const attachmentMenuInitialIndex = useRef(0);
  const [attachmentMenuOpen, setAttachmentMenuOpen] = useState(false);
  const [manualVoiceStatus, setManualVoiceStatus] = useState(idleManualVoice);
  const continuousPreferences = useAutomaticVoicePreferences(continuousVoicePersonId ?? "unavailable");
  const continuousStatus = useAutomaticVoiceStatus(continuousVoicePersonId ?? "unavailable");
  const [continuousPreferenceError, setContinuousPreferenceError] = useState<string | null>(null);
  const continuousEnabled = continuousVoicePersonId !== undefined && continuousPreferences.enabled && continuousPreferences.mode === "continuous";
  const continuousError = continuousPreferenceError ?? (continuousEnabled && continuousStatus.code !== null ? voiceStatusText(continuousStatus.code) : null);
  const recordingVoice = manualVoiceStatus.phase === "recording" || manualVoiceStatus.phase === "starting";
  const voiceSubmitting = manualVoiceStatus.phase === "sending";
  const voiceChannel = useSyncExternalStore(voiceOwnership.subscribe, voiceOwnership.getSnapshot, voiceOwnership.getSnapshot);
  const continuousSpeechStarted = continuousEnabled && continuousStatus.phase === "recording" && continuousStatus.durationMs > 0;
  const staleVoiceNotice = manualVoiceStatus.phase === "idle" && (
    (manualVoiceStatus.code === "speech.recording_empty" && continuousSpeechStarted) ||
    (manualVoiceStatus.code === "speech.playback_active" && !voiceChannel.playback) ||
    (manualVoiceStatus.code === "speech.capture_already_active" && voiceChannel.owner !== "manual")
  );
  const voiceError = manualVoiceStatus.code === null || staleVoiceNotice ? null : voiceStatusText(manualVoiceStatus.code);
  useEffect(() => {
    if (staleVoiceNotice) setManualVoiceStatus((status) => status === manualVoiceStatus ? idleManualVoice : status);
  }, [manualVoiceStatus, staleVoiceNotice]);
  function toggleContinuousVoice() {
    if (continuousVoicePersonId === undefined) return;
    const store = automaticVoicePreferences(continuousVoicePersonId);
    const preferences = store.get();
    try {
      store.set({ ...preferences, mode: "continuous", enabled: !(preferences.enabled && preferences.mode === "continuous") });
      setContinuousPreferenceError(null);
    } catch {
      setContinuousPreferenceError(voiceStatusText("speech.preferences_unavailable"));
    }
  }
  const manualVoice = useRef<ManualVoiceController | null>(null);
  const manualVoiceScope = JSON.stringify([state.historyScope, state.activeSessionId, activityContext.projection.workspace?.workspace_id]);
  const manualVoiceScopeRef = useRef<string | null>(null);
  manualVoiceScopeRef.current = active && richMediaEnabled ? manualVoiceScope : null;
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
  const displayedMessages = draftProjection?.messages ?? state.messages;
  const displayRows = useMemo(() => conversationDisplayRows(displayedMessages), [displayedMessages]);
  const previewRowByRequest = useMemo(() => {
    const first = new Map<string, number>();
    if (nativePreviewScope === null) return first;
    const confirmedIds = new Set(state.messages.map((message) => message.id));
    displayRows.forEach(({ message }, index) => {
      if (message.role === "assistant" && confirmedIds.has(message.id) && !first.has(message.requestId)) first.set(message.requestId, index);
    });
    return first;
  }, [displayRows, nativePreviewScope, state.messages]);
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
  const hostCommandPending = state.pendingInteraction?.kind === "confirmation" &&
    state.pendingInteraction.subject?.startsWith("非沙盒 Windows 命令：") === true;
  const pendingQuestionVisible = !hostCommandPending && state.pendingInteraction !== null && state.requestInteractions.some(item =>
    item.interaction.runId === state.pendingInteraction?.runId && item.interaction.interactionId === state.pendingInteraction?.interactionId
      && assistantQuestionVisible(state.messages, item.requestId, item.interaction));
  const attachmentIngressEnabled =
    richMediaEnabled &&
    !draftAttachmentsLocked &&
    state.interactionResponseRequestId === null &&
    !interactionExpired &&
    state.pendingInteraction?.kind !== "confirmation";
  const canAcceptAttachments = attachmentIngressEnabled && canAcceptAiAttachmentBatch(state, 1);
  const voicePlaybackBlocked =
    voiceChannel.playback ||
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
  }, [conversationContext, state.historyLoading, state.messages, displayedMessages, visible]);
  useLayoutEffect(syncConversationScroll, [syncConversationScroll]);
  const scrollSyncRef = useRef(syncConversationScroll);
  scrollSyncRef.current = syncConversationScroll;
  useEffect(() => {
    const viewport = conversationScrollRef.current;
    if (!visible || viewport === null) return;
    return observeConversationLayout(viewport, conversationContentRef.current, () => scrollSyncRef.current());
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
    setManualVoiceStatus(idleManualVoice);
    if (!active || !richMediaEnabled) return;
    const isCurrent = (): boolean => manualVoice.current === controller && manualVoiceScopeRef.current === manualVoiceScope;
    const controller = new ManualVoiceController({
      ownership: voiceOwnership,
      ready: async () => {
        const status = await beichenRuntime.llmRoleStatus();
        return isCurrent() && status.roles.stt.enabled && status.roles.stt.availability === "ready";
      },
      recorder: (onProgress, onLimit) => new VoiceRecorder({ onProgress, onLimit }),
      send: (recording) => {
        if (!isCurrent()) throw new Error("speech.capture_cancelled");
        return voiceCallbackRef.current(recording.wav, recording.durationMs,
          activityContextRef.current, currentPageInfoEnabledRef.current, recording.parts);
      },
      status: (status) => { if (isCurrent()) setManualVoiceStatus(status); },
    });
    manualVoice.current = controller;
    return () => { if (manualVoice.current === controller) manualVoice.current = null; void controller.cancel(); };
  }, [active, richMediaEnabled, manualVoiceScope]);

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
        attachmentIngressEnabled &&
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
    attachmentIngressEnabled,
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
    if (!attachmentMenuOpen) return;
    const closeMenu = () => setAttachmentMenuOpen(false);
    document.addEventListener("pointerdown", closeMenu);
    window.addEventListener("blur", closeMenu);
    return () => {
      document.removeEventListener("pointerdown", closeMenu);
      window.removeEventListener("blur", closeMenu);
    };
  }, [attachmentMenuOpen]);

  function closeAttachmentMenu(restoreFocus: boolean) {
    setAttachmentMenuOpen(false);
    if (restoreFocus) attachmentMenuTriggerRef.current?.focus();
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
      draftAttachmentsLocked ||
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
      false,
      state.pendingInteraction?.kind === "input" ? state.pendingInteraction : undefined,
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
      attachmentIngressEnabled &&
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
    if (attachmentIngressEnabled && canAcceptAiAttachmentBatch(state, paths.length)) {
      void onDropPaths(paths);
    }
  }

  const maySend =
    !draftAttachmentsLocked &&
    !state.stagingAttachments &&
    state.interactionResponseRequestId === null &&
    !interactionExpired &&
    state.pendingInteraction?.kind !== "confirmation" &&
    (richMediaEnabled
      ? state.draft.trim().length > 0 || state.pendingAttachments.length > 0
      : state.draft.trim().length > 0 && state.pendingAttachments.length === 0);
  const mayAttach = canAcceptAttachments;
  const pendingInteraction = state.pendingInteraction;
  const needsInput = pendingInteraction?.kind === "input";
  const formatOrdinaryDraft = !readOnly && !repairMode && pendingInteraction === null && state.interactionResponseRequestId === null;
  const markdownInput = useConversationMarkdownInput({
    scopeKey: JSON.stringify([state.historyScope, state.activeSessionId]),
    draft: state.draft,
    setDraft: (value) => dispatch({ type: "ai.draft_changed", value }),
    disabled: !active || !formatOrdinaryDraft || interactionExpired || recordingVoice || voiceSubmitting,
  });
  const interactionBusy = state.activeRequestId !== null || state.interactionResponseRequestId !== null ||
    interactionExpired || (needsInput && (state.stagingAttachments || recordingVoice || voiceSubmitting));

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
          aria-label="北辰中枢（AI）对话"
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
                  <ComputerUsePreviewProvider key={nativeViewKey} scope={nativePreviewScope}>{displayRows.map((row, messageIndex) => {
                    const { message, processBlocks } = row;
                    const streamingTextOrdinal = draftProjection?.messageId === message.id ? draftProjection.textOrdinal : undefined;
                    const citationBlock = citationBlocks?.get(message);
                    return <ConversationRow key={message.id} row={row} assistantName={state.assistantName} assistantAvatar={state.assistantAvatar}>
                      <MessageBlocks
                        blocks={processBlocks ?? message.blocks}
                        role={message.role}
                        failed={message.errorCode != null}
                        cotEnabled={state.cotEnabled}
                        nativeComputerUse={previewRowByRequest.get(message.requestId) === messageIndex
                          ? { requestId: message.requestId, running: activeRequestId === message.requestId } : undefined}
                        nativeExpression={nativeViewKey !== undefined && processBlocks === null &&
                          message.role === "assistant" && message.errorCode == null &&
                          (message.nativePublicBody === true || streamingTextOrdinal !== undefined) ? {
                            identity: JSON.stringify([nativeViewKey, message.requestId, message.id]),
                            onFollowUp: onExpressionFollowUp,
                          } : undefined}
                        streamingTextOrdinal={streamingTextOrdinal}
                        nativeCitation={nativeCitationScope !== undefined && citationBlock !== undefined && processBlocks === null
                          ? { scope: nativeCitationScope, requestId: message.requestId, blockIndex: citationBlock } : undefined}
                        openCitationLink={openCitationLink}
                        renderAttachment={(attachment) => (
                          <AttachmentList
                            requestId={message.requestId}
                            nativeHistorySession={nativeHistorySession}
                            attachments={[attachment]}
                            interactive={message.role === "assistant"}
                            onAudioPlaybackStart={beginVoiceAudioPlayback}
                            onAudioPlaybackComplete={completeVoiceAudioPlayback}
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
                      displayRows
                        .slice(messageIndex + 1)
                        .some(
                          ({ message: item }) =>
                            item.role === "assistant" && item.requestId === message.requestId,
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
                        requestId={message.requestId}
                        nativeHistorySession={nativeHistorySession}
                        attachments={message.attachments.filter((attachment) =>
                          !message.blocks.some((block) =>
                            block.kind === "attachment" &&
                            block.attachment.attachmentId === attachment.attachmentId,
                          ),
                        )}
                        interactive={message.role === "assistant"}
                        onAudioPlaybackStart={beginVoiceAudioPlayback}
                        onAudioPlaybackComplete={completeVoiceAudioPlayback}
                        onSaveAttachment={onSaveAttachment}
                      />
                      {showNativeMessageActions && processBlocks === null && message.role !== "system" && streamingTextOrdinal === undefined
                        ? <NativeMessageCopyActions key={message.requestId} requestId={message.requestId} text={messageText(message)} /> : null}
                    </ConversationRow>;
                  })}</ComputerUsePreviewProvider>
                </div>
              )}
              {state.historyLoading && (state.messages.length === 0 || state.historyRetryCode) ? (
                <p className="ai-conversation-status" role="status">
                  {state.historyRetryCode === "beichen.conversation_history_busy"
                    ? "北辰中枢（AI）正在处理请求，稍后会自动加载对话。"
                    : state.historyRetryCode
                      ? `${conversationErrorText(state.historyRetryCode)}，正在重试。`
                      : "正在加载对话"}
                </p>
              ) : null}
              {state.cotEnabled && state.cotTruncated ? (
                <small className="ai-cot-truncation" role="status">
                  CoT 调试记录已截断
                </small>
              ) : null}
              {state.activeRequestId !== null ? (
                <p className="ai-conversation-status ai-conversation-running" role="status">
                  {state.statusText ?? "正在处理中"}
                  <LoaderCircle size={13} aria-hidden="true" />
                </p>
              ) : state.statusText === null ? null : (
                <p className="ai-conversation-status">{state.statusText}</p>
              )}
              {state.errorCode === null ||
              (state.errorRequestId !== null &&
                state.messages.some(
                  (message) =>
                    message.requestId === state.errorRequestId &&
                    message.errorCode === state.errorCode,
                )) ? null : (
                <>
                  <p className="ai-conversation-error" role="alert">
                    {conversationErrorText(state.errorCode)}
                  </p>
                  {errorCopyId === null ? null : <NativeMessageCopyActions key={errorCopyId} requestId={errorCopyId} />}
                </>
              )}
              {voiceError === null ? null : (
                <p className="ai-conversation-error" role="alert">
                  {voiceError}
                </p>
              )}
              {continuousError === null ? null : <p className="ai-conversation-error" role="alert">{continuousError}</p>}
              {recordingVoice ? <p className="ai-conversation-error" role="status" aria-live="polite">
                {manualVoiceStatus.phase === "starting" ? "正在准备麦克风" : `正在录音 ${Math.floor(manualVoiceStatus.durationMs / 60_000)}:${String(Math.floor(manualVoiceStatus.durationMs / 1000) % 60).padStart(2, "0")}，上限 16:00`}
              </p> : null}
              {manualVoiceStatus.phase === "retained" ? <p className="ai-conversation-error" role="status">录音已保留，等待重试发送。</p> : null}
            </div>
          </div>
          {readOnly || pendingInteraction === null ? null : <AiInteractionRequest
            key={JSON.stringify([state.activeSessionId, pendingInteraction.runId, pendingInteraction.interactionId])}
            interaction={pendingInteraction} questionVisible={pendingQuestionVisible} hostCommand={hostCommandPending}
            expired={interactionExpired} disabled={interactionBusy}
            onAnswer={(text) => void onSend(text, [], activityContext, state.currentPageInfoEnabled, true, pendingInteraction)}
            onDecision={(decision, feedback) => void onRespondInteraction(decision, activityContext,
              state.currentPageInfoEnabled, pendingInteraction, feedback)} />}
          {readOnly ? null : <form className="conversation-module__composer ai-composer" onSubmit={submit}>
            {nativePreviewScope !== null && <ReadOnlyAccessNotice key={nativeViewKey} scope={nativePreviewScope}
              ownsRequest={(id) => activeRequestId === id || state.lastRequestId === id ||
                messages.some((message) => message.requestId === id)} />}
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
                        disabled={draftAttachmentsLocked || !canRemoveAiDraftAttachment(state, attachment)}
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
            <div className="conversation-module__composer-input">
              {needsInput && <label className="ai-interaction-free-label" id={`${composerInputId}-choice`} htmlFor={composerInputId}>
                {pendingInteraction.options?.length ? `${String.fromCharCode(65 + pendingInteraction.options.length)}. ` : ""}自行填写
              </label>}
              <textarea
                key={markdownInput.scopeKey}
                {...markdownInput.textarea}
                id={composerInputId}
                aria-label="对话输入"
                aria-describedby={needsInput ? `${composerInputId}-choice` : undefined}
                placeholder={
                  repairMode
                    ? "输入文字以获取安全修复指导"
                    : interactionExpired
                      ? "当前交互已过期"
                      : needsInput
                        ? "填写补充内容"
                        : state.pendingInteraction?.kind === "confirmation"
                          ? "请先确认或拒绝当前操作"
                          : state.pendingAttachments.length > 0
                            ? "可补充说明，或直接发送附件"
                            : "发消息给北辰中枢（AI）"
                }
                value={state.draft}
                disabled={
                  interactionExpired ||
                  state.pendingInteraction?.kind === "confirmation"
                }
                onPaste={(event) => {
                  const image = clipboardImageFromPaste(event.nativeEvent);
                  if (image === null || !mayAttach || onPasteImage === undefined) return;
                  event.preventDefault();
                  void onPasteImage(image);
                }}
                onKeyDown={(event) => { if (!markdownInput.handleKeyDown(event)) submitOnEnter(event); }}
              />
            </div>
            <div className="conversation-module__composer-toolbar" role="toolbar" aria-label="消息工具">
              {formatOrdinaryDraft ? <ConversationMarkdownTools key={markdownInput.scopeKey} {...markdownInput.tools} /> : null}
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
                        : "北辰中枢（AI）还不能处理多媒体消息"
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
                          disabled={!mayAttach}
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
                      : manualVoiceStatus.phase === "retained" ? "重试发送已录语音" : "单次语音"
                }
                title={
                  repairMode
                    ? "安全修复模式仅支持文字"
                    : !richMediaEnabled
                      ? "北辰中枢（AI）的语音功能还没准备好"
                      : recordingVoice ? "停止录音并发送" : manualVoiceStatus.phase === "retained" ? "重试发送已录语音" : "单次语音"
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
              <button type="button" className="conversation-module__composer-button ai-voice-button"
                aria-label="连续语音" aria-pressed={continuousEnabled}
                data-recording={continuousEnabled && continuousStatus.phase === "recording"}
                title={continuousEnabled ? `连续语音：${automaticVoicePhaseText(continuousStatus.phase, continuousStatus.durationMs)}`
                  : continuousVoicePersonId === undefined || !richMediaEnabled ? "连续语音暂不可用" : "开启连续语音"}
                disabled={continuousVoicePersonId === undefined || (!continuousEnabled && (!richMediaEnabled || recordingVoice || voiceSubmitting))}
                onClick={toggleContinuousVoice} {...effectAttributes("press_feedback")}>
                <AudioLines size={16} aria-hidden="true" />
              </button>
              {continuousEnabled && continuousStatus.phase === "failed" && continuousVoicePersonId !== undefined ? (
                <button type="button" className="conversation-module__composer-button"
                  aria-label={continuousStatus.recordingRetained ? "重试发送已录语音" : "重试连续语音"}
                  title={continuousStatus.recordingRetained ? "重试发送已录语音" : "重试连续语音"}
                  onClick={() => retryAutomaticVoice(continuousVoicePersonId)}>
                  <RefreshCw size={16} aria-hidden="true" />
                </button>
              ) : null}
              <div className="conversation-module__composer-actions">
                <CurrentViewButton enabled={state.currentPageInfoEnabled}
                  onToggle={() => dispatch({ type: "ai.current_page_info_changed", enabled: !state.currentPageInfoEnabled })} />
                {cancellableRequestId !== null ? (
                  <button
                    type="button"
                    className="conversation-module__composer-button conversation-module__send"
                    aria-label="停止生成"
                    title="停止生成"
                    onClick={() => {
                      visibleText.ignore(cancellableRequestId);
                      void onCancel(cancellableRequestId);
                    }}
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
          </form>}
          {state.dropActive ? (
            <div className="ai-drop-overlay" aria-hidden="true">
              <Plus size={22} />
              <span>松开以添加到本次对话</span>
            </div>
          ) : null}
        </aside>
      ) : null}
    </div>
  );
}

function nativeComputerUseProgressIndex(
  blocks: readonly AiConversationBlock[],
  cotEnabled: boolean,
  running: boolean,
): number {
  // Receipts identify the request, not individual calls. Prefer its tool
  // progress, without placing the disclosure after the settled response.
  let end = blocks.length;
  if (!running) {
    for (let index = blocks.length - 1; index >= 0; index -= 1) {
      const block = blocks[index];
      if (block?.kind === "text" && block.text.trim() !== "") {
        end = index;
        break;
      }
    }
  }
  let firstProgress = -1;
  for (let index = 0; index < end; index += 1) {
    const block = blocks[index];
    if (block?.kind !== "progress" || (!cotEnabled && block.progress.id.startsWith("reasoning:"))) continue;
    if (block.progress.kind === "tool_call" || block.progress.kind === "tool_result") return index;
    if (firstProgress < 0) firstProgress = index;
  }
  return firstProgress;
}

function MessageBlocks({
  blocks,
  role,
  failed,
  cotEnabled,
  nativeComputerUse,
  nativeExpression,
  streamingTextOrdinal,
  nativeCitation,
  openCitationLink,
  renderAttachment,
}: Readonly<{
  blocks: ReadonlyArray<AiConversationBlock>;
  role: AiConversationMessage["role"];
  failed: boolean;
  cotEnabled: boolean;
  nativeComputerUse?: NativeComputerUseTarget | undefined;
  nativeExpression?: Readonly<{ identity: string; onFollowUp: ((summary: string) => void) | undefined }> | undefined;
  streamingTextOrdinal?: number | undefined;
  nativeCitation?: BeichenCitationTarget | undefined;
  openCitationLink?: ((url: string) => Promise<void>) | undefined;
  renderAttachment: (attachment: AiConversationAttachment) => ReactNode;
}>) {
  const candidate = nativeCitation !== undefined && role === "assistant" && !failed && streamingTextOrdinal === undefined
    ? blocks[nativeCitation.blockIndex] : undefined;
  const projection = useBeichenMessageCitations(nativeCitation,
    candidate?.kind === "text" ? beichenAssistantBlockText(candidate.text) : undefined, openCitationLink);
  const rendered: ReactNode[] = [];
  let progressRun: AiConversationProgress[] = [];
  const previewIndex = nativeComputerUse === undefined ? -1 :
    nativeComputerUseProgressIndex(blocks, cotEnabled, nativeComputerUse.running);
  let previewInRun = false;
  let key = 0;
  let textOrdinal = 0;
  function renderProgressRun() {
    if (progressRun.length === 0) return;
    rendered.push(previewInRun && nativeComputerUse !== undefined
      ? <NativeComputerUseProgress key={key} target={nativeComputerUse} items={progressRun} />
      : <ConversationProgress key={key} items={progressRun} renderRow={renderBeichenProgressRow} />);
    key += 1;
    progressRun = [];
    previewInRun = false;
  }
  if (nativeComputerUse !== undefined && previewIndex < 0) {
    rendered.push(<NativeComputerUseProgress key="screenshot-process" target={nativeComputerUse} items={[]} />);
  }
  const media = nativeExpression && streamingTextOrdinal === undefined && blocks.some(block => block.kind === "attachment")
    ? conversationMediaSlots(blocks.flatMap(block => block.kind === "text"
      ? [beichenAssistantBlockText(block.text)] : [])) : undefined;
  const remaining = blocks.flatMap(block => {
    if (block.kind !== "attachment") return [];
    const item = block.attachment;
    return media?.place(item.attachmentId, renderAttachment(item)) ? [] : [item];
  });
  for (const [index, block] of blocks.entries()) {
    if (block.kind === "attachment") continue;
    if (block.kind === "progress") {
      if (!cotEnabled && block.progress.id.startsWith("reasoning:")) continue;
      const item = failed && block.progress.state === "running" ? { ...block.progress, state: "failed" as const } : block.progress;
      if (index === previewIndex) previewInRun = true;
      progressRun.push(
        cotEnabled || item.reasoning == null ? item : { ...item, reasoning: null },
      );
      continue;
    }
    renderProgressRun();
    if (block.kind === "text") {
      const ordinal = textOrdinal++;
      const text = role === "assistant" ? beichenAssistantBlockText(block.text) : block.text;
      if (role === "assistant" ? text.trim().length > 0 : text.length > 0) {
        const streaming = streamingTextOrdinal === ordinal;
        const expression = nativeExpression === undefined || (streamingTextOrdinal !== undefined && !streaming) ? undefined : {
          identity: `${nativeExpression.identity}:${ordinal}`,
          streaming,
          ...(streaming ? {} : { media: media?.slots[ordinal], onFollowUp: nativeExpression.onFollowUp }),
        };
        rendered.push(role === "assistant" ? <ConversationMarkdown key={`text:${ordinal}`} text={text}
          linkTargets={!streaming} expression={expression} citations={index === nativeCitation?.blockIndex ? projection : undefined} />
          : <ConversationContentBody key={`text:${ordinal}`} legacyText={text} />);
      }
    } else {
      rendered.push(<SubagentCard key={key} subagent={block.subagent} />);
      key += 1;
    }
  }
  renderProgressRun();
  for (const kind of ["image","audio","video","file"]) {
    const attachments = remaining.filter(item => item.mediaKind === kind);
    if (attachments.length>0) rendered.push(<div key={`attachments:${kind}`} className={kind === "image" ? "conversation-content-images" : "conversation-content-files"}>
      {attachments.map((attachment) => <div key={attachment.attachmentId}>{renderAttachment(attachment)}</div>)}</div>);
  }
  return <>{rendered}</>;
}

function renderBeichenProgressRow(item: AiConversationProgress, disclosure: ReactNode) {
  const state = item.cancelled ? "cancelled" : item.state;
  const label = item.kind !== "thinking" || item.id.startsWith("reasoning:") || state === "running" ? item.label
    : state === "failed" ? "思考失败" : state === "cancelled" ? "已取消" : "思考已结束";
  return (
    <span
      className="ai-progress-row"
      data-state={state}
      data-progress-id={item.id}
      data-reasoning-scope={item.reasoning?.scope}
    >
      {state === "running" ? (
        <LoaderCircle size={13} aria-hidden="true" />
      ) : state === "completed" ? (
        <Check size={13} aria-hidden="true" />
      ) : state === "cancelled" ? (
        <CircleMinus size={13} aria-hidden="true" />
      ) : (
        <CircleAlert size={13} aria-hidden="true" />
      )}
      <span className="ai-progress-copy">
        <span>{label}{disclosure}</span>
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
  requestId,
  nativeHistorySession,
  interactive,
  onAudioPlaybackStart,
  onAudioPlaybackComplete,
  onSaveAttachment,
}: Readonly<{
  attachments: ReadonlyArray<AiConversationAttachment>;
  requestId: string;
  nativeHistorySession?: NativeChatBrowserSession | undefined;
  interactive: boolean;
  onSaveAttachment: (attachment: AiConversationAttachment) => Promise<void>;
  onAudioPlaybackStart: (attachmentId: string) => void;
  onAudioPlaybackComplete: (attachmentId: string) => void;
}>) {
  if (attachments.length === 0) return null;
  return (
    <div className="ai-message-attachments">
      {[...attachments].sort((a,b) => ["image","audio","video","file"].indexOf(a.mediaKind)-["image","audio","video","file"].indexOf(b.mediaKind)).map((attachment) => (
        <AttachmentCard
          key={attachment.attachmentId}
          attachment={attachment}
          requestId={requestId}
          nativeHistorySession={nativeHistorySession}
          interactive={interactive}
          onAudioPlaybackStart={onAudioPlaybackStart}
          onAudioPlaybackComplete={onAudioPlaybackComplete}
          onSaveAttachment={onSaveAttachment}
        />
      ))}
    </div>
  );
}

function AttachmentCard({
  attachment,
  requestId,
  nativeHistorySession,
  interactive,
  onAudioPlaybackStart,
  onAudioPlaybackComplete,
  onSaveAttachment,
}: Readonly<{
  attachment: AiConversationAttachment;
  requestId: string;
  nativeHistorySession?: NativeChatBrowserSession | undefined;
  interactive: boolean;
  onSaveAttachment: (attachment: AiConversationAttachment) => Promise<void>;
  onAudioPlaybackStart: (attachmentId: string) => void;
  onAudioPlaybackComplete: (attachmentId: string) => void;
}>) {
  const canSave = interactive && attachment.capabilities.includes("save_as");
  const { nativeHistoryPreview, attachmentId, displayName } = attachment;
  const previewPort = useMemo<AttachmentPreviewPort | undefined>(() =>
    nativeHistoryPreview !== true || nativeHistorySession === undefined ? undefined : {
      openAttachmentPreview: () => openNativeMessageAttachmentPreview(nativeHistorySession, {
        kind: "native", id: attachmentId, requestId, name: displayName,
      }),
      releaseAttachmentPreview: beichenRuntime.releaseAttachmentPreview,
    }, [nativeHistoryPreview, nativeHistorySession, requestId, attachmentId, displayName]);
  return <ConversationNativeAttachment attachment={attachment}
    target={{ kind: "native", id: attachment.attachmentId, name: attachment.displayName, requestId }}
    {...(previewPort === undefined ? {} : { previewPort })}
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
      return "北辰中枢（AI）还没准备好";
    case "beichen.request_timed_out":
      return "等待北辰中枢（AI）回复超时";
    case "beichen.agent_model_failed":
      return "北辰中枢（AI）调用模型失败（beichen.agent_model_failed）";
    case "beichen.agent_tool_loop_stalled":
      return "重复活动无进展，已停止";
    case "beichen.voice_playback_failed":
      return "语音播放失败，文字回复仍然保留";
    case "beichen.conversation_busy":
      return "上一条消息仍在处理中";
    case "beichen.conversation_queue_full":
      return "北辰中枢（AI）的消息队列已满，请稍后再试";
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
