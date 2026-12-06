import type { InteractiveConversationRef } from "./interactive-conversation-runtime.js";
import { interactiveAttachmentId } from "./interactive-attachment-runtime.js";
import { DesktopRuntimeError } from "./ipc-client.js";

export const sidebarViews = ["info", "timeline", "files", "browser"] as const;
export type SidebarView = (typeof sidebarViews)[number];
export type SidebarIntent = Readonly<{ intent_id: string }> & (
  | Readonly<{ action: "sidebar_show"; view: SidebarView }>
  | Readonly<{ action: "sidebar_hide" }>
  | Readonly<{ action: "sidebar_preview"; attachment_id: string }>
);
export type SidebarTarget = InteractiveConversationRef & Readonly<{ owner_epoch: number }>;
export type SidebarProjection = SidebarTarget & Readonly<{ projection_id: string }>;
export type SidebarDisposition = "applied" | "blocked";

export type InteractivePresentationRuntime = Readonly<{
  read: (projection: SidebarProjection) => Promise<SidebarIntent | null>;
  ack: (projection: SidebarProjection, intentId: string, state: SidebarDisposition) => Promise<void>;
  close: (projection: SidebarProjection) => Promise<void>;
}>;

type Invoke = <Request>(nativeName: string, protocolName: string, request: Request) => Promise<unknown>;
const object = (value: unknown): value is Record<string, unknown> => typeof value === "object" && value !== null && !Array.isArray(value);
function unconfirmed(): never { throw new DesktopRuntimeError("conversation.framework.presentation_response_unconfirmed", ""); }

export function checkedSidebarIntent(value: unknown, projectionId: string): SidebarIntent | null {
  if (!object(value) || value.projection_id !== projectionId || Object.keys(value).length !== 2) return unconfirmed();
  const item = value.intent;
  if (item === null) return null;
  if (!object(item) || !interactiveAttachmentId(item.intent_id)) return unconfirmed();
  const { intent_id, action } = item;
  if (action === "sidebar_hide" && Object.keys(item).length === 2) return { intent_id, action };
  if (Object.keys(item).length !== 3) return unconfirmed();
  if (action === "sidebar_show") {
    const view = sidebarViews.find((candidate) => candidate === item.view);
    if (view !== undefined) return { intent_id, action, view };
  } else if (action === "sidebar_preview" && interactiveAttachmentId(item.attachment_id)) {
    return { intent_id, action, attachment_id: item.attachment_id };
  }
  return unconfirmed();
}

export function createInteractivePresentationRuntime(invoke: Invoke): InteractivePresentationRuntime {
  const command = (verb: "read" | "ack" | "close", payload: SidebarProjection, body: object = {}) => invoke(
    `conversation_framework_presentation_${verb}`, `conversation.framework.presentation.${verb}`, { ...payload, ...body });
  const check = (value: unknown, projection: SidebarProjection) => {
    if (!object(value) || Object.keys(value).length !== 1 || value.projection_id !== projection.projection_id) unconfirmed();
  };
  return {
    async read(projection) {
      return checkedSidebarIntent(await command("read", projection), projection.projection_id);
    },
    async ack(projection, intent_id, state) {
      check(await command("ack", projection, { intent_id, state }), projection);
    },
    async close(projection) {
      check(await command("close", projection), projection);
    },
  };
}
