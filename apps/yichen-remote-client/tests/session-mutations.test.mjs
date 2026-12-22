import assert from "node:assert/strict";
import test from "node:test";
import { build } from "esbuild";
import { fileURLToPath } from "node:url";

const root = fileURLToPath(new URL("../frontend/src/", import.meta.url));
const built = await build({ stdin: { contents: `export * from "./session-mutations.ts"; export * from "./conversation-port.ts"; export * from "./forum-port.ts"; export { RemoteMutationKeyLease } from "../../../yichen-desktop-ui/src/platform/remote-mutation-key-lease.ts";`, resolveDir: root, loader: "ts" },
  bundle: true, write: false, format: "esm", platform: "node", target: "es2022" });
const { SessionMutationIntents, selectionKey, createConversationPort, createForumPort, RemoteMutationKeyLease } = await import(`data:text/javascript;base64,${Buffer.from(built.outputFiles[0].text).toString("base64")}`);
const A = { scope_epoch: "epoch-a", workspace_id: "1".repeat(32), source_revision: "revision-a" };
const B = { scope_epoch: "epoch-b", workspace_id: "2".repeat(32), source_revision: "revision-b" };
const flush = () => new Promise((resolve) => setImmediate(resolve));
const result = (action, data) => ({ content_id: "server.conversation", action, data });

// Execute the existing re-export consumer regression without changing its assertions.
const legacy = await build({ entryPoints: [fileURLToPath(new URL("../../yichen-desktop-ui/tests/remote-capability-runtime.test.ts", import.meta.url))],
  bundle: true, write: false, format: "esm", platform: "node", target: "es2022" });
await import(`data:text/javascript;base64,${Buffer.from(legacy.outputFiles[0].text).toString("base64")}`);

test("a synthetic broker contract keeps the original message key/payload, allows a later message, and never auto-retries", async () => {
  let keys = 0;
  const owner = new SessionMutationIntents(() => new RemoteMutationKeyLease(() => (++keys).toString(16).padStart(32, "0")));
  const scope = selectionKey(A); owner.select([A]);
  const calls = [];
  const port = createConversationPort(A, {
    conversationRead() { throw new Error("not needed"); },
    async conversationMutate(selection, mutation) {
      calls.push(structuredClone({ selection, mutation }));
      if (calls.length === 1) throw "remote.mutation_outcome_unknown";
      return result("conversation.message_send", { result: { message: { body_text: mutation.body_text }, thread: {} } });
    },
  });
  const original = Object.freeze({ target: Object.freeze({ kind: "public_room" }), replyToMessageId: null, bodyText: "original synthetic text" });
  owner.submit(scope, "conversation", "first", (lease) => port.sendMessage(A.workspace_id, original, lease));
  await flush(); assert.equal(calls.length, 1); assert.equal(owner.snapshot(scope).items[0].status, "unknown");
  const id = owner.snapshot(scope).items[0].id;
  owner.submit(scope, "conversation", "next", (lease) => port.sendMessage(A.workspace_id, { ...original, bodyText: "different message" }, lease));
  await flush(); assert.equal(calls.length, 2); assert.equal(owner.snapshot(scope).items.length, 1);
  assert.notEqual(calls[0].mutation.mutation_id, calls[1].mutation.mutation_id);
  owner.retry(scope, id); await flush();
  assert.deepEqual(calls[2], calls[0]); assert.equal(owner.snapshot(scope).items.length, 0);
  assert.equal(owner.snapshot(scope).commitRevision, 2);
});

