import type { WorkspaceCapabilityRuntimePort } from "../../platform/remote-capability-runtime.js";
import type { PersonalConversationRuntimePort } from "../../platform/personal-conversation-runtime.js";

/** Metadata only. Transcript/history can never enter the live speech port. */
export type ConversationProjectionTarget =
  | Readonly<{ kind: "native"; workspaceId: string; conversationId: string }>
  | Readonly<{
      kind: "personal";
      workspaceId: string;
      conversationId?: string;
      runtime: WorkspaceCapabilityRuntimePort;
    }>
  | Readonly<{
      kind: "personal-thread";
      workspaceId: string;
      conversationId: string;
      runtime: PersonalConversationRuntimePort;
    }>
  | Readonly<{
      kind: "server";
      workspaceId: string;
      conversationId: string;
      runtime: WorkspaceCapabilityRuntimePort;
    }>;

export type ConversationProjectionObserver = (
  target: ConversationProjectionTarget | null,
) => void;
