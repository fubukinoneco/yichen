import { Bot, Mic, Paperclip, RefreshCw, Send, Smile } from "lucide-react";
import {
  type FormEvent,
  useCallback,
  useEffect,
  useMemo,
  useRef,
  useState,
} from "react";
import { createCompletionDrivenPoller } from "../../platform/completion-driven-poller.js";
import { readConversationHistoryWindow } from "../../platform/conversation-history-window.js";
import {
  cancelFrameworkRun,
  type FrameworkInteractionAnswer,
  type FrameworkMessage,
  type FrameworkMessagePage,
  type FrameworkProfile,
  type FrameworkRun,
  frameworkConversationError,
  frameworkConversationReadDeferred,
  frameworkMessageKey,
  mergeFrameworkMessages,
  readFrameworkContentMessages,
  readFrameworkProfile,
  readFrameworkRunWindow,
  respondFrameworkInteraction,
} from "../../platform/framework-conversation-runtime.js";
import type {
  RemoteMutationKeyLease,
  WorkspaceCapabilityRuntimePort,
} from "../../platform/remote-capability-runtime.js";
import { useConversationComposer } from "./conversation-authority.js";
import { ConversationMarkdownTools, useConversationMarkdownInput } from "./conversation-markdown-input.js";
import { ConversationMessageContent, ConversationMessageCopy } from "./conversation-message-content.js";
import { ConversationMessageAuthor } from "./conversation-message-author.js";
import {
  needsEarlierFrameworkOutput,
  presentFrameworkOutputs,
  frameworkQuestionVisible,
} from "./framework-conversation-state.js";
import { FrameworkOutputDeliveryNotice } from "./framework-output-delivery-notice.js";
import { FrameworkRunControls } from "./framework-run-controls.js";
import {
  type ConversationVisibleObserver,
  type ConversationVisibleOwnership,
  projectVisibleRemoteBeichenConversation,
  useVisibleConversationObserver,
} from "./visible-conversation.js";

type RemoteBeichenConversationProps = Readonly<{
  runtime: WorkspaceCapabilityRuntimePort;
  workspaceId: string;
  conversationId?: string | undefined;
  readOnly?: boolean | undefined;
  active: boolean;
  onVisibleMessages?: ConversationVisibleObserver | undefined;
  visibleMessageOwnership?: ConversationVisibleOwnership | undefined;
}>;

export function RemoteBeichenConversation(
  props: RemoteBeichenConversationProps,
) {
  const scope = useRef({
    runtime: props.runtime,
    workspaceId: props.workspaceId,
    conversationId: props.conversationId,
    revision: 0,
  });
  if (
    scope.current.runtime !== props.runtime ||
    scope.current.workspaceId !== props.workspaceId || scope.current.conversationId !== props.conversationId
  ) {
    scope.current = {
      runtime: props.runtime,
      workspaceId: props.workspaceId,
      conversationId: props.conversationId,
      revision: scope.current.revision + 1,
    };
  }
  return (
    <RemoteBeichenConversationSession key={scope.current.revision} {...props} />
  );
}

