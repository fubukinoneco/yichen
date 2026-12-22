import { Check, LoaderCircle, Send, Square, X } from "lucide-react";
import { useEffect, useRef, useState } from "react";
import type {
  FrameworkInteractionAnswer,
  FrameworkRun,
} from "../../platform/framework-conversation-runtime.js";
import { RemoteMutationKeyLease } from "../../platform/remote-capability-runtime.js";
import {
  frameworkRunCanCancel,
  frameworkRunStatusLabel,
} from "./framework-conversation-state.js";

export type FrameworkRunActionHandlers = Readonly<{
  onRespond: (
    run: FrameworkRun,
    answer: FrameworkInteractionAnswer,
    lease: RemoteMutationKeyLease,
  ) => Promise<void>;
  onCancel: (run: FrameworkRun, lease: RemoteMutationKeyLease) => Promise<void>;
}>;

export function FrameworkRunControls({
  run,
  questionVisible = false,
  onRespond,
  onCancel,
}: Readonly<{
  run: FrameworkRun;
  questionVisible?: boolean | undefined;
}> &
  FrameworkRunActionHandlers) {
  const [draft, setDraft] = useState("");
  const [working, setWorking] = useState(false);
  const workingRef = useRef(false);
  const [answeredKey, setAnsweredKey] = useState<string | null>(null);
  const answeredRef = useRef<string | null>(null);
  const mounted = useRef(true);
  const responseLease = useRef(new RemoteMutationKeyLease());
  const cancelLease = useRef(new RemoteMutationKeyLease());
  useEffect(() => {
    mounted.current = true;
    return () => {
      mounted.current = false;
    };
  }, []);
  const interaction =
    !run.terminal &&
    ((run.status === "waiting_for_input" &&
      run.interaction?.kind === "input") ||
      (run.status === "waiting_for_confirmation" &&
        run.interaction?.kind === "confirmation"))
      ? run.interaction
      : null;
  const interactionKey = `${run.run_id.length}:${run.run_id}${interaction?.interaction_id ?? ""}`;
  const answered = answeredKey === interactionKey;
  const active = frameworkRunCanCancel(run);
  async function respond(answer: FrameworkInteractionAnswer) {
    if (workingRef.current || interaction === null || answeredRef.current === interactionKey) return;
    const respondingKey = interactionKey;
    workingRef.current = true;
    setWorking(true);
    try {
      await onRespond(run, answer, responseLease.current);
      answeredRef.current = respondingKey;
      if (mounted.current) { setAnsweredKey(respondingKey); setDraft(""); }
    } catch {
      // The owning conversation displays the correlated operation error.
    } finally {
      workingRef.current = false;
      if (mounted.current) setWorking(false);
    }
  }
  async function cancel() {
    if (workingRef.current || !active) return;
    workingRef.current = true;
    setWorking(true);
    try {
      await onCancel(run, cancelLease.current);
    } catch {
      // No fallback to a normal message or a different request.
    } finally {
      workingRef.current = false;
      if (mounted.current) setWorking(false);
    }
  }
  return (
    <section
      className="conversation-module__run"
      aria-label="北辰中枢（AI）请求状态"
      data-terminal={run.terminal}
    >
      <header className="conversation-module__run-heading">
        <span role="status">
          {active ? (
            <LoaderCircle className="spin" size={14} aria-hidden="true" />
          ) : null}
          {answered ? "已回应" : frameworkRunStatusLabel(run)}
        </span>
        {active ? (
          <button
            type="button"
            aria-label="取消本次北辰中枢（AI）请求"
            title="取消本次请求"
            disabled={working}
            onClick={() => void cancel()}
          >
            <Square size={14} aria-hidden="true" />
          </button>
        ) : null}
      </header>
      {run.progress?.text ? (
        <p className="conversation-module__run-progress">{run.progress.text}</p>
      ) : null}
      {run.error_code === null ? null : (
        <p className="conversation-module__run-error" role="alert">
          {run.error_code === "framework.state_projection_too_large"
            ? "本次状态内容超出通信容量，未完整显示。"
            : run.error_code}
        </p>
      )}
      {interaction === null ? null : (
        <div className="conversation-module__interaction">
          {questionVisible ? null : <p>{interaction.prompt}</p>}
          {questionVisible || interaction.subject === null ? null : (
            <strong>{interaction.subject}</strong>
          )}
          {interaction.expected_format === null ? null : (
            <pre className="conversation-module__interaction-format">
              {JSON.stringify(interaction.expected_format, null, 2)}
            </pre>
          )}
          {interaction.expires_at === null ? null : (
            <time
              className="conversation-module__interaction-expiry"
              dateTime={interaction.expires_at}
            >
              截止 {new Date(interaction.expires_at).toLocaleString()}
            </time>
          )}
          {interaction.kind === "confirmation" ? (
            <div className="conversation-module__interaction-actions">
              <button
                type="button"
                disabled={working || answered}
                onClick={() =>
                  void respond({ kind: "confirmation", decision: "approve" })
                }
              >
                <Check size={15} aria-hidden="true" />
                批准
              </button>
              <button
                type="button"
                disabled={working || answered}
                onClick={() =>
                  void respond({ kind: "confirmation", decision: "reject" })
                }
              >
                <X size={15} aria-hidden="true" />
                拒绝
              </button>
            </div>
          ) : (
            <form
              className="conversation-module__interaction-input"
              onSubmit={(event) => {
                event.preventDefault();
                if (draft.trim())
                  void respond({ kind: "input", text: draft.trim() });
              }}
            >
              <textarea
                aria-label="本次请求的补充信息"
                value={draft}
                rows={2}
                disabled={working || answered}
                onChange={(event) => setDraft(event.currentTarget.value)}
              />
              <button
                type="submit"
                aria-label="提交补充信息"
                title="提交补充信息"
                disabled={working || answered || !draft.trim()}
              >
                <Send size={16} aria-hidden="true" />
              </button>
            </form>
          )}
        </div>
      )}
    </section>
  );
}
