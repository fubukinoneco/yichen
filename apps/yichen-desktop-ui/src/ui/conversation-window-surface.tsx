import type {
  ActivityContextEnvelope,
  RuntimeModeStatus,
  WorkspacePageDeclaration,
} from "../../../../.tmp/yichen-contracts/index.js";
import { ConversationSurface } from "../modules/conversation/index.js";
import type { ConversationProjectionObserver } from "../modules/conversation/projection-target.js";
import type {
  ConversationVisibleObserver,
  ConversationVisibleOwnership,
} from "../modules/conversation/visible-conversation.js";
import type { AuthenticatedServerRuntimeBundle } from "../platform/authenticated-server-runtime-bundle.js";
import {
  type AiConversationBindings,
  AiConversationSurface,
} from "./ai-floating-layer.js";

export type ConversationWindowSurfaceProps = Readonly<{
  presentation?: "split" | "contacts";
  active?: boolean;
  aiConversation: AiConversationBindings;
  aiActivityContext: ActivityContextEnvelope;
  modeStatus: RuntimeModeStatus;
  serverRuntimes: AuthenticatedServerRuntimeBundle;
  workspacePage: WorkspacePageDeclaration;
  onVisibleMessages?: ConversationVisibleObserver | undefined;
  visibleMessageOwnership?: ConversationVisibleOwnership | undefined;
  onProjectionTarget?: ConversationProjectionObserver | undefined;
}>;

export function ConversationWindowSurface({
  active = true,
  presentation = "split",
  aiConversation,
  aiActivityContext,
  modeStatus,
  serverRuntimes,
  workspacePage,
  onVisibleMessages,
  visibleMessageOwnership,
  onProjectionTarget,
}: ConversationWindowSurfaceProps) {
  return (
    <ConversationSurface
      active={active}
      presentation={presentation}
      onVisibleMessages={onVisibleMessages}
      visibleMessageOwnership={visibleMessageOwnership}
      onProjectionTarget={onProjectionTarget}
      serverRuntimes={serverRuntimes}
      assistantName={aiConversation.state.assistantName}
      assistantAvatar={aiConversation.state.assistantAvatar}
      onRefreshAiAppearance={aiConversation.onRefreshAppearance}
      beichenConversation={(conversationActive) => (
        <AiConversationSurface
          {...aiConversation}
          active={conversationActive}
          activityContext={aiActivityContext}
          onVisibleMessages={onVisibleMessages}
          visibleConversationContext={{
            workspaceId: workspacePage.workspace_id,
            ownership: visibleMessageOwnership,
          }}
        />
      )}
      beichenEnabled={
        modeStatus.capability_policy.personal_beichen &&
        workspacePage.kind === "local_personal"
      }
      workspacePage={workspacePage}
    />
  );
}
