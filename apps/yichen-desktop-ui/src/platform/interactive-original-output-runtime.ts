import type { InteractiveConversationRef } from "./interactive-conversation-runtime.js";

type Invoke = <Request>(native: string, operation: string, request: Request) => Promise<unknown>;

export type InteractiveOutputAnchor = Readonly<{ kind: "message" | "tool"; turn_id: string; turn_epoch: string; item_id: string }>;
export type InteractiveOriginalOutput = Readonly<{ id: string; name: string; size: number; delivery: boolean; anchor: number }>;
export type InteractiveOriginalOutputRuntime = Readonly<{
  list: (scope: InteractiveConversationRef, anchors: readonly InteractiveOutputAnchor[]) => Promise<readonly InteractiveOriginalOutput[]>;
  reveal: (scope: InteractiveConversationRef, id: string) => Promise<void>;
  open?: (scope: InteractiveConversationRef, id: string) => Promise<void>;
}>;

const idPattern = /^[0-9a-f]{32}$/u;
const unsafeLabel = /[/\\:\u0000-\u001f\u007f-\u009f\u202a-\u202e\u2066-\u2069]/u;
function record(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}

export function createInteractiveOriginalOutputRuntime(invoke: Invoke): InteractiveOriginalOutputRuntime {
  const action = (verb: "open" | "reveal") => async ({ project_id, conversation_id }: InteractiveConversationRef, output_ref: string) => {
    if (!idPattern.test(output_ref)) throw new Error("conversation.framework.engineering_original_request_invalid");
    const response = await invoke(`conversation_framework_engineering_original_${verb}`, `conversation.framework.engineering.original.${verb}`,
      { project_id, conversation_id, output_ref });
    if (!record(response) || Object.keys(response).length !== 1 || response.status !== "dispatched") {
      throw new Error(`conversation.framework.engineering_original_${verb}_unknown`);
    }
  };
  return {
    async list({ project_id, conversation_id }, anchors) {
      if (anchors.length > 96 || anchors.some(a => !idPattern.test(a.turn_id) || !idPattern.test(a.turn_epoch) || !idPattern.test(a.item_id))) {
        throw new Error("conversation.framework.engineering_original_request_invalid");
      }
      const response = await invoke("conversation_framework_engineering_originals_list", "conversation.framework.engineering.originals.list", { project_id, conversation_id, anchors });
      if (!record(response) || Object.keys(response).length !== 1 || !Array.isArray(response.outputs) || response.outputs.length > anchors.length * 16) {
        throw new Error("conversation.framework.engineering_original_list_invalid");
      }
      const seen = new Set<string>();
      return response.outputs.map((row: unknown) => {
        if (!record(row) || Object.keys(row).length !== 5 || typeof row.anchor !== "number" || !Number.isSafeInteger(row.anchor) || row.anchor < 0 || row.anchor >= anchors.length ||
            typeof row.delivery !== "boolean" || (row.delivery && anchors[row.anchor]?.kind !== "message") ||
            typeof row.output_ref !== "string" || !idPattern.test(row.output_ref) || seen.has(row.anchor + "/" + row.output_ref) ||
            typeof row.display_name !== "string" || row.display_name.trim() === "" || row.display_name.length > 255 || unsafeLabel.test(row.display_name) ||
            typeof row.size_bytes !== "number" || !Number.isSafeInteger(row.size_bytes) || row.size_bytes < 0 || row.size_bytes > 10 * 1024 * 1024) {
          throw new Error("conversation.framework.engineering_original_list_invalid");
        }
        seen.add(row.anchor + "/" + row.output_ref);
        return { id: row.output_ref, name: row.display_name, size: row.size_bytes, delivery: row.delivery, anchor: row.anchor };
      });
    },
    reveal: action("reveal"),
    open: action("open"),
  };
}
