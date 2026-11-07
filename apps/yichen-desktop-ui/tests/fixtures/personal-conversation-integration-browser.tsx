import { useEffect, useState } from "react";
import { createRoot } from "react-dom/client";
import type { PdiPersonalRosterV1 } from "../../../../.tmp/yichen-contracts/index.js";
import { WorkspaceMemberList } from "../../src/components/server/workspace-member-list.js";
import { PersonalConversationWorkspace } from "../../src/modules/conversation/personal-conversation.js";
import type { PersonalConversationAuthor, PersonalConversationRuntimePort } from "../../src/platform/personal-conversation-runtime.js";
import { createWorkspaceRosterRuntime } from "../../src/platform/workspace-roster-runtime.js";
import "../../src/styles.css";
import "../../src/modules/conversation/conversation-surface.css";

const localWorkspace = "a".repeat(32);
const remoteWorkspace = "b".repeat(32);
const person = "8".repeat(64);
const localDevice = "1".repeat(32);
const phoneDevice = "2".repeat(32);
const localConversation = "3".repeat(32);
const phoneConversation = "4".repeat(32);
const groupConversation = "5".repeat(32);
const publicConversation = "6".repeat(32);
const timestamp = 1_800_000_000_000;
type ReadCall = { operation: string; workspace: string; conversation?: string; cursor?: string | null };
const reads: ReadCall[] = [];
const mutations: string[] = [];
const nativeTransitions: boolean[] = [];
let nativeActive = false;
let relatedActive = false;
let nativeMounts = 0;
let projection: unknown = null;
let rosterReads = 0;
let activeRosterReads = 0;
let peakRosterReads = 0;
let holdRoster = false;
let releaseRoster: (() => void) | null = null;

function author(workspace: string, ai = false): PersonalConversationAuthor {
  return { actor_id: ai ? "7".repeat(32) : person, actor_kind: ai ? "ai" : "human",
    display_name: ai ? "设备北辰" : "工作区本人", source_device_id: workspace === localWorkspace ? localDevice : phoneDevice,
    source_workspace_id: workspace, avatar_data_url: null };
}

function read(operation: string, workspace: string, fields: Partial<ReadCall> = {}) {
  reads.push({ operation, workspace, ...fields });
}
async function forbidden(operation: string): Promise<never> {
  mutations.push(operation);
  throw new Error("Read-only integration fixture cannot mutate");
}
const group = (workspace: string) => ({ conversation_id: groupConversation,
  display_name: workspace === localWorkspace ? "协作群" : "远端协作群", creator: author(workspace),
  member_count: 2, created_at_ms: timestamp });
