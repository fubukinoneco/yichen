import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import test from "node:test";
import { runInNewContext } from "node:vm";
import * as ts from "typescript";

import {
  createAiDraftAttachmentMutations,
  discardPendingAiAttachment,
  discardOwnedAiDraftAttachment,
  findAiDraftAttachment,
  saveReceivedAiAttachment,
} from "../src/ai/ai-attachment-actions.js";
import { aiFloatingReducer, initialAiFloatingState, type AiConversationAttachment, type AiFloatingState } from "../src/ai/ai-floating-state.js";
import { reduceNativeConversation, selectNativeConversation, type NativeConversationSessions } from "../src/ai/native-conversation-sessions.js";

const attachment: AiConversationAttachment = {
  attachmentId: "attachment-01",
  transferId: "transfer-01",
  displayName: "report.pdf",
  mediaKind: "file",
  mimeType: "application/pdf",
  sizeBytes: 4096,
  temporary: true,
  capabilities: ["save_as"],
};

test("pending attachment removal discards the cached file before removing UI state", async () => {
  const discarded: string[] = [];
  const action = await discardPendingAiAttachment(
    {
      discardAttachment: async (attachmentId) => {
        discarded.push(attachmentId);
      },
    },
    attachment,
  );

  assert.deepEqual(discarded, ["attachment-01"]);
  assert.deepEqual(action, {
    type: "ai.attachment_removed",
    attachmentId: "attachment-01",
  });
});

test("failed cache discard keeps the attachment visible and reports its own error", async () => {
  const action = await discardPendingAiAttachment(
    {
      discardAttachment: async () => {
        throw new Error("cache is busy");
      },
    },
    attachment,
  );

  assert.deepEqual(action, {
    type: "ai.attachment_discard_failed",
    code: "beichen.attachment_discard_failed",
  });
});

test("draft handoffs exclude concurrent removal or submission only in the same source session", () => {
  const snapshots: ReadonlySet<string>[] = [];
  const mutations = createAiDraftAttachmentMutations((scopes) => snapshots.push(scopes));
  const prepareSend = mutations.claim("generation-1:session-A");
  assert.ok(prepareSend);
  assert.equal(mutations.isLocked("generation-1:session-A"), true);
  assert.equal(mutations.claim("generation-1:session-A"), null);
  const otherSession = mutations.claim("generation-1:session-B");
  const newOwner = mutations.claim("generation-2:session-A");
  assert.ok(otherSession && newOwner);
  prepareSend();
  const discard = mutations.claim("generation-1:session-A");
  assert.ok(discard);
  prepareSend();
  assert.equal(mutations.isLocked("generation-1:session-A"), true);
  assert.equal(mutations.claim("generation-1:session-A"), null);
  discard();
  otherSession();
  newOwner();
  assert.deepEqual([...snapshots.at(-1)!], []);
});

