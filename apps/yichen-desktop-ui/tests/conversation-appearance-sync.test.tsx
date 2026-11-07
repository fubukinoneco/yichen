import assert from "node:assert/strict";
import { createRequire } from "node:module";
import test from "node:test";
import { act, useState } from "react";
import { ConversationSurface } from "../src/modules/conversation/conversation-surface.js";
import { PersonalConversationSurface } from "../src/modules/conversation/personal-conversation.js";
import { createAuthenticatedServerRuntimeBundle } from "../src/platform/authenticated-server-runtime-bundle.js";
import {
  createPersonalConversationRuntime,
  personalConversationError,
  type PersonalConversationContact,
  type PersonalConversationProfile,
} from "../src/platform/personal-conversation-runtime.js";
import type { WorkspacePageDeclaration, WorkspaceRemoteCapabilityInvokeRequest } from "../../../.tmp/yichen-contracts/index.js";

const { JSDOM } = createRequire(import.meta.url)("jsdom");
const workspaceId = "1".repeat(32);
const avatar = "data:image/png;base64,aGVsbG8=";
const page: WorkspacePageDeclaration = {
  schema_version: 1, workspace_id: workspaceId, display_name: "Personal fixture",
  kind: "local_personal", fixed_modules: [], components: [], missing_components: [],
};
const contact: PersonalConversationContact = {
  actor_id: "2".repeat(32), actor_kind: "ai", display_name: "Directory AI",
  source_device_id: "3".repeat(32), source_workspace_id: "4".repeat(32),
  conversation_id: "5".repeat(32), profile_revision: "1",
};

function runtimeFixture(contacts: () => readonly PersonalConversationContact[]) {
  return createPersonalConversationRuntime(async <TRequest, TResponse>(_tauri: string, _protocol: string, raw: TRequest) => {
    const request = raw as WorkspaceRemoteCapabilityInvokeRequest;
    let data: unknown;
    if (request.action === "personal.context") data = {
      workspace_id: workspaceId, binding_fence: "6".repeat(64), can_manage_groups: false,
      native_author: { actor_id: "7".repeat(64), actor_kind: "human", display_name: "Owner",
        source_device_id: "8".repeat(32), source_workspace_id: workspaceId, avatar_data_url: null },
    };
    else if (request.action === "pdi.directory") data = {
      public_conversation_id: "9".repeat(32), directory_revision: "1", contacts: contacts(), next_cursor: null,
    };
    else if (request.action === "pdi.groups") data = { groups: [], directory_revision: "1", next_cursor: null };
    else if (request.action === "personal.pending") data = { intents: [], group_intents: [], file_intents: [], content_intents: [] };
    else throw new Error(`Unexpected fixture action: ${request.action}`);
    return { content_id: "conversation.personal", action: request.action, data } as TResponse;
  });
}

async function mountedFixture() {
  const dom = new JSDOM("<!doctype html><div id='root'></div>", { url: "https://preview.invalid/" });
  const previous = new Map<string, PropertyDescriptor | undefined>();
  for (const [name, value] of Object.entries({ window: dom.window, document: dom.window.document,
    HTMLElement: dom.window.HTMLElement, IS_REACT_ACT_ENVIRONMENT: true })) {
    previous.set(name, Object.getOwnPropertyDescriptor(globalThis, name));
    Object.defineProperty(globalThis, name, { configurable: true, writable: true, value });
  }
  const { createRoot } = await import("react-dom/client");
  const document = dom.window.document as Document;
  const host = document.getElementById("root");
  assert.ok(host);
  const root = createRoot(host);
  return {
    root, host,
    refresh: async () => {
      const button = host.querySelector<HTMLButtonElement>('button[aria-label="刷新对话与回执"]');
      assert.ok(button);
      await act(async () => button.click());
    },
    close: async () => {
      await act(async () => root.unmount());
      for (const [name, descriptor] of previous) {
        if (descriptor) Object.defineProperty(globalThis, name, descriptor);
        else Reflect.deleteProperty(globalThis, name);
      }
      dom.window.close();
    },
  };
}

