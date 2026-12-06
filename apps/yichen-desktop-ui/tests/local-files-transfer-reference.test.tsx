import assert from "node:assert/strict";
import test from "node:test";
import { renderToStaticMarkup } from "react-dom/server";
import type { WorkspacePageDeclaration, WorkspaceTransferTaskView } from "../../../.tmp/yichen-contracts/index.js";
import { LocalFilesPendingReferences, type LocalFileReferenceStorage } from "../src/modules/local-files/local-files-pending-reference.js";
import { LocalFilesTransferReference, retainedLocalFilesTransferReference } from "../src/modules/local-files/local-files-transfer-reference.js";
import { LocalFilesView } from "../src/modules/local-files/local-files-view.js";

const op = "a".repeat(32), otherOp = "b".repeat(32), scope = "owner:person:source:transfer";
function backing(initial: string | null = null) {
  let raw = initial, failed = false;
  const port: LocalFileReferenceStorage = { read: () => raw, write: value => { if (failed) throw new Error("quota"); raw = value; } };
  return { port, raw: () => raw, fail: (value: boolean) => { failed = value; } };
}
function view(direction: "upload" | "download" = "upload", operationId = op): WorkspaceTransferTaskView {
  return { workspace_id: "source", task: { identity: { protocol_version: 1, source_id: "source", transfer_id: "task", idempotency_key: operationId },
    category: "file", direction, state: "queued", total_bytes: 8, verified_bytes: 0, sent_bytes: 0, accepted_sequence: 5,
    revision: 1, display_name: null, owner: null, can_cancel: true, error: null }, receipt: null };
}
function queryPort(result = view()) {
  const calls: string[] = [];
  return { calls, port: {
    queue: async (request: { workspace_id: string; after_sequence: number; limit: number }) => {
      calls.push(`queue:${request.after_sequence}`);
      return { workspace_id: "source", tasks: [result.task], next_sequence: null };
    },
    query: async (request: { workspace_id: string; identity: WorkspaceTransferTaskView["task"]["identity"] }) => {
      assert.deepEqual(request, { workspace_id: "source", identity: result.task.identity }); calls.push("query"); return result;
    },
  } };
}

test("persistent references isolate malformed scopes, preserve move and bound unrelated identity records", () => {
  const good = { scope: "person:source", operationId: op, label: "移动" };
  const broken = { scope: "broken-source", operationId: "invalid", label: "移动" };
  const store = backing(JSON.stringify([good, broken]));
  const refs = new LocalFilesPendingReferences(store.port);
  assert.deepEqual(refs.get(good.scope), good);
  assert.equal(refs.get("another-person:source"), null);
  assert.throws(() => refs.get(broken.scope), /recovery_reference_invalid/);
  refs.retain({ scope: "person:other-source", operationId: otherOp, label: "创建文件" });
  assert.deepEqual(JSON.parse(store.raw()!).at(-1), broken, "do not discard uncertain malformed evidence on another scope write");
  const restarted = new LocalFilesPendingReferences(store.port);
  assert.deepEqual(restarted.get(good.scope), good);
  assert.throws(() => restarted.retain({ scope: good.scope, operationId: otherOp, label: "移动" }), /effect_uncertain/);
  assert.equal(restarted.get("person:other-source")?.operationId, otherOp);
});

for (const direction of ["upload", "download"] as const) {
  test(`${direction} records original operation before send, then restart only queries matching source`, async () => {
    const store = backing(), { port, calls } = queryPort(view(direction));
    const first = new LocalFilesTransferReference(new LocalFilesPendingReferences(store.port), scope, "source", port);
    let sends = 0;
    await assert.rejects(first.submit(direction, op, async () => {
      sends++;
      assert.deepEqual(JSON.parse(store.raw()!), [{ scope, operationId: op, label: direction === "upload" ? "上传文件" : "下载文件" }]);
      throw new Error("unknown");
    }), /unknown/);
    const restarted = new LocalFilesTransferReference(new LocalFilesPendingReferences(store.port), scope, "source", port);
    const unrelated = new LocalFilesTransferReference(new LocalFilesPendingReferences(store.port), "other-identity:source", "source", port);
    assert.equal(unrelated.snapshot().pending, null);
    assert.equal(await unrelated.recover(), false);
    assert.equal(await restarted.recover(), true);
    assert.deepEqual(calls, ["queue:0", "query"]);
    assert.equal(sends, 1);
    assert.equal(store.raw(), "[]");
    assert.equal(await restarted.recover(), false);
  });
}

test("quota or absent persistence blocks transfer before send and never evicts unresolved work", async () => {
  const store = backing(), refs = new LocalFilesPendingReferences(store.port), { port } = queryPort();
  for (let index = 0; index < 32; index++) refs.retain({ scope: `scope:${index}`, operationId: op, label: "移动" });
  const full = store.raw();
  const controller = new LocalFilesTransferReference(refs, scope, "source", port);
  await assert.rejects(controller.submit("upload", otherOp, async () => assert.fail("must not send")), /recovery_reference_full/);
  assert.equal(store.raw(), full);
  refs.finish("scope:0", op); store.fail(true);
  await assert.rejects(controller.submit("upload", otherOp, async () => assert.fail("must not send")), /quota/);
  const unavailable = new LocalFilesTransferReference(new LocalFilesPendingReferences(null), scope, "source", port);
  await assert.rejects(unavailable.submit("download", op, async () => assert.fail("must not send")), /recovery_reference_unavailable/);
});

