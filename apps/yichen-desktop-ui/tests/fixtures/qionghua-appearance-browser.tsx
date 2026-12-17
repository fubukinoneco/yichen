import { useState } from "react";
import { createRoot } from "react-dom/client";
import type { RuntimeModeStatus } from "../../../../.tmp/yichen-contracts/index.js";
import { initialAiFloatingState, type AiFloatingState } from "../../src/ai/ai-floating-state.js";
import { SettingsContent } from "../../src/components/settings/settings-content.js";
import { useApplicationStyleSheet } from "../../src/design/application-style.js";
import { applyColorTheme, COLOR_THEMES, resolveColorScheme, resolveColorTheme, type ColorThemeId } from "../../src/design/color-themes.js";
import { useVisualPreferenceStyle } from "../../src/design/visual-preference-style.js";
import { InteractiveConversationProvider, InteractiveWorkbenchPage, InteractiveWorkbenchSidebar } from "../../src/modules/conversation/interactive-workbench.js";
import { interactiveConversationRuntime, type InteractiveSession } from "../../src/platform/interactive-conversation-runtime.js";
import { visualPreferencesStorage } from "../../src/platform/visual-preferences-storage.js";
import { AiConversationSurface } from "../../src/ui/ai-floating-layer.js";
import { useAuthenticatedDesktopStyleSheet } from "../../src/ui/authenticated-desktop-style.js";
import { DesktopTaskPager } from "../../src/ui/desktop-chrome.js";
import { FullPageLayer } from "../../src/ui/full-page-layer.js";
import { desktopPageDisplayName } from "../../src/windows/desktop-page-name.js";

const id = (value: number) => value.toString(16).padStart(32, "0");
const personId = "a".repeat(64);
const modeStatus: RuntimeModeStatus = {
  mode: "personal", revision: 1, capability_policy: {
    desktop_workspace: true, personal_workspace: true, workspace_client: true, personal_device_service: true,
    personal_browser: true, personal_beichen: false, circle_service: false, member_registration: false,
    server_forum: false, service_gateway: false,
  },
};
const session: InteractiveSession = {
  project_id: id(1), logical_project: true, owner_epoch: 1, permission_mode: "user_approval",
  session: { authority: "workbench", source_workspace_id: "fixture", conversation_id: id(2) }, target: { kind: "workbench" },
  title: "对话记录", state: "open", revision: 1, created_at_unix_ms: 1, updated_at_unix_ms: 1,
  capabilities: { send: true, rename: true, close: true },
};
const messages = ["梳理今天需要确认的工作项。", "有两项待确认：校对资料目录，以及核对发布前的验收记录。"].map((text, index) => ({
  sequence: index + 1, eventId: id(index + 3), kind: "item.completed" as const,
  payload: { turn_id: id(5), turn_epoch: id(6), item_id: id(index + 7), item_type: index === 0 ? "user_message" as const : "assistant_message" as const,
    ...(index === 1 ? { channel: "final_answer" as const } : {}), text, part_index: 0, complete: true },
}));
const terminal = { turn_id: id(5), turn_epoch: id(6), final_item_id: id(8), state: "completed" as const, code: null };
const history = [...messages, { sequence: 3, eventId: id(9), kind: "turn.state" as const, payload: terminal }];
const ordinaryConversation: AiFloatingState = {
  ...initialAiFloatingState,
  messages: messages.map((event, index) => ({
    id: event.eventId,
    requestId: id(12),
    role: index === 0 ? "user" : "assistant",
    blocks: [{ kind: "text", text: event.payload.text }],
    attachments: [],
  })),
};
const runtime: typeof interactiveConversationRuntime = {
  ...interactiveConversationRuntime,
  listProjects: async () => ({ projects: [], nextCursor: null }),
  listSessions: async () => ({ sessions: [session], nextCursor: null }),
  readHistory: async (_scope, _epoch, request) => {
    const startSequence = request.mode === "follow" ? request.sequence : 0;
    return { startSequence, page: { events: history.slice(startSequence), nextSequence: history.length,
      hasMore: false, tailIncomplete: false, retryAfterMs: null },
      state: { activeTurns: [], approvals: [], terminal, compacting: false, receipts: new Map() } };
  },
  modelOptions: async () => ({ default_model_option_ref: null, options: [], settings_revision: 0, catalog_revision: 0 }),
  readAgents: async () => ({ self: { agent_uid: id(10), role: "general", state: "idle", turn_id: null },
    managerUid: null, children: [], peers: [], remaining: 0, nextCursor: null }),
};
const nope = async () => false;
const unavailable = async () => { throw new Error("fixture.unavailable"); };
const noop = () => {};
const desktops = [
  ["desktop.main", "Desktop 1"],
  ["desktop.custom-a", "短名"],
  ["desktop.custom-b", "需要截断的自定义桌面"],
  ["desktop.custom-c", "Desktop 1"],
  ["desktop.custom-d", "设计校阅"],
  ["desktop.custom-e", "实验室"],
  ["desktop.custom-f", "本周计划"],
];