test("local conversation refresh updates the existing persona name and avatar without leaking them to trusted pages", async () => {
  const fixture = await mountedFixture();
  const runtime = { ...runtimeFixture(() => []), listDisplayCache: async () => [] };
  const serverRuntimes = createAuthenticatedServerRuntimeBundle("appearance-fixture");
  let appearanceReads = 0;
  let failRefresh = false;
  function Harness({ trusted = false }: { trusted?: boolean }) {
    const [appearance, setAppearance] = useState({ name: "Local before", avatar });
    return <ConversationSurface active={!trusted} workspacePage={trusted ? { ...page, kind: "trusted_device" } : page}
      serverRuntimes={serverRuntimes} personalRuntime={runtime} beichenEnabled
      assistantName={appearance.name} assistantAvatar={appearance.avatar}
      beichenConversation={<div>native fixture</div>}
      onRefreshAiAppearance={() => {
        appearanceReads++;
        if (failRefresh) throw new Error("appearance fixture failed");
        setAppearance({ name: "Local after", avatar: "" });
      }} />;
  }
  try {
    await act(async () => fixture.root.render(<Harness />));
    assert.match(fixture.host.textContent ?? "", /Local before/u);
    assert.equal(fixture.host.querySelector(".conversation-module__contact-avatar")?.getAttribute("src"), avatar);
    await fixture.refresh();
    assert.equal(appearanceReads, 1);
    assert.match(fixture.host.textContent ?? "", /Local after/u);
    assert.equal(fixture.host.querySelector(".conversation-module__contact-avatar"), null);
    failRefresh = true;
    await fixture.refresh();
    assert.equal(fixture.host.querySelector('[role="alert"]')?.textContent, personalConversationError(new Error("appearance fixture failed")));
    await act(async () => fixture.root.render(<Harness trusted />));
    await fixture.refresh();
    assert.equal(appearanceReads, 2, "trusted refresh must never read this device's persona");
    assert.doesNotMatch(fixture.host.textContent ?? "", /Local before|Local after|native fixture/u);
    assert.equal(fixture.host.querySelector(".conversation-module__contact-avatar"), null);
  } finally {
    await fixture.close();
  }
});

test("unselected Personal contacts refresh by source revision, clear avatars and reject superseded source responses", async () => {
  const fixture = await mountedFixture();
  let currentContact = contact;
  const runtime = { ...runtimeFixture(() => [currentContact]) };
  let reads = 0;
  let release: ((profile: PersonalConversationProfile) => void) | undefined;
  const profile = (source: PersonalConversationContact, name: string, image: string | null): PersonalConversationProfile => ({
    actor_id: source.actor_id, source_device_id: source.source_device_id, source_workspace_id: source.source_workspace_id,
    revision: source.profile_revision, display_name: name, avatar_data_url: image,
  });
  runtime.profile = async (_workspace, source) => {
    reads++;
    if (source.profile_revision === "2") return new Promise((resolve) => { release = resolve; });
    return profile(source, source.profile_revision === "1" ? "Original profile" : "Replacement source", source.profile_revision === "1" ? avatar : null);
  };
  try {
    await act(async () => fixture.root.render(<PersonalConversationSurface active workspaceId={workspaceId}
      workspaceName="Personal fixture" runtime={runtime} localHost
      nativeConversation={{ label: "Native", projection: { kind: "native", workspaceId, conversationId: "native" }, render: () => <div>native body</div> }} />));
    assert.equal(reads, 1, "contact profile loads even while native conversation stays selected");
    assert.match(fixture.host.textContent ?? "", /Original profile/u);
    assert.equal(fixture.host.querySelector(".conversation-module__contact-avatar")?.getAttribute("src"), avatar);
    await fixture.refresh();
    assert.equal(reads, 1, "unchanged revisions do not refetch avatars every poll");
    currentContact = { ...contact, profile_revision: "2", display_name: "Updated directory" };
    await fixture.refresh();
    assert.equal(reads, 2);
    assert.doesNotMatch(fixture.host.textContent ?? "", /Original profile/u);
    assert.match(fixture.host.textContent ?? "", /Updated directory/u);
    assert.equal(fixture.host.querySelector(".conversation-module__contact-avatar"), null);
    assert.ok(release);
    await act(async () => release?.(profile(currentContact, "Updated profile", null)));
    assert.match(fixture.host.textContent ?? "", /Updated profile/u);
    assert.equal(fixture.host.querySelector(".conversation-module__contact-avatar"), null);
    currentContact = { ...currentContact, profile_revision: "2-again" };
    runtime.profile = async (_workspace, source) => {
      reads++;
      if (source.source_device_id === contact.source_device_id) return new Promise((resolve) => { release = resolve; });
      return profile(source, "Replacement source", null);
    };
    await fixture.refresh();
    const superseded = release;
    assert.ok(superseded);
    currentContact = { ...currentContact, source_device_id: "a".repeat(32), profile_revision: "3" };
    await fixture.refresh();
    assert.match(fixture.host.textContent ?? "", /Replacement source/u);
    await act(async () => superseded(profile({ ...contact, profile_revision: "2-again" }, "Obsolete source", avatar)));
    assert.doesNotMatch(fixture.host.textContent ?? "", /Obsolete source|Updated profile/u);
    assert.equal(fixture.host.querySelector(".conversation-module__contact-avatar"), null);
  } finally {
    await fixture.close();
  }
});