function RemoteBeichenConversationSession({
  runtime: sourceRuntime,
  workspaceId,
  conversationId,
  readOnly = false,
  active,
  onVisibleMessages,
  visibleMessageOwnership,
}: RemoteBeichenConversationProps) {
  const runtime = useMemo<WorkspaceCapabilityRuntimePort>(() => conversationId === undefined ? sourceRuntime : {
    ...(sourceRuntime.connectionState === undefined ? {} : { connectionState: sourceRuntime.connectionState }),
    async invoke(request) {
      if (request.workspace_id !== workspaceId || request.content_id !== "framework.beichen") throw new Error("Framework conversation scope mismatch");
      if (request.action === "framework.profile") return sourceRuntime.invoke(request);
      const result = await sourceRuntime.invoke({ ...request, arguments: { ...request.arguments, conversation_id: conversationId } });
      const data = result.data as { messages?: { session_id?: string }[] } | null;
      if (data?.messages?.some((message) => message.session_id !== undefined && message.session_id !== conversationId)) throw new Error("Framework conversation response scope mismatch");
      return result;
    },
  }, [sourceRuntime, workspaceId, conversationId]);
  const [profile, setProfile] = useState<FrameworkProfile | null>(null);
  const profileRef = useRef<FrameworkProfile | null>(null);
  const [messages, setMessages] = useState<FrameworkMessage[]>([]);
  const [runs, setRuns] = useState<ReadonlyArray<FrameworkRun> | undefined>(
    undefined,
  );
  const runsRef = useRef(runs);
  runsRef.current = runs;
  const [cursor, setCursor] = useState<number | null>(null);
  const historyLoaded = useRef(false);
  const historyAnchor = useRef<string | null>(null);
  const durableOutputPrefixes = useRef(new Set<string>());
  const {
    draft,
    setDraft,
    sending,
    authority: composerAuthority,
    commitRevision,
  } = useConversationComposer(sourceRuntime, workspaceId, conversationId === undefined ? "framework.beichen" : `framework.beichen:${conversationId}`);
  const [busy, setBusy] = useState(false);
  const markdownInput = useConversationMarkdownInput({
    scopeKey: JSON.stringify([workspaceId, conversationId]),
    draft,
    setDraft,
    disabled: !active || readOnly || busy || sending || !profile?.enabled,
  });
  const [error, setError] = useState<string | null>(null);
  const mounted = useRef(true);
  const refreshInFlight = useRef<Promise<void> | null>(null);
  const busyRef = useRef(false);
  const presentedMessages = useMemo(
    () =>
      presentFrameworkOutputs(
        messages,
        (message) => message.text,
        (message) => message.role === "assistant",
        (message) => message.session_id === undefined
          ? JSON.stringify([null, message.message_id])
          : JSON.stringify([message.session_id]),
      ),
    [messages],
  );
  const runsByRequest = useMemo(() => {
    const result = new Map<string, FrameworkRun[]>();
    for (const run of runs ?? []) {
      const group = result.get(run.request_id) ?? [];
      group.push(run);
      result.set(run.request_id, group);
    }
    return result;
  }, [runs]);
  const questionRows = useMemo(() => presentedMessages.map(({ message, segments, text, contentComplete }) => ({
    id: message.message_id, requestId: message.request_id, text, contentComplete,
    fragments: segments.flatMap(segment => segment.content?.parts.map(part => part.kind === "text" ? part.text : null) ?? [segment.text]),
    assistant: segments.every(segment => segment.role === "assistant"),
  })), [presentedMessages]);
  const unattachedRuns = useMemo(() => {
    const requests = new Set(
      messages
        .filter((message) => message.role === "user")
        .map((message) => message.request_id),
    );
    return (runs ?? []).filter((run) => !requests.has(run.request_id));
  }, [messages, runs]);
  const visibleConversation = useMemo(
    () =>
      onVisibleMessages === undefined
        ? undefined
        : projectVisibleRemoteBeichenConversation({
            active: active && profile?.enabled === true,
            workspaceId,
            ownership: visibleMessageOwnership,
            assistantName: profile?.display_name ?? "北辰",
            messages: presentedMessages.map(({ message, text }) => ({
              ...message,
              text,
            })),
          }),
    [
      active,
      presentedMessages,
      onVisibleMessages,
      profile?.enabled,
      profile?.display_name,
      visibleMessageOwnership,
      workspaceId,
    ],
  );
  useVisibleConversationObserver(onVisibleMessages, visibleConversation);
  const refresh = useCallback((): Promise<void> => {
    if (refreshInFlight.current !== null) return refreshInFlight.current;
    let tracked: Promise<void>;
    tracked = (async () => {
      try {
        const next = await readFrameworkProfile(
          runtime,
          workspaceId,
          false,
          profileRef.current,
        );
        if (!mounted.current) return;
        if (next.enabled) {
          const history = await readConversationHistoryWindow(
            historyAnchor.current,
            async (before) => {
              const page = await readFrameworkContentMessages(
                runtime,
                workspaceId,
                before,
              );
              return { ...page, nextCursor: page.next_cursor };
            },
            frameworkMessageKey,
            () => mounted.current,
            (items) =>
              needsEarlierFrameworkOutput(items, durableOutputPrefixes.current),
          );
          if (history === null || !mounted.current) return;
          const runWindow = await readFrameworkRunWindow<FrameworkMessagePage>(
            history.latestPage,
            (runCursor, requestIds) =>
              readFrameworkContentMessages(
                runtime,
                workspaceId,
                null,
                runCursor,
                requestIds,
              ),
            () => mounted.current,
          );
          if (runWindow === null || !mounted.current) return;
          for (const message of history.messages) {
            if (
              message.response_id !== undefined &&
              message.response_ordinal === 0
            )
              durableOutputPrefixes.current.add(message.response_id);
          }
          setMessages((current) =>
            mergeFrameworkMessages(current, history.messages),
          );
          historyAnchor.current = history.anchorKey;
          if (runWindow.stateError === null) {
            runsRef.current = runWindow.runs;
            setRuns(runWindow.runs);
          }
          if (!historyLoaded.current) {
            historyLoaded.current = true;
            setCursor(history.oldestPage.next_cursor);
          }
          if (runWindow.stateError !== null) {
            if (!frameworkConversationReadDeferred(runWindow.stateError))
              setError(runWindow.stateError);
            profileRef.current = next;
            setProfile(next);
            return;
          }
        }
        profileRef.current = next;
        setProfile(next);
        setError(null);
      } catch (cause) {
        if (mounted.current && !frameworkConversationReadDeferred(cause))
          setError(frameworkConversationError(cause, "远端的北辰中枢（AI）暂时不可用"));
      }
    })().finally(() => {
      if (refreshInFlight.current === tracked) refreshInFlight.current = null;
    });
    refreshInFlight.current = tracked;
    return tracked;
  }, [runtime, workspaceId]);
  useEffect(() => {
    mounted.current = true;
    return () => {
      mounted.current = false;
    };
  }, []);
  useEffect(() => {
    const poller = createCompletionDrivenPoller(
      refresh,
      8_000,
      undefined,
      runtime.connectionState?.polling(workspaceId),
    );
    if (active) poller.start();
    return () => {
      poller.stop();
    };
  }, [active, refresh, runtime, workspaceId]);
  useEffect(() => {
    if (commitRevision > 0 && active) void refresh();
  }, [commitRevision, active, refresh]);
  async function send(event: FormEvent<HTMLFormElement>) {
    event.preventDefault();
    if (readOnly || busyRef.current || sending || !profile?.enabled || !draft.trim())
      return;
    const text = draft.trim();
    const lease = composerAuthority.beginSend();
    if (lease === null) return;
    const key = lease.keyFor(text);
    let accepted = false;
    busyRef.current = true;
    setBusy(true);
    try {
      await runtime.invoke({
        workspace_id: workspaceId,
        content_id: "framework.beichen",
        action: "framework.send",
        effect: "mutation",
        idempotency_key: key,
        arguments: { mutation_id: key, text },
      });
      accepted = true;
      if (!mounted.current) return;
      // Accepted sends release the composer; existing reads share one successor refresh.
      const pendingRefresh = refreshInFlight.current;
      if (pendingRefresh === null) void refresh();
      else
        void pendingRefresh.then(() => {
          if (mounted.current) return refresh();
        });
    } catch (cause) {
      if (mounted.current)
        setError(frameworkConversationError(cause, "消息发送失败"));
    } finally {
      busyRef.current = false;
      composerAuthority.finishSend(accepted, text, null);
      if (mounted.current) setBusy(false);
    }
  }
  async function older() {
    if (cursor === null || busyRef.current) return;
    busyRef.current = true;
    setBusy(true);
    try {
      const page = await readFrameworkContentMessages(runtime, workspaceId, cursor);
      if (!mounted.current) return;
      for (const message of page.messages) {
        if (message.response_id !== undefined && message.response_ordinal === 0)
          durableOutputPrefixes.current.add(message.response_id);
      }
      setMessages((current) => mergeFrameworkMessages(current, page.messages));
      setCursor(page.next_cursor);
    } catch (cause) {
      if (mounted.current)
        setError(frameworkConversationError(cause, "历史消息读取失败"));
    } finally {
      busyRef.current = false;
      if (mounted.current) setBusy(false);
    }
  }
  async function performRunAction(
    run: FrameworkRun,
    answer: FrameworkInteractionAnswer | null,
    _lease: RemoteMutationKeyLease,
  ): Promise<void> {
    const lease = composerAuthority.beginSend();
    if (lease === null) throw new Error("当前对话已有提交正在处理中。");
    let accepted = false;
    try {
      if (
        !mounted.current ||
        runsRef.current?.find((item) => item.run_id === run.run_id)
          ?.run_handle !== run.run_handle
      )
        throw new Error("请求状态已更新，请刷新后重试。");
      if (answer === null)
        await cancelFrameworkRun(runtime, workspaceId, run, lease);
      else
        await respondFrameworkInteraction(
          runtime,
          workspaceId,
          run,
          answer,
          lease,
        );
      accepted = true;
      if (!mounted.current) return;
      await refreshInFlight.current;
      await refresh();
    } catch (cause) {
      if (mounted.current)
        setError(frameworkConversationError(cause, "本次请求操作失败"));
      throw cause;
    } finally {
      composerAuthority.finishMutation(accepted);
    }
  }
  const runHandlers = {
    onRespond: (
      run: FrameworkRun,
      answer: FrameworkInteractionAnswer,
      lease: RemoteMutationKeyLease,
    ) => performRunAction(run, answer, lease),
    onCancel: (run: FrameworkRun, lease: RemoteMutationKeyLease) =>
      performRunAction(run, null, lease),
  };
  return (
    <section
      className="conversation-module conversation-module--remote conversation-module__chat"
      data-managed={conversationId !== undefined}
      aria-label="远端的北辰中枢（AI）对话"
    >
      {conversationId === undefined && <header className="conversation-module__chat-header">
        <span className="conversation-module__avatar" aria-hidden="true">
          {profile?.avatar_data_url ? (
            <img
              className="conversation-module__contact-avatar"
              src={profile.avatar_data_url}
              alt=""
            />
          ) : (
            <Bot size={22} />
          )}
        </span>
        <h2>{profile?.display_name ?? "北辰中枢（AI）"}</h2>
        <button
          type="button"
          aria-label="刷新远端对话"
          title="刷新"
          onClick={() => void refresh()}
        >
          <RefreshCw size={16} />
        </button>
      </header>}
      <div className="conversation-module__messages" aria-live="polite">
        {error === null ? null : <p role="alert">{error}</p>}
        {conversationId !== undefined && profile === null && error === null ? <p role="status">正在读取会话</p> : null}
        {conversationId !== undefined && historyLoaded.current && messages.length === 0 ? <p>暂无消息</p> : null}
        {profile?.enabled === false ? <p>此设备未开启北辰中枢（AI）对话。</p> : null}
        {historyLoaded.current && runs === undefined ? (
          <p role="status">远端版本尚未提供请求状态与交互回应。</p>
        ) : null}
        {cursor === null ? null : (
          <button
            type="button"
            disabled={busy || sending}
            onClick={() => void older()}
          >
            查看更早消息
          </button>
        )}
        {presentedMessages.map(({ message, text, responseId, segments, ...delivery }) => {
          return <article
            className="conversation-module__message"
            data-self={message.role === "user"}
            data-assistant={message.role === "assistant"}
            key={
              responseId === null
                ? frameworkMessageKey(message)
                : JSON.stringify([message.session_id ?? null, responseId, message.session_id === undefined ? message.message_id : null])
            }
          >
            <ConversationMessageAuthor
              identityKey={JSON.stringify(["framework", workspaceId, message.role])}
              displayName={message.role === "user" ? "我" : (profile?.display_name ?? "北辰中枢（AI）")}
              avatarDataUrl={message.role === "assistant" && profile?.enabled === true ? profile.avatar_data_url : null}
              createdAtMs={message.created_at_unix_ms}
            />
            <ConversationMessageContent workspaceId={workspaceId} scope="framework" assistant={message.role === "assistant"}
              contentComplete={delivery.contentComplete} segments={segments.map((segment) => ({
                content: segment.content,
                legacyText: segment.text,
                conversationId: segment.session_id ?? "",
                messageId: segment.message_id,
                sourceReady: active && profile?.enabled === true && segment.session_id !== undefined &&
                  (conversationId === undefined || conversationId === segment.session_id),
              }))} />
            <FrameworkOutputDeliveryNotice {...delivery} />
            <footer><ConversationMessageCopy partial={!delivery.contentComplete}
              text={delivery.contentComplete ? text : segments.map((segment) => segment.text).join("\n")} /></footer>
            {(message.role === "user" && message.request_id !== undefined
              ? (runsByRequest.get(message.request_id) ?? [])
              : []
            ).map((run) => (
              <FrameworkRunControls
                key={`${run.run_id}:${run.interaction?.interaction_id ?? "none"}`}
                run={run}
                questionVisible={frameworkQuestionVisible(run, questionRows)}
                {...runHandlers}
              />
            ))}
          </article>;
        })}
        {unattachedRuns.map((run) => (
          <FrameworkRunControls
            key={`${run.run_id}:${run.interaction?.interaction_id ?? "none"}`}
            run={run}
            questionVisible={frameworkQuestionVisible(run, questionRows)}
            {...runHandlers}
          />
        ))}
      </div>
      {!readOnly && <form
        className="conversation-module__composer"
        onSubmit={(event) => void send(event)}
      >
        <div className="conversation-module__composer-toolbar" role="toolbar" aria-label="消息工具">
          <ConversationMarkdownTools key={markdownInput.scopeKey} {...markdownInput.tools} />
          <button type="button" className="conversation-module__composer-button" disabled
            aria-label="添加附件" title="此远端的北辰中枢（AI）对话暂不支持附件">
            <Paperclip size={16} aria-hidden="true" />
          </button>
          <button type="button" className="conversation-module__composer-button" disabled
            aria-label="表情包" title="此远端的北辰中枢（AI）对话暂不支持表情包">
            <Smile size={16} aria-hidden="true" />
          </button>
          <button type="button" className="conversation-module__composer-button" disabled
            aria-label="语音输入" title="语音输入仅限与本机的北辰中枢（AI）对话">
            <Mic size={16} aria-hidden="true" />
          </button>
        </div>
        <div className="conversation-module__composer-input">
          <textarea
            key={markdownInput.scopeKey}
            {...markdownInput.textarea}
            aria-label="发送给远端的北辰中枢（AI）"
            value={draft}
            maxLength={4000}
            rows={2}
            disabled={busy || sending || !profile?.enabled}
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
              disabled={busy || sending || !profile?.enabled || !draft.trim()}
              aria-label="发送"
              title="发送"
            >
              <Send size={16} />
            </button>
          </div>
        </div>
      </form>}
    </section>
  );
}