test("view unmount keeps the same-session intent, while new identity/source scope rejects reuse and late replies", async () => {
  const owner = new SessionMutationIntents(() => new RemoteMutationKeyLease(() => "3".repeat(32)));
  const a = selectionKey(A), b = selectionKey(B); owner.select([A]);
  let resolve;
  owner.submit(a, "conversation", "pending", () => new Promise((done) => { resolve = done; }));
  owner.setDraft(a, "public", "unsent local draft");
  const id = owner.snapshot(a).items[0].id;
  const unsubscribe = owner.subscribe(a, () => {}); unsubscribe();
  owner.select([A]); assert.equal(owner.snapshot(a).items[0].id, id); assert.equal(owner.draft(a, "public"), "unsent local draft");
  owner.select([B]); assert.equal(owner.snapshot(b).items.length, 0); assert.equal(owner.draft(b, "public"), "");
  assert.throws(() => owner.retry(b, id), (error) => error === "remote.request_context_changed");
  resolve({ accepted: true }); await flush();
  assert.equal(owner.snapshot(b).commitRevision, 0); assert.equal(owner.snapshot(a).items.length, 0);
  const changed = { ...B, source_revision: "new-account-revision" };
  owner.select([changed]); assert.throws(() => owner.submit(b, "conversation", "old", async () => {}), (error) => error === "remote.request_context_changed");
});

test("an invalid or rounded reply stays uncertain with its exact lease, not a false no-effect result", async () => {
  const owner = new SessionMutationIntents(() => new RemoteMutationKeyLease(() => "4".repeat(32)));
  const scope = selectionKey(A); owner.select([A]); let calls = 0; const keys = [];
  const port = createConversationPort(A, {
    conversationRead() { throw new Error("not needed"); },
    async conversationMutate(_selection, mutation) { calls += 1; keys.push(mutation.mutation_id); return result("conversation.read_update", { result: { thread_id: "5".repeat(32), last_read_thread_sequence: Number.MAX_SAFE_INTEGER + 1 } }); },
  });
  owner.submit(scope, "conversation", "read cursor", (lease) => port.markRead(A.workspace_id, "5".repeat(32), 2, lease));
  await flush(); assert.equal(owner.snapshot(scope).items[0].status, "unknown"); assert.equal(calls, 1);
  owner.retry(scope, owner.snapshot(scope).items[0].id); await flush(); assert.equal(keys[0], keys[1]);
});

test("a basic injected presentation port cannot invoke host management, framework control, or a different source", async () => {
  let calls = 0;
  const selected = { ...A };
  const port = createConversationPort(selected, { async conversationRead(selection, read) { calls += 1; assert.deepEqual(selection, A); return result("conversation.messages_list", { message_page: { thread_id: "5".repeat(32), messages: [], next_before_thread_sequence: null } }); },
    async conversationMutate() { calls += 1; throw "not needed"; } });
  selected.workspace_id = B.workspace_id;
  await assert.rejects(port.messages(B.workspace_id, "5".repeat(32)), (error) => error === "remote.request_context_changed");
  await assert.rejects(port.messages(A.workspace_id, "5".repeat(32), { runCursor: 1 }), (error) => error === "client.conversation_arguments_invalid");
  assert.equal(calls, 0);
  await port.messages(A.workspace_id, "5".repeat(32)); assert.equal(calls, 1);
  assert.deepEqual(Object.keys(port).sort(), ["directory", "markRead", "messages", "sendMessage", "threads"]);
});

test("ordinary forum create/reply use the same passive session owner and preserve unknown original payload", async () => {
  const calls = [];
  const port = createForumPort(A, { boards() {}, threads() {}, posts() {}, async forumMutate(selection, mutation) {
    calls.push(structuredClone({ selection, mutation }));
    if (calls.length === 1) throw "remote.mutation_outcome_unknown";
    return { content_id: "server.forum", action: "forum.reply_create", data: { post: { body_text: mutation.body_text } } };
  } });
  const lease = new RemoteMutationKeyLease(() => "6".repeat(32));
  const input = Object.freeze({ thread_id: "7".repeat(32), parent_post_id: null, quote_post_id: null, body_text: "synthetic reply" });
  await assert.rejects(port.reply(input, lease), (error) => error === "remote.mutation_outcome_unknown");
  await port.reply(input, lease); assert.deepEqual(calls[0], calls[1]);
  assert.equal(calls[0].mutation.kind, "reply"); assert.equal(calls[0].selection.source_revision, A.source_revision);
});

