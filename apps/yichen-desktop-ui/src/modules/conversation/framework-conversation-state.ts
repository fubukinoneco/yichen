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

export function frameworkOutputKey<Message extends FrameworkOutputMetadata>(
  message: Message,
  sourceKey?: (message: Message) => string,
): string | undefined {
  if (message.response_id === undefined || sourceKey === undefined) return message.response_id;
  return JSON.stringify([sourceKey(message), message.response_id]);
}

export function needsEarlierFrameworkOutput<Message extends FrameworkOutputMetadata>(
  messages: ReadonlyArray<Message>,
  durablePrefixes?: ReadonlySet<string>,
  sourceKey?: (message: Message) => string,
): boolean {
  const firstOrdinals = new Map<string, number>();
  for (const message of messages) {
    const key = frameworkOutputKey(message, sourceKey);
    if (key === undefined || message.response_ordinal === undefined || durablePrefixes?.has(key)) continue;
    firstOrdinals.set(
      key,
      Math.min(
        firstOrdinals.get(key) ?? message.response_ordinal,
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
  sourceKey?: (message: Message) => string,
): ReadonlyArray<
  FrameworkOutputDeliveryState &
    Readonly<{
      message: Message;
      segments: ReadonlyArray<Message>;
      text: string;
      responseId: string | null;
    }>
> {
  type Presented = {
    message: Message;
    segments: ReadonlyArray<Message>;
    text: string;
    responseId: string | null;
    complete: boolean;
    contentComplete: boolean;
    deliveryStatus: FrameworkOutputDeliveryStatus | null;
    errorCode: string | null;
  };
  const groups = new Map<
    string,
    {
      entry: Presented;
      segments: Array<readonly [number, Message]>;
      ordinals: Set<number>;
      count: number;
      consistent: boolean;
      deliveryStates: Map<
        FrameworkOutputDeliveryStatus | undefined,
        string | null
      >;
    }
  >();
  const rowKeys: Array<string | undefined> = [];
  for (const message of messages) {
    const key = isOutput(message) && message.response_ordinal !== undefined && message.response_segment_count !== undefined
      ? frameworkOutputKey(message, sourceKey) : undefined;
    rowKeys.push(key);
    if (key === undefined || message.response_id === undefined || message.response_ordinal === undefined ||
      message.response_segment_count === undefined) continue;
    let group = groups.get(key);
    if (group === undefined) {
      const entry: Presented = {
        message,
        segments: [],
        text: "",
        responseId: message.response_id,
        complete: false,
        contentComplete: false,
        deliveryStatus: null,
        errorCode: null,
      };
      group = {
        entry,
        segments: [],
        ordinals: new Set(),
        count: message.response_segment_count,
        consistent: true,
        deliveryStates: new Map(),
      };
      groups.set(key, group);
    }
    if (message.response_ordinal === 0 && group.entry.message.response_ordinal !== 0) group.entry.message = message;
    const previousOrdinal = group.segments.at(-1)?.[0];
    group.consistent &&= group.count === message.response_segment_count && !group.ordinals.has(message.response_ordinal) &&
      (sourceKey === undefined || previousOrdinal === undefined || previousOrdinal < message.response_ordinal);
    group.ordinals.add(message.response_ordinal);
    group.segments.push([message.response_ordinal, message]);
    const status = message.response_delivery_status;
    group.deliveryStates.set(
      status,
      group.deliveryStates.get(status) ?? message.response_error_code ?? null,
    );
  }
  for (const group of groups.values()) {
    if (!group.consistent) continue;
    const segments = group.segments.sort(
      ([left], [right]) => left - right,
    );
    group.entry.segments = segments.map(([, value]) => value);
    group.entry.text = group.entry.segments.map(text).join("");
    group.entry.contentComplete =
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
  const emitted = new Set<string>();
  return messages.flatMap((message, index): Presented[] => {
    const key = rowKeys[index];
    const group = key === undefined ? undefined : groups.get(key);
    if (group === undefined || !group.consistent) {
      const standalone = group === undefined;
      return [{ message, segments: [message], text: text(message), responseId: null,
        complete: standalone, contentComplete: standalone, deliveryStatus: null, errorCode: null }];
    }
    if (emitted.has(key!)) return [];
    emitted.add(key!);
    return [group.entry];
  });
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
