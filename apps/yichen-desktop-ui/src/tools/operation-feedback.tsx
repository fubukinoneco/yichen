import { AlertCircle, Inbox } from "lucide-react";
import type {
  ErrorEnvelope,
  FieldError,
  TaskEnvelope,
  YichenToolConfirmationRequest,
} from "../../../../.tmp/yichen-contracts/index.js";
import type { ConfirmationViewModel } from "../core/confirmation-view.js";
import { resolveSafeMessage } from "../core/error-message.js";
import { effectAttributes } from "../design/effects.js";

export type MessageResolver = (messageKey: string) => string;

export function confirmationViewFromRequest(
  request: YichenToolConfirmationRequest,
): ConfirmationViewModel {
  if (request.risk === "routine") {
    throw new Error("Routine operations must not open a confirmation layer.");
  }
  return {
    binding: request.binding,
    risk: request.risk,
    title: request.title,
    summary: request.summary,
    details: request.details,
    confirmLabel: "确认",
    cancelLabel: "取消",
  };
}

export function FormFieldErrors({
  errors,
  resolveMessage,
}: Readonly<{
  errors: ReadonlyArray<FieldError>;
  resolveMessage: MessageResolver;
}>) {
  if (errors.length === 0) return null;
  return (
    <section className="standard-form-errors" role="alert" aria-live="polite">
      <h3>请检查以下内容</h3>
      <ul>
        {errors.map((error) => (
          <li id={fieldErrorId(error.path)} key={`${error.path}:${error.code}`}>
            <a href={`#${fieldControlId(error.path)}`}>
              {resolveSafeMessage(error.message_key, resolveMessage)}
            </a>
          </li>
        ))}
      </ul>
    </section>
  );
}

export function fieldErrorId(path: string): string {
  return `field-error-${normalizeDomId(path)}`;
}

export function fieldControlId(path: string): string {
  return `field-control-${normalizeDomId(path)}`;
}

export function EmptyState({
  title,
  detail,
}: Readonly<{ title: string; detail?: string }>) {
  return (
    <div className="standard-empty-state" role="status">
      <Inbox aria-hidden="true" size={24} />
      <strong>{title}</strong>
      {detail === undefined ? null : <span>{detail}</span>}
    </div>
  );
}

export function ErrorState({
  error,
  resolveMessage,
  onRetry,
}: Readonly<{
  error: ErrorEnvelope;
  resolveMessage: MessageResolver;
  onRetry?: () => void;
}>) {
  const canRetry = error.retryability !== "never" && onRetry !== undefined;
  return (
    <div
      className="standard-error-state"
      role="alert"
      data-severity={error.severity}
    >
      <AlertCircle aria-hidden="true" size={20} />
      <span>{resolveSafeMessage(error.message_key, resolveMessage)}</span>
      {canRetry ? (
        <button
          type="button"
          onClick={onRetry}
          {...effectAttributes("press_feedback")}
        >
          重试
        </button>
      ) : null}
    </div>
  );
}

export function TaskProgressView({
  task,
  resolveMessage,
  onRetry,
}: Readonly<{
  task: TaskEnvelope<unknown>;
  resolveMessage: MessageResolver;
  onRetry?: () => void;
}>) {
  const progress = task.progress;
  const total = progress?.total_units;
  return (
    <section className="standard-task-progress" data-state={task.state}>
      <header>
        <strong>{taskStateLabel(task.state)}</strong>
        {progress?.message_key === null ||
        progress?.message_key === undefined ? null : (
          <span>
            {resolveSafeMessage(progress.message_key, resolveMessage)}
          </span>
        )}
      </header>
      {progress === null || progress === undefined ? null : total === null ||
        total === undefined ? (
        <progress aria-label="任务处理中" />
      ) : (
        <progress
          aria-label="任务进度"
          max={total}
          value={progress.completed_units}
        />
      )}
      {task.state === "failed" &&
      task.error !== null &&
      task.error !== undefined ? (
        <ErrorState
          error={task.error}
          resolveMessage={resolveMessage}
          {...(onRetry === undefined ? {} : { onRetry })}
        />
      ) : null}
    </section>
  );
}

function taskStateLabel(state: TaskEnvelope<unknown>["state"]): string {
  return {
    queued: "等待处理",
    running: "正在处理",
    paused: "已暂停",
    succeeded: "已完成",
    failed: "处理失败",
    cancelled: "已取消",
    interrupted: "已中断",
  }[state];
}

function normalizeDomId(value: string): string {
  return value.replace(/[^a-zA-Z0-9_-]/g, "-");
}
