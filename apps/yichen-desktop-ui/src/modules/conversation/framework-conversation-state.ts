import type {
  FrameworkOutputDeliveryStatus,
  FrameworkOutputMetadata,
  FrameworkRun,
} from "../../platform/framework-conversation-runtime.js";
import { containsInteractionQuestion, interactionQuestionText } from "../../ai/conversation-interaction-text.js";

export function frameworkQuestionVisible(run: FrameworkRun, rows: ReadonlyArray<Readonly<{
  id: string;
  requestId?: string | undefined;
  assistant: boolean;
  text: string;
  contentComplete: boolean;
  fragments?: ReadonlyArray<string | null>;
}>>): boolean {
  const interaction = run.interaction;
  if (interaction === null) return false;
  const anchor = rows.findIndex(row => !row.assistant && (row.id === run.request_id || row.requestId === run.request_id));
  if (anchor < 0) return false;
  const question = interactionQuestionText(interaction);
  return rows.slice(anchor + 1).some(row => {
    if (!row.assistant || !row.contentComplete) return false;
    if (containsInteractionQuestion(row.text, interaction)) return true;
    // Rich text supplies real paragraph boundaries; a long question may span adjacent chunks.
    const fragments = row.fragments ?? [];
    return fragments.some((fragment, index) => {
      if (fragment === null) return false;
      if (containsInteractionQuestion(fragment, interaction)) return true;
      if (!fragment || !question.startsWith(fragment)) return false;
      let content = fragment;
      for (let next = index + 1; next < fragments.length && content.length < question.length; next += 1) {
        const continuation = fragments[next];
        if (continuation === null || continuation === undefined) break;
        content += continuation;
      }
      return containsInteractionQuestion(content, interaction);
    });
  });
}

export type FrameworkOutputDeliveryState = Readonly<{
  complete: boolean;
  contentComplete: boolean;
  deliveryStatus: FrameworkOutputDeliveryStatus | null;
  errorCode: string | null;
}>;

export function needsEarlierFrameworkOutput(
  messages: ReadonlyArray<FrameworkOutputMetadata>,
  durablePrefixes?: ReadonlySet<string>,
): boolean {
  const firstOrdinals = new Map<string, number>();
  for (const message of messages) {
    if (
      message.response_id === undefined ||
      message.response_ordinal === undefined
    )
      continue;
    if (durablePrefixes?.has(message.response_id)) continue;
    firstOrdinals.set(
      message.response_id,
      Math.min(
        firstOrdinals.get(message.response_id) ?? message.response_ordinal,
        message.response_ordinal,
      ),
    );
  }
  return [...firstOrdinals.values()].some((ordinal) => ordinal > 0);
}

export function presentFrameworkOutputs<
  Message extends FrameworkOutputMetadata,
>(
  messages: ReadonlyArray<Message>,
  text: (message: Message) => string,
  isOutput: (message: Message) => boolean,
): ReadonlyArray<
  FrameworkOutputDeliveryState &
    Readonly<{
      message: Message;
      segments: ReadonlyArray<Message>;
      text: string;
      responseId: string | null;
    }>
> {
  const result: Array<{
    message: Message;
    segments: ReadonlyArray<Message>;
    text: string;
    responseId: string | null;
    complete: boolean;
    contentComplete: boolean;
    deliveryStatus: FrameworkOutputDeliveryStatus | null;
    errorCode: string | null;
  }> = [];
  const groups = new Map<
    string,
    {
      entry: (typeof result)[number];
      segments: Map<number, Message>;
      count: number;
      consistent: boolean;
      deliveryStates: Map<
        FrameworkOutputDeliveryStatus | undefined,
        string | null
      >;
    }
  >();
  for (const message of messages) {
    if (
      !isOutput(message) ||
      message.response_id === undefined ||
      message.response_ordinal === undefined ||
      message.response_segment_count === undefined
    ) {
      result.push({
        message,
        segments: [message],
        text: text(message),
        responseId: null,
        complete: true,
        contentComplete: true,
        deliveryStatus: null,
        errorCode: null,
      });
      continue;
    }
    let group = groups.get(message.response_id);
    if (group === undefined) {
      const entry: (typeof result)[number] = {
        message,
        segments: [],
        text: "",
        responseId: message.response_id,
        complete: false,
        contentComplete: false,
        deliveryStatus: null,
        errorCode: null,
      };
      result.push(entry);
      group = {
        entry,
        segments: new Map(),
        count: message.response_segment_count,
        consistent: true,
        deliveryStates: new Map(),
      };
      groups.set(message.response_id, group);
    }
    if (message.response_ordinal === 0) group.entry.message = message;
    group.consistent &&= group.count === message.response_segment_count;
    group.segments.set(message.response_ordinal, message);
    const status = message.response_delivery_status;
    group.deliveryStates.set(
      status,
      group.deliveryStates.get(status) ?? message.response_error_code ?? null,
    );
  }
  for (const group of groups.values()) {
    const segments = [...group.segments.entries()].sort(
      ([left], [right]) => left - right,
    );
    group.entry.segments = segments.map(([, value]) => value);
    group.entry.text = group.entry.segments.map(text).join("");
    group.entry.contentComplete =
      group.consistent &&
      segments.length === group.count &&
      segments.every(([ordinal], index) => ordinal === index);
    group.entry.deliveryStatus = group.deliveryStates.has(
      "publication_uncertain",
    )
      ? "publication_uncertain"
      : group.deliveryStates.has("failed")
        ? "failed"
        : group.deliveryStates.size === 1 &&
            group.deliveryStates.has("delivered")
          ? "delivered"
          : null;
    group.entry.errorCode =
      group.deliveryStates.get(group.entry.deliveryStatus ?? undefined) ?? null;
    group.entry.complete =
      group.entry.contentComplete && group.entry.deliveryStatus === "delivered";
  }
  return result;
}

export function frameworkRunCanCancel(run: FrameworkRun): boolean {
  return (
    !run.terminal &&
    (run.status === "queued" ||
      run.status === "running" ||
      run.status === "waiting_for_input" ||
      run.status === "waiting_for_confirmation")
  );
}

export function frameworkRunStatusLabel(run: FrameworkRun): string {
  if (run.delivery_status === "publication_uncertain") return "回复送达未确认";
  if (run.delivery_status === "failed") return "回复送达失败";
  if (run.status === "completed" && !run.terminal) return "回复正在送达";
  const labels: Readonly<Record<FrameworkRun["status"], string>> = {
    queued: "等待处理",
    running: "正在处理",
    waiting_for_input: "等待补充信息",
    waiting_for_confirmation: "等待确认",
    completed: "已完成",
    failed: "处理失败",
    cancelled: "已取消",
    timed_out: "处理超时",
  };
  return labels[run.status];
}