function Fixture() {
  useApplicationStyleSheet();
  useAuthenticatedDesktopStyleSheet();
  const [preferences, setPreferences] = useState(() => visualPreferencesStorage.load(personId));
  const [settings, setSettings] = useState(false);
  const [selectedDesktop, setSelectedDesktop] = useState("desktop.main");
  const style = useVisualPreferenceStyle(preferences, personId);
  const showOrdinaryConversation = new URLSearchParams(location.search).get("surface") === "ordinary";
  return <main className="authenticated-shell ui-next desktop-ui-v2" data-authenticated="true" data-theme={preferences.theme}
    data-color-scheme={resolveColorScheme(preferences)} data-color-theme={resolveColorTheme(preferences)} style={style}>
    {showOrdinaryConversation ? <AiConversationSurface displayOnly state={ordinaryConversation} /> :
    <div className="desktop-system" data-subpage-open={settings}>
      <InteractiveConversationProvider active={!settings} workspaceId="fixture" runtime={runtime}>
        <div className="desktop-underlay">
          <nav className="next-rail" />
          <header className="next-topbar"><button type="button" onClick={() => setSettings(true)}>打开设置</button>
            <DesktopTaskPager kind="desktops" label="桌面列表">
              {desktops.map(([key = "", title = ""]) => <button key={key} type="button" role="tab" title={desktopPageDisplayName(key, title)}
                aria-selected={selectedDesktop === key} onClick={() => setSelectedDesktop(key)}><span>{desktopPageDisplayName(key, title)}</span></button>)}
            </DesktopTaskPager>
            <select aria-label="夹具主题" value={resolveColorTheme(preferences)} onChange={(event) => {
              const theme = event.currentTarget.value as ColorThemeId;
              setPreferences((current) => applyColorTheme(current, theme));
            }}>
              {COLOR_THEMES.map((preset) => <option value={preset.id} key={preset.id}>{preset.name}</option>)}
              <option value="custom" disabled>自定义配色</option>
            </select></header>
          <aside className="system-sidebar"><InteractiveWorkbenchSidebar /></aside>
          <div className="desktop-work-area"><div className="desktop-stage" /></div>
        </div>
        <InteractiveWorkbenchPage localAvailable />
      </InteractiveConversationProvider>
      {settings ? <FullPageLayer title="设置" headerless onClose={() => setSettings(false)} showTerminal={false}>
        <SettingsContent section="appearance" personId={personId} personalWorkspaceId={id(11)} assistantName="北辰" modeStatus={modeStatus}
          visualPreferences={preferences} autostart={null} closePreference={null} modeBusy={false} autostartBusy={false}
          closePreferenceBusy={false} closePreferenceError={null} errors={{}} onChangeMode={nope} onChangeAutostart={nope}
          onChangeClosePreference={nope} onChangeVisualPreferences={(next) => {
            visualPreferencesStorage.save(personId, next);
            setPreferences(next);
          }} onLoadBeichenFrontend={unavailable}
          onRefreshAiAppearance={unavailable} onSelectSection={noop} />
      </FullPageLayer> : null}
    </div>}
  </main>;
}

createRoot(document.getElementById("root")!).render(<Fixture />);
