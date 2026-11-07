import { useReducer, useState } from "react";
import { createRoot } from "react-dom/client";
import {
  type AiFloatingAction,
  aiFloatingReducer,
  initialAiFloatingState,
} from "../../src/ai/ai-floating-state.js";
import { createConversationVisibilityRegistry } from "../../src/ai/conversation-view-visibility.js";
import { useApplicationStyleSheet } from "../../src/design/application-style.js";
import { AiConversationSurface } from "../../src/ui/ai-floating-layer.js";

declare global {
  interface Window {
    conversationTest: {
      dispatch: (action: AiFloatingAction) => void;
      setActive: (active: boolean) => void;
      visibleScopes: ReadonlyArray<string>;
    };
  }
}

const activityContext = {
  projection: {
    schema_version: 1 as const,
    surface: {
      kind: "full_page" as const,
      surface_id: "isolated:conversation",
      title: "Conversation verification",
    },
    workspace: null,
    component: null,
    selection: null,
    available_capabilities: [],
    fields: [],
  },
  authorized_objects: [],
};

const registry = createConversationVisibilityRegistry((scopes) => {
  window.conversationTest.visibleScopes = [...scopes];
});
const registerVisible = (scope: string) => registry.acquire(scope);
const noop = async () => {};

function Fixture() {
  useApplicationStyleSheet();
  const [state, dispatch] = useReducer(aiFloatingReducer, {
    ...initialAiFloatingState,
    historyScope: "owner",
    activeSessionId: "desktop-conversation",
    conversationView: "conversation" as const,
    messagesCursor: 1,
  });
  const [active, setActive] = useState(true);
  window.conversationTest = {
    dispatch,
    setActive,
    visibleScopes: window.conversationTest?.visibleScopes ?? [],
  };
  return (
    <div style={{ height: "460px", width: "480px" }}>
      <AiConversationSurface
        active={active}
        state={state}
        activityContext={activityContext}
        dispatch={dispatch}
        onRegisterVisibleConversation={registerVisible}
        onSend={noop}
        onVoiceCaptured={noop}
        onRespondInteraction={noop}
        onLoadOlderMessages={async () => {
          dispatch({
            type: "ai.history_messages_loaded",
            sessionId: "desktop-conversation",
            prepend: true,
            nextCursor: null,
            messages: [
              {
                id: "earlier:assistant",
                requestId: "earlier",
                role: "assistant",
                attachments: [],
                blocks: [
                  { kind: "text", text: "Earlier history. ".repeat(80) },
                ],
              },
            ],
          });
        }}
        onRefreshAppearance={noop}
        onCancel={noop}
        onPickAttachments={noop}
        onDropPaths={noop}
        onRemoveAttachment={noop}
        onSaveAttachment={noop}
      />
    </div>
  );
}

const root = document.getElementById("root");
if (root === null) throw new Error("Missing test root");
createRoot(root).render(<Fixture />);
