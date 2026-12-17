/** Durable parts stamped by the workspace that published the original rows. */
export type ConversationResponsePart = Readonly<{
  response_id: string;
  response_ordinal: number;
  response_segment_count: number;
  response_delivery_status: "delivered";
}>;

export function readConversationResponsePart(value: unknown): ConversationResponsePart | undefined {
  if (value === null || typeof value !== "object" || Array.isArray(value)) return undefined;
  const part = value as Record<string, unknown>;
  const { response_id, response_ordinal, response_segment_count, response_delivery_status } = part;
  if (typeof response_id !== "string" || !/^[0-9a-f]{32}$/.test(response_id) ||
    typeof response_segment_count !== "number" || !Number.isInteger(response_segment_count) ||
    response_segment_count < 2 || response_segment_count > 40 ||
    typeof response_ordinal !== "number" || !Number.isInteger(response_ordinal) ||
    response_ordinal < 0 || response_ordinal >= response_segment_count ||
    response_delivery_status !== "delivered") return undefined;
  return { response_id, response_ordinal, response_segment_count, response_delivery_status };
}