test("empty and paginated queries retain Unknown, bounded checks continue without replay", async () => {
  const store = backing(JSON.stringify([{ scope, operationId: op, label: "上传文件" }]));
  let pages = 0, present = false;
  const result = view();
  result.task.accepted_sequence = 100;
  const controller = new LocalFilesTransferReference(new LocalFilesPendingReferences(store.port), scope, "source", {
    queue: async request => { pages++; return { workspace_id: "source", tasks: present ? [result.task] : [], next_sequence: present ? null : request.after_sequence + 1 }; },
    query: async () => result,
  });
  assert.equal(await controller.recover(), false);
  assert.equal(pages, 8);
  assert.equal(controller.snapshot().pending?.operationId, op);
  await assert.rejects(controller.submit("upload", otherOp, async () => assert.fail("no replay")), /effect_uncertain/);
  present = true;
  assert.equal(await controller.recover(), true);
  assert.equal(pages, 9);
});

test("wrong source, operation or direction never clears an original association", async () => {
  for (const bad of [
    { ...view(), workspace_id: "other-source" },
    view("upload", otherOp), view("download"),
  ]) {
    const store = backing(), { port } = queryPort();
    const controller = new LocalFilesTransferReference(new LocalFilesPendingReferences(store.port), scope, "source", port);
    await assert.rejects(controller.submit("upload", op, async () => bad), /response_binding_invalid/);
    assert.equal(controller.snapshot().pending?.operationId, op);
    assert.notEqual(store.raw(), "[]");
  }
});

test("confirmed original terminal tasks clear only their own durable reference", async () => {
  for (const state of ["completed", "cancelled"] as const) {
    const result = view("download");
    result.task = { ...result.task, state, can_cancel: false, verified_bytes: state === "completed" ? 8 : 0 };
    result.receipt = state === "completed" ? { size_bytes: 8, sha256: "e".repeat(64) } : null;
    const other = { scope: "other-source", operationId: otherOp, label: "移动" };
    const store = backing(JSON.stringify([{ scope, operationId: op, label: "下载文件" }, other]));
    const controller = new LocalFilesTransferReference(new LocalFilesPendingReferences(store.port), scope, "source", queryPort(result).port);
    assert.equal(await controller.recover(), true);
    assert.equal(controller.snapshot().confirmed?.task.state, state);
    assert.deepEqual(JSON.parse(store.raw()!), [other]);
  }
});

test("closing a view cannot cancel accepted work and failed cleanup cannot enable a second send", async () => {
  const store = backing(), { port, calls } = queryPort();
  const controller = new LocalFilesTransferReference(new LocalFilesPendingReferences(store.port), scope, "source", port);
  const detach = controller.subscribe(() => {});
  let complete!: (value: WorkspaceTransferTaskView) => void;
  const request = controller.submit("upload", op, () => new Promise(resolve => { complete = resolve; }));
  detach(); store.fail(true); complete(view());
  assert.equal((await request).task.identity.idempotency_key, op, "cleanup failure does not reject accepted business");
  assert.equal(controller.snapshot().confirmed?.task.state, "queued");
  await assert.rejects(controller.submit("upload", otherOp, async () => assert.fail("duplicate")), /effect_uncertain/);
  store.fail(false);
  assert.equal(await controller.recover(), true);
  assert.deepEqual(calls, [], "confirmed receipt requires cleanup only");
  assert.equal(store.raw(), "[]");
});

test("localStorage restart and reopened view expose only original query controls for the matched identity", async () => {
  const original = Object.getOwnPropertyDescriptor(globalThis, "localStorage");
  const items = new Map<string, string>();
  Object.defineProperty(globalThis, "localStorage", { configurable: true, value: {
    getItem: (key: string) => items.get(key) ?? null, setItem: (key: string, value: string) => { items.set(key, value); },
  } });
  try {
    const person = "c".repeat(64);
    const runtime = queryPort().port;
    const reference = retainedLocalFilesTransferReference(JSON.stringify(["native_owner", person, "source"]), "source", runtime);
    await assert.rejects(reference.submit("upload", op, async () => { throw new Error("unknown"); }));
    const raw = [...items.values()][0]!;
    const saved = JSON.parse(raw)[0];
    assert.equal(new LocalFilesPendingReferences().get(saved.scope)?.operationId, op);
    const workspace: WorkspacePageDeclaration = { schema_version: 1, workspace_id: "source", display_name: "个人工作区",
      kind: "local_personal", fixed_modules: [], components: [], missing_components: [] };
    const render = (personId: string) => renderToStaticMarkup(<LocalFilesView workspace={workspace} personId={personId} runtimeScope="new-view" />);
    const first = render(person), reopened = render(person);
    assert.match(first, new RegExp(op)); assert.match(reopened, /查询原任务/);
    assert.doesNotMatch(render("d".repeat(64)), new RegExp(op));
    assert.doesNotMatch(raw, /picker|token|credential|path|closure/);
  } finally {
    if (original) Object.defineProperty(globalThis, "localStorage", original);
    else Reflect.deleteProperty(globalThis, "localStorage");
  }
});