const runtime: PersonalConversationRuntimePort = {
  async context(workspace) {
    read("context", workspace);
    return { workspace_id: workspace, binding_fence: `fixture:${workspace}`, native_author: author(workspace), can_manage_groups: false };
  },
  async author(workspace) { read("author", workspace); return author(workspace); },
  async directory(workspace, cursor) {
    read("directory", workspace, { cursor: cursor ?? null });
    return { public_conversation_id: publicConversation, directory_revision: `directory:${workspace}`, next_cursor: null,
      contacts: [
        { actor_id: "7".repeat(32), actor_kind: "ai", display_name: "工作区本机北辰", source_device_id: localDevice,
          source_workspace_id: workspace, conversation_id: localConversation, profile_revision: "profile-1" },
        { actor_id: "9".repeat(32), actor_kind: "ai", display_name: "手机北辰", source_device_id: phoneDevice,
          source_workspace_id: remoteWorkspace, conversation_id: phoneConversation, profile_revision: "profile-1" },
      ] };
  },
  async history(workspace, conversation, cursor) {
    read("history", workspace, { conversation, cursor: cursor ?? null });
    const body = conversation === publicConversation
      ? cursor == null ? workspace === localWorkspace ? "PUBLIC_THREAD_BODY" : "REMOTE_PUBLIC_HISTORY" : "OLDER_PUBLIC_HISTORY"
      : conversation === groupConversation ? "GROUP_THREAD_BODY"
        : conversation === localConversation ? "RELATED_LOCAL_HISTORY" : "REMOTE_PHONE_THREAD_BODY";
    return { messages: [{ message_id: `${workspace}:${conversation}:${cursor ?? "new"}`, conversation_id: conversation,
      body: `${body}\nA bounded message retained in its original synthetic workspace.`,
      created_at_ms: timestamp, author: author(workspace, conversation !== publicConversation) }],
      next_cursor: conversation === publicConversation && cursor == null ? "older-public" : null };
  },
  async profile(workspace, contact) {
    read("profile", workspace);
    return { actor_id: contact.actor_id, source_device_id: contact.source_device_id,
      source_workspace_id: contact.source_workspace_id, revision: contact.profile_revision,
      display_name: contact.display_name, avatar_data_url: null };
  },
  async pending(workspace) { read("pending", workspace); return []; },
  async receipt(workspace, mutation) { read("receipt", workspace); return { status: "not_found", mutation_id: mutation }; },
  publish: () => forbidden("publish"),
  async participants(workspace) { read("participants", workspace); return { participants: [], directory_revision: "participants-1", next_cursor: null }; },
  async groups(workspace) { read("groups", workspace); return { groups: [group(workspace)], directory_revision: "groups-1", next_cursor: null }; },
  async groupMembers(workspace, conversation) { read("groupMembers", workspace); return {
    conversation_id: conversation, creator: author(workspace), participants: [], next_cursor: null }; },
  createGroup: () => forbidden("createGroup"),
  dissolveGroup: () => forbidden("dissolveGroup"),
  async groupReceipt(workspace, mutation) { read("groupReceipt", workspace); return { status: "not_found", mutation_id: mutation }; },
  async manageGroups(workspace) { read("manageGroups", workspace); return { groups: [group(workspace)], directory_revision: "groups-1", next_cursor: null }; },
  manageDissolveGroup: () => forbidden("manageDissolveGroup"),
  async pendingGroups(workspace) { read("pendingGroups", workspace); return []; },
};

const roster = createWorkspaceRosterRuntime({
  async personal(workspace): Promise<PdiPersonalRosterV1> {
    rosterReads += 1;
    activeRosterReads += 1;
    peakRosterReads = Math.max(peakRosterReads, activeRosterReads);
    try {
      if (holdRoster) await new Promise<void>((done) => { releaseRoster = done; });
      const hostDevice = workspace === localWorkspace ? localDevice : phoneDevice;
      return { version: 1, host_source_ref: { person_id: person, device_id: hostDevice, source_workspace_id: workspace },
        audience: workspace === localWorkspace ? "owner_history" : "current_projection", history_coverage: "unknown",
        source_now_unix_ms: timestamp,
        entries: [hostDevice, hostDevice === localDevice ? phoneDevice : localDevice].map((device, index) => ({
          source_ref: { person_id: person, device_id: device, source_workspace_id: index === 0 ? workspace : "other-personal-workspace" },
          device_name: index === 0 ? "当前设备" : "另一设备", workspace_display_name: null,
          is_current_host: index === 0, authorization: "authorized",
          connection: { last_authenticated_contact_at_unix_ms: timestamp, connected_until_unix_ms: timestamp + 1_200_000,
            source_now_unix_ms: timestamp, connection_state: "connected" },
          beichen: { actor_id: index === 0 ? "7".repeat(32) : "9".repeat(32), display_name: index === 0 ? "当前北辰" : "另一北辰",
            profile_revision: "profile-1", accepting: true },
        })) };
    } finally { activeRosterReads -= 1; }
  },
  server: () => forbidden("serverRoster"),
});

