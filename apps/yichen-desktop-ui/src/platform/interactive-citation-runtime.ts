import { conversationWebAddress } from "./conversation-desktop-targets.js";
import type { InteractiveConversationRef, InteractiveTurnRef } from "./interactive-conversation-runtime.js";

type Invoke = <Request>(native: string, operation: string, request: Request) => Promise<unknown>;

export type InteractiveCitationAnchor = InteractiveTurnRef & Readonly<{
  item_id: string; terminal_event_id: string; text_sha256: string;
}>;
export type InteractiveCitation = Readonly<{ anchor: number; source_ref: string; url: string }>;
export type InteractiveCitationRuntime = Readonly<{
  list: (scope: InteractiveConversationRef, anchors: readonly InteractiveCitationAnchor[]) => Promise<readonly InteractiveCitation[]>;
}>;

export const interactiveCitationAnchorLimit = 96;
const citationsPerAnchor = 16;
const idPattern = /^[0-9a-f]{32}$/u;
const sha256Pattern = /^[0-9a-f]{64}$/u;
const sourcePattern = /^web-source:[0-9a-f]{64}$/u;
const encoder = new TextEncoder();

function id(value: string): boolean {
  return value.length === 32 && idPattern.test(value);
}

function record(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}

function exactCitationUrl(value: string): boolean {
  if (!value.startsWith("https://") || value.length > 2_048 || /[?#]/u.test(value) ||
      encoder.encode(value).length > 2_048 || conversationWebAddress(value) !== value) return false;
  const parsed = new URL(value);
  const host = parsed.hostname.replace(/\.+$/u, "");
  return parsed.port === "" && host !== "localhost" && !host.endsWith(".localhost");
}

export async function interactiveCitationTextDigest(text: string): Promise<string> {
  const digest = await crypto.subtle.digest("SHA-256", encoder.encode(text));
  return Array.from(new Uint8Array(digest), (byte) => byte.toString(16).padStart(2, "0")).join("");
}

export function createInteractiveCitationRuntime(invoke: Invoke): InteractiveCitationRuntime {
  return {
    async list({ project_id, conversation_id }, anchors) {
      if (anchors.length === 0) return [];
      if (!id(project_id) || !id(conversation_id) || anchors.length > interactiveCitationAnchorLimit ||
          anchors.some((a) => !id(a.turn_id) || !id(a.turn_epoch) || !id(a.item_id) || !id(a.terminal_event_id) ||
            a.text_sha256.length !== 64 || !sha256Pattern.test(a.text_sha256))) {
        throw new Error("conversation.framework.citation_request_invalid");
      }
      const response = await invoke("conversation_framework_citations_list", "conversation.framework.citations.list",
        { project_id, conversation_id, anchors });
      if (!record(response) || Object.keys(response).length !== 1 || !Array.isArray(response.citations) ||
          response.citations.length > anchors.length * citationsPerAnchor) {
        throw new Error("conversation.framework.citation_list_invalid");
      }
      const sources = new Map<number, Set<string>>();
      return response.citations.map((row: unknown) => {
        if (!record(row) || Object.keys(row).length !== 3 || typeof row.anchor !== "number" ||
            !Number.isSafeInteger(row.anchor) || row.anchor < 0 || row.anchor >= anchors.length ||
            typeof row.source_ref !== "string" || row.source_ref.length !== 75 || !sourcePattern.test(row.source_ref) ||
            typeof row.url !== "string" || !exactCitationUrl(row.url)) {
          throw new Error("conversation.framework.citation_list_invalid");
        }
        const seen = sources.get(row.anchor) ?? new Set<string>();
        if (seen.has(row.source_ref) || seen.size >= citationsPerAnchor) {
          throw new Error("conversation.framework.citation_list_invalid");
        }
        seen.add(row.source_ref);
        sources.set(row.anchor, seen);
        return { anchor: row.anchor, source_ref: row.source_ref, url: row.url };
      });
    },
  };
}