test("a native key conflict cannot loop retry or rewrite its key, while later messages and history remain available", async () => {
  let keys = 0, calls = 0;
  const owner = new SessionMutationIntents(() => new RemoteMutationKeyLease(() => (++keys).toString(16).padStart(32, "0")));
  const scope = selectionKey(A); owner.select([A]);
  owner.submit(scope, "conversation", "conflicting attempt", async (lease) => {
    lease.keyFor("immutable conflicting contents"); calls += 1; throw "remote.idempotency_conflict";
  });
  await flush();
  const item = owner.snapshot(scope).items[0]; assert.equal(item.status, "conflict");
  assert.throws(() => owner.retry(scope, item.id), (error) => error === "remote.idempotency_conflict");
  await flush(); assert.equal(calls, 1); assert.equal(keys, 1);
  owner.submit(scope, "conversation", "a deliberate new message", async () => { calls += 1; });
  await flush(); assert.equal(calls, 2); assert.equal(owner.snapshot(scope).commitRevision, 1);
  owner.dismiss(scope, item.id); assert.equal(owner.snapshot(scope).items.length, 0);
  owner.submit(scope, "forum", "untrusted error object", async () => { throw { code: "remote.idempotency_conflict" }; });
  await flush(); assert.equal(owner.snapshot(scope).items[0].status, "unknown");
});

test("an unknown forum send stays bound to the original key after a later offline retry and cannot be restored or dismissed", async () => {
  const owner = new SessionMutationIntents(), scope = selectionKey(A);
  owner.select([A]);
  const target = { kind: "thread", boardId: "3".repeat(32), threadId: "4".repeat(32) };
  const replyToPostId = "5".repeat(32), keys = [];
  owner.setForumDraft(scope, { target, title: "", body: "Original reply", replyToPostId });
  const draft = owner.forumDraft(scope, target);
  const id = owner.submitForum(scope, draft, "original reply", async (lease) => {
    keys.push(lease.keyFor(JSON.stringify(draft)));
    if (keys.length === 1) throw "remote.mutation_outcome_unknown";
    if (keys.length === 2) throw "client.offline";
  });
  assert.throws(() => owner.submitForum(scope, draft, "double click", async () => assert.fail()), error => error === "remote.request_context_changed");
  await flush();
  owner.setForumDraft(scope, { target, title: "", body: "Independent draft", replyToPostId: null });
  owner.retry(scope, id); await flush();
  assert.equal(owner.snapshot(scope).items[0].status, "unknown");
  assert.throws(() => owner.restoreForumDraft(scope, id), error => error === "remote.control_busy");
  owner.dismiss(scope, id);
  assert.equal(owner.snapshot(scope).items[0].id, id);
  owner.retry(scope, id); await flush();
  assert.deepEqual(keys, [keys[0], keys[0], keys[0]]);
  assert.equal(owner.snapshot(scope).items.length, 0);
  assert.equal(owner.forumDraft(scope, target).body, "Independent draft");
});

test("production bundled thin UI excludes the default Desktop IPC and host/core runtime modules", async () => {
  const build_ = await build({ entryPoints: [fileURLToPath(new URL("../frontend/src/main.tsx", import.meta.url))], bundle: true,
    write: false, outfile: "thin-ui.js", format: "esm", platform: "browser", jsx: "automatic", metafile: true,
    define: { "process.env.NODE_ENV": '"production"' } });
  const inputs = Object.keys(build_.metafile.inputs).join("\n");
  for (const excluded of ["server-conversation-runtime.ts", "remote-capability-runtime.ts", "ipc-client.ts", "authenticated-server-runtime",
    "standard-guidance-runtime.ts", "pixel-ai-avatar-runtime.ts"]) assert.equal(inputs.includes(excluded), false, excluded);
  const js = build_.outputFiles.find((file) => file.path.endsWith(".js")).text;
  assert.equal(js.includes("workspace_remote_capability_invoke"), false);
  assert.equal(js.includes("framework_respond"), false);
});