function NativeBody({ active }: { active: boolean }) {
  useEffect(() => { nativeMounts += 1; }, []);
  useEffect(() => {
    nativeActive = active; nativeTransitions.push(active);
    return () => { nativeActive = false; nativeTransitions.push(false); };
  }, [active]);
  return <section className="ai-conversation-surface-host" data-native-synthetic data-active={active}>
    <div className="conversation-module__messages" aria-label="合成本机正文">
      <article className="conversation-module__message"><header><strong>本机北辰</strong><time>10:00</time></header>
        <p>NATIVE_BODY_FIXTURE</p></article>
    </div>
  </section>;
}
function RelatedBody({ active }: { active: boolean }) {
  useEffect(() => { relatedActive = active; return () => { relatedActive = false; }; }, [active]);
  return <div className="conversation-module__messages" data-related-synthetic data-active={active}><p>RELATED_PRIVATE_HISTORY</p></div>;
}

type Configuration = { mode: "local" | "remote"; presentation: "split" | "contacts"; active: boolean; mounted: boolean; extraRosters: boolean; epoch: number };
let configure: (next: Partial<Configuration> & { remount?: boolean }) => void = () => {};
declare global {
  interface Window {
    personalConversationIntegration: {
      configure: typeof configure;
      holdRoster(): void;
      releaseRoster(): void;
      snapshot(): { reads: ReadCall[]; mutations: string[]; nativeActive: boolean; nativeMounts: number;
        relatedActive: boolean; nativeTransitions: boolean[]; projection: unknown; rosterReads: number; activeRosterReads: number; peakRosterReads: number };
    };
  }
}
window.personalConversationIntegration = {
  configure: (next) => configure(next),
  holdRoster: () => { holdRoster = true; },
  releaseRoster: () => { holdRoster = false; const done = releaseRoster; releaseRoster = null; done?.(); },
  snapshot: () => ({ reads: [...reads], mutations: [...mutations], nativeActive, nativeMounts, relatedActive,
    nativeTransitions: [...nativeTransitions], projection, rosterReads, activeRosterReads, peakRosterReads }),
};

function Fixture() {
  const [state, setState] = useState<Configuration>({ mode: "local", presentation: "split", active: true,
    mounted: true, extraRosters: false, epoch: 0 });
  configure = (next) => setState((current) => {
    const { remount, ...values } = next;
    return { ...current, ...values, epoch: current.epoch + (remount ? 1 : 0) };
  });
  const workspace = state.mode === "local" ? localWorkspace : remoteWorkspace;
  const source = { kind: "personal" as const, workspaceId: workspace, localHost: state.mode === "local" };
  return <main className="fixture-workspace" data-extras={state.extraRosters}>
    <div className="fixture-personal">
      {state.mounted ? <PersonalConversationWorkspace key={`${state.mode}:${state.epoch}`} active={state.active}
        workspaceId={workspace} workspaceName={state.mode === "local" ? "本机个人工作区" : "远端个人设备"}
        runtimeScope={`fixture:${state.mode}:${state.epoch}`} runtime={runtime} rosterRuntime={roster} localHost={state.mode === "local"}
        presentation={state.presentation}
        nativeConversation={state.mode === "local" ? { label: "本机北辰", projection: { kind: "native", workspaceId: localWorkspace,
          conversationId: "desktop-conversation" }, render: (active) => <NativeBody active={active} /> } : undefined}
        privateConversation={(active) => <RelatedBody active={active} />}
        onProjectionTarget={(target) => { projection = target; }} /> : null}
    </div>
    {state.extraRosters ? <>
      <aside data-roster-panel="pixel"><WorkspaceMemberList runtime={roster} source={source} active={state.active} /></aside>
      <aside data-roster-panel="floating"><WorkspaceMemberList runtime={roster} source={source} active={state.active} /></aside>
    </> : null}
  </main>;
}
const style = document.createElement("style");
style.textContent = "html,body,#root{width:100%;height:100%;margin:0;overflow:hidden}.fixture-workspace{width:100%;height:100%;display:grid;grid-template-columns:minmax(0,1fr)}.fixture-workspace[data-extras=true]{grid-template-columns:minmax(0,1fr) 220px 220px}.fixture-personal{min-width:0;min-height:0}.fixture-workspace>aside{min-width:0;overflow:auto}";
document.head.append(style);
createRoot(document.getElementById("root")!).render(<Fixture />);
