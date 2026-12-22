import assert from "node:assert/strict";
import { createRequire } from "node:module";
import test from "node:test";
import { act, type ReactNode } from "react";
import type { ServerForumPost, ServerForumThreadSummary, TransferTaskStatus, WorkspaceTransferQueuePage } from "../../../.tmp/yichen-contracts/index.js";
import { ForumView } from "../../yichen-remote-client/frontend/src/forum-view.js";
import type { ForumPort, ReplyInput } from "../../yichen-remote-client/frontend/src/forum-port.js";
import type { FileTransferPort } from "../../yichen-remote-client/frontend/src/file-transfer-port.js";
import { SessionMutationIntents } from "../../yichen-remote-client/frontend/src/session-mutations.js";
import { TransfersView } from "../../yichen-remote-client/frontend/src/transfers-view.js";
import { TransferCenterSource } from "../src/components/transfers/transfer-center-view.js";
import { DesktopRuntimeError } from "../src/platform/ipc-client.js";
import type { WorkspaceTransferRuntimePort } from "../src/platform/workspace-transfer-runtime.js";

function gate<T>() {
  let resolve!: (value: T) => void, reject!: (error: unknown) => void;
  const promise = new Promise<T>((done, fail) => { resolve = done; reject = fail; });
  return { promise, resolve, reject };
}

async function withView(work: (view: {
  mount(node: ReactNode): Promise<void>; node: HTMLElement;
  button(text: string): HTMLButtonElement; click(text: string): Promise<void>; input(selector: string, value: string): Promise<void>;
}) => Promise<void>) {
  const { JSDOM } = createRequire(import.meta.url)("jsdom");
  const env = new JSDOM("<div id='root'></div>", { pretendToBeVisual: true });
  const values = { window: env.window, document: env.window.document, IS_REACT_ACT_ENVIRONMENT: true };
  const previous = Object.keys(values).map(key => [key, Object.getOwnPropertyDescriptor(globalThis, key)] as const);
  for (const [key, value] of Object.entries(values)) Object.defineProperty(globalThis, key, { configurable: true, value, writable: true });
  const { createRoot } = await import("react-dom/client");
  const node = (env.window.document as Document).getElementById("root")!, root = createRoot(node);
  const button = (text: string) => {
    const match = [...node.querySelectorAll("button")].reverse().find(item => item.textContent?.trim() === text || item.getAttribute("aria-label") === text);
    assert.ok(match, `Missing button ${text}`); return match;
  };
  try {
    await work({ node, button, mount: async item => { await act(async () => { root.render(item); }); },
      click: async text => { await act(async () => { button(text).click(); }); },
      input: async (selector, value) => { await act(async () => {
        const input = node.querySelector<HTMLTextAreaElement | HTMLInputElement>(selector)!;
        assert.ok(input);
        Object.getOwnPropertyDescriptor(Object.getPrototypeOf(input), "value")!.set!.call(input, value);
        input.dispatchEvent(new env.window.InputEvent("input", { bubbles: true }));
      }); },
    });
  } finally {
    await act(async () => root.unmount()); env.window.close();
    for (const [key, descriptor] of previous) {
      if (descriptor) Object.defineProperty(globalThis, key, descriptor); else Reflect.deleteProperty(globalThis, key);
    }
  }
}

const selection = { scope_epoch: "fixture-epoch", source_revision: "fixture-source", workspace_id: "a".repeat(32) };
const workspace = { workspace_id: selection.workspace_id, display_name: "Synthetic source", kind: "server" as const };
const first: TransferTaskStatus = { identity: { protocol_version: 1, source_id: workspace.workspace_id, transfer_id: "b".repeat(32), idempotency_key: "c".repeat(64) },
  category: "file", direction: "download", state: "transferring", total_bytes: 20, sent_bytes: 10, verified_bytes: 10,
  accepted_sequence: 1, revision: 1, display_name: "fixture-file", owner: null, can_cancel: true, error: null };
const cancelled: TransferTaskStatus = { ...first, revision: 2, state: "cancelled", can_cancel: false };
const queue = (task: TransferTaskStatus): WorkspaceTransferQueuePage => ({ workspace_id: workspace.workspace_id, tasks: [task], next_sequence: null });
const detail = (task: TransferTaskStatus) => ({ workspace_id: workspace.workspace_id, task, receipt: null });

test("Desktop list and query are independent and successful refresh cannot erase the action error", async () => {
  await withView(async view => {
    const query = gate<ReturnType<typeof detail>>(), listing = gate<WorkspaceTransferQueuePage>();
    let reads = 0;
    const runtime: WorkspaceTransferRuntimePort = { queue: async () => ++reads === 1 ? queue(first) : listing.promise,
      query: () => query.promise, cancelDownload: async () => assert.fail("query never cancels") };
    await view.mount(<TransferCenterSource workspace={workspace} personId="fixture" runtime={runtime} />);
    await view.click("读取原任务"); await view.click("刷新传输");
    await act(async () => { query.reject(new DesktopRuntimeError("transfer.denied", "fixture")); });
    await act(async () => { listing.resolve(queue(first)); });
    assert.match(view.node.textContent ?? "", /没有这项任务权限/);
  });
});