test("native composer protects the send handoff and scopes delayed draft releases to their original owner", async () => {
  const nextDraft = { ...attachment, attachmentId: "next", transferId: "next-transfer", displayName: "clipboard.png" };
  const started = aiFloatingReducer(initialAiFloatingState, {
    type: "ai.request_started", requestId: "older", sessionId: "source",
    text: "already sent", attachments: [attachment],
  });
  const source = aiFloatingReducer({ ...started, activeRequestId: "older" }, {
    type: "ai.attachments_staged", attachments: [nextDraft],
  });
  const file = ts.createSourceFile("controller.ts", readFileSync(
    "apps/yichen-desktop-ui/src/app/use-app-controller.ts", "utf8",
  ), ts.ScriptTarget.Latest, true);
  const controller = file.statements.find((node) => ts.isFunctionDeclaration(node) && node.name?.text === "useAppController");
  assert.ok(controller && ts.isFunctionDeclaration(controller) && controller.body);
  const names = ["aiDraftAttachmentMutationKey", "sendAiMessage", "removeAiAttachment"];
  const code = names.map((name) => {
    const node = controller.body?.statements.find((item) => ts.isFunctionDeclaration(item) && item.name?.text === name);
    assert.ok(node, name);
    return node.getText(file);
  }).join("\n");
  const script = ts.transpileModule(code, { compilerOptions: { target: ts.ScriptTarget.ES2022 } }).outputText;
  const owner = { person_id: "person", personal_workspace_id: "workspace" };
  const state: {
    aiFloating: AiFloatingState; aiSessions: NativeConversationSessions;
    auth: { status: "ready"; value: typeof owner }; attempts: { privateSystems: number };
  } = { aiFloating: { ...source, historyScope: owner.person_id },
    aiSessions: new Map(), auth: { status: "ready", value: owner }, attempts: { privateSystems: 1 } };
  const latestState = { current: state };
  const projectionGenerationRef = { current: 1 };
  const activeAiHistoryWorkspaceId: { current: string | null } = { current: owner.personal_workspace_id };
  const calls: string[] = [];
  let finishSend!: (accepted: boolean) => void;
  let finishDiscard!: () => void;
  const run = runInNewContext(`${script}\n({ sendAiMessage, removeAiAttachment });`, {
    state, latestState, authenticatedStatus: owner, aiPersonId: owner.person_id, aiAvatarPersonId: { current: owner.person_id },
    aiSessionId: "source", aiWorkspaceId: owner.personal_workspace_id, aiHistoryScope: owner.person_id, activeAiHistoryWorkspaceId,
    projectionGeneration: 1, projectionGenerationRef, activeAiHistoryScope: { current: owner.person_id }, isAuthenticated: () => true,
    aiDraftAttachmentMutations: createAiDraftAttachmentMutations(() => undefined), discardOwnedAiDraftAttachment, findAiDraftAttachment,
    submitAiMessage: () => new Promise<boolean>((resolve) => { finishSend = resolve; }),
    beichenRuntime: { discardAttachment: (id: string) => {
      calls.push(id);
      return new Promise<void>((resolve) => { finishDiscard = resolve; });
    } },
    dispatchAiComposer: (action: Parameters<typeof aiFloatingReducer>[1], sourceSessionId: string) => {
      latestState.current = { ...latestState.current, ...reduceNativeConversation(
        latestState.current.aiFloating, latestState.current.aiSessions, action, sourceSessionId,
      ) };
    },
  }) as { removeAiAttachment: (item: AiConversationAttachment) => Promise<void>;
    sendAiMessage: (text: string, attachments: readonly AiConversationAttachment[], context: object) => Promise<boolean> };
  const send = run.sendAiMessage("", [nextDraft], {});
  await run.removeAiAttachment(nextDraft);
  assert.deepEqual(calls, [], "cannot release an attachment during pre-submit preparation");
  finishSend(false);
  assert.equal(await send, false);

  await run.removeAiAttachment(attachment);
  await run.removeAiAttachment({ ...nextDraft, transferId: "wrong-transfer" });
  const remove = run.removeAiAttachment(nextDraft);
  assert.deepEqual(calls, ["next"]);
  assert.equal(await run.sendAiMessage("", [nextDraft], {}), false);
  assert.deepEqual(latestState.current.aiFloating.pendingAttachments, [nextDraft]);
  const another = selectNativeConversation(state.aiFloating, state.aiSessions, "another");
  const otherDraft = aiFloatingReducer(another.aiFloating, { type: "ai.attachments_staged", attachments: [attachment] });
  latestState.current = { ...state, ...another, aiFloating: otherDraft };
  projectionGenerationRef.current = 2;
  activeAiHistoryWorkspaceId.current = null;
  finishDiscard();
  await remove;
  assert.deepEqual(latestState.current.aiFloating.pendingAttachments, [attachment]);
  const returned = selectNativeConversation(latestState.current.aiFloating, latestState.current.aiSessions, "source").aiFloating;
  assert.deepEqual(returned.pendingAttachments, []);
  assert.deepEqual(returned.messages[0]?.attachments, [attachment]);
  assert.equal(returned.activeRequestId, "older");

  projectionGenerationRef.current = 1;
  activeAiHistoryWorkspaceId.current = owner.personal_workspace_id;
  latestState.current = state;
  const staleRemove = run.removeAiAttachment(nextDraft);
  latestState.current = { ...state, attempts: { privateSystems: 2 } };
  finishDiscard();
  await staleRemove;
  assert.deepEqual(calls, ["next", "next"]);
  assert.deepEqual(latestState.current.aiFloating.pendingAttachments, [nextDraft], "the old result cannot mutate a new authentication attempt");
});

test("a restored send is not newly discardable during another Run, and a read-back message only drops the stale draft chip", async () => {
  const started = aiFloatingReducer(initialAiFloatingState, {
    type: "ai.request_started", requestId: "uncertain", sessionId: "session",
    text: "uncertain", attachments: [attachment],
  });
  const failed = aiFloatingReducer(started, {
    type: "ai.request_submit_failed", requestId: "uncertain", code: "beichen.request_failed",
  });
  assert.deepEqual(failed.pendingAttachments, [attachment]);
  const protectedPort = { discardAttachment: async () => assert.fail("must not release a possibly submitted attachment") };
  assert.equal(await discardOwnedAiDraftAttachment(protectedPort, { ...failed, activeRequestId: "another" }, attachment), null);
  const readBack = aiFloatingReducer(failed, {
    type: "ai.history_messages_synced", sessionId: "session", messages: started.messages,
  });
  const action = await discardOwnedAiDraftAttachment(protectedPort, readBack, attachment);
  assert.ok(action);
  const reconciled = aiFloatingReducer(readBack, action);
  assert.deepEqual(reconciled.pendingAttachments, []);
  assert.deepEqual(reconciled.restoredAttachmentIds, []);
  assert.deepEqual(reconciled.messages[0]?.attachments, [attachment]);

  const discarded: string[] = [];
  assert.deepEqual(await discardOwnedAiDraftAttachment({
    discardAttachment: async (id) => { discarded.push(id); },
  }, failed, attachment), { type: "ai.attachment_removed", attachmentId: attachment.attachmentId });
  assert.deepEqual(discarded, [attachment.attachmentId], "an idle draft without readback keeps the prior release behavior");
});

test("save-as failure uses the dedicated save error channel", async () => {
  const action = await saveReceivedAiAttachment(
    {
      saveAttachmentAs: async () => {
        throw new Error("dialog failed");
      },
    },
    attachment,
  );

  assert.deepEqual(action, {
    type: "ai.attachment_save_failed",
    code: "beichen.attachment_save_failed",
  });
});