for (const remote of [false, true]) test(`${remote ? "Thin remote" : "Desktop"} stale page cannot resurrect a cancelled task or admit a second cancel`, async () => {
  await withView(async view => {
    const listing = gate<WorkspaceTransferQueuePage>(), write = gate<ReturnType<typeof detail>>();
    let reads = 0, writes = 0;
    const list = async () => ++reads === 1 ? queue(first) : listing.promise;
    const query = async () => detail(first);
    const cancelDownload = async () => { writes += 1; return write.promise; };
    const remotePort: FileTransferPort = { nativeBytesAvailable: false, queue: list, query, cancelDownload, dispose() {},
      publishedEntries: async () => assert.fail(), directoryTargets: async () => assert.fail(),
      enterPublishedEntry: async () => assert.fail(), list: async () => assert.fail() };
    await view.mount(remote ? <TransfersView selection={selection} connected runtime={remotePort} /> :
      <TransferCenterSource workspace={workspace} personId="fixture" runtime={{ queue: list, query, cancelDownload }} />);
    const command = remote ? "取消本人下载" : "取消下载";
    await act(async () => { const button = view.button(command); button.click(); button.click(); });
    assert.equal(writes, 1);
    await view.click("刷新传输");
    await act(async () => { write.resolve(detail(cancelled)); });
    await act(async () => { listing.resolve(queue(first)); });
    assert.match(view.node.textContent ?? "", /已取消/);
    assert.equal(view.node.querySelector(`button[aria-label="${command}"]`), null);
    assert.equal(writes, 1);
  });
});

const forumThread: ServerForumThreadSummary = { thread_id: "4".repeat(32), board_id: "5".repeat(32), title: "Example topic",
  author_member_id: "6".repeat(32), author_display_name: "Original author", author_role_id: "member", author_role_label: "Member",
  state: "visible", created_at_unix_ms: 1, updated_at_unix_ms: 1, reply_count: 0, tag_ids: [], tag_labels: [] };
const forumPost: ServerForumPost = { post_id: "7".repeat(32), parent_post_id: null, quote_post_id: null, thread_id: forumThread.thread_id,
  author_member_id: forumThread.author_member_id, author_display_name: forumThread.author_display_name, author_role_id: "member",
  author_role_label: "Member", resource_quotes: [], body_text: "Original reply target", revision: 1, state: "visible",
  created_at_unix_ms: 1, edited_at_unix_ms: null };

test("thin forum can restore a proven unsent reply and both original references, but not overwrite draft two", async () => {
  await withView(async view => {
    const request = gate<{ post: ServerForumPost }>(), writes: ReplyInput[] = [];
    const owner = new SessionMutationIntents(); owner.select([selection]);
    const port: ForumPort = {
      async boards() { return { boards: [{ board_id: forumThread.board_id, display_name: "Example board", description: "", state: "visible", sort_order: 1 }], tags: [] }; },
      async threads() { return { threads: [forumThread], has_more_threads: false, next_cursor: null }; },
      async posts() { return { thread: forumThread, posts: [forumPost], has_more_posts: false, next_cursor: null }; },
      async createThread() { return assert.fail("reply cannot publish a thread"); },
      async reply(input) { writes.push(input); return writes.length === 1 ? request.promise : { post: { ...forumPost, body_text: input.body_text } }; },
    };
    await view.mount(<ForumView selection={selection} owner={owner} runtime={port} />);
    await view.click("Example board"); await view.click("Example topicOriginal author · 0 回复");
    await act(async () => { view.node.querySelector<HTMLButtonElement>(".post button")!.click(); });
    await view.input("textarea", "  Original draft  "); await view.click("回复");
    await view.input("textarea", "New independent draft");
    await act(async () => { request.reject("client.forum_arguments_invalid"); });
    await view.click("还原草稿");
    assert.equal(view.node.querySelector("textarea")?.value, "New independent draft");
    await view.input("textarea", ""); await view.click("返回主题列表");
    await view.input("textarea", "Unrelated board draft"); await view.click("还原草稿");
    assert.equal(view.node.querySelector("textarea")?.value, "  Original draft  ");
    assert.match(view.node.querySelector(".reply-context")?.textContent ?? "", /Original reply target/);
    assert.equal(writes.length, 1);
    await view.click("回复");
    assert.deepEqual(writes[1], writes[0]);
    await view.click("返回主题列表");
    assert.equal(view.node.querySelector("textarea")?.value, "Unrelated board draft");
  });
});
