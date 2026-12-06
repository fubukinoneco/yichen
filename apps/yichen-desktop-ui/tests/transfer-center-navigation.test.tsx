import assert from "node:assert/strict";
import test from "node:test";
import { renderToStaticMarkup } from "react-dom/server";
import type { JobRecord, TransferTaskStatus, WorkspaceListResult, WorkspacePageDeclaration } from "../../../.tmp/yichen-contracts/index.js";
import { legacyTransferJobs, replaceTask, transferCenterSources, transferIdentityKey } from "../src/components/transfers/transfer-center-model.js";
import { TransferCancelButton, TransferCenterSource, TransferCenterView } from "../src/components/transfers/transfer-center-view.js";

const workspace: WorkspacePageDeclaration = { schema_version: 1, workspace_id: "personal", display_name: "Personal",
  kind: "local_personal", fixed_modules: [], components: [], missing_components: [] };
const workspaces: WorkspaceListResult = { schema_version: 1, entries: [
  { workspace_id: "personal", display_name: "Personal", kind: "local_personal", connection_state: "local", is_current: true },
  { workspace_id: "server-A", display_name: "Connected A", kind: "server", connection_state: "connected", is_current: false },
  { workspace_id: "server-B", display_name: "Connected B", kind: "server", connection_state: "connected", is_current: false },
  { workspace_id: "server-C", display_name: "Disconnected", kind: "server", connection_state: "disconnected", is_current: false },
] };

test("transfer navigation exposes private, actual host and authenticated connected source queues without rewriting source IDs", () => {
  const sources = transferCenterSources(workspace, "personal", workspaces,
    { initialized: true, workspace_id: "actual-license-source", display_name: "Published" });
  assert.deepEqual(sources.map(source => [source.key, source.workspace_id]), [
    ["canonical:personal", "personal"], ["canonical:actual-license-source", "actual-license-source"],
    ["canonical:server-A", "server-A"], ["canonical:server-B", "server-B"], ["legacy", "personal"],
  ]);
  assert.equal(sources.some(source => source.workspace_id === "server-C"), false);
  const uninitialized = transferCenterSources(workspace, "personal", workspaces,
    { initialized: false, workspace_id: "must-not-project" });
  assert.equal(uninitialized.some(source => source.workspace_id === "must-not-project"), false);
});

test("canonical rows and controls preserve complete transfer identity, even when task IDs collide across sources or operations", () => {
  const row: TransferTaskStatus = { identity: { protocol_version: 1, source_id: "A", transfer_id: "same", idempotency_key: "original" },
    category: "file", direction: "download", state: "transferring", total_bytes: 8, verified_bytes: 4, sent_bytes: 8,
    accepted_sequence: 1, revision: 1, display_name: "File", owner: null, can_cancel: false, error: null };
  const otherSource = { ...row, identity: { ...row.identity, source_id: "B" } };
  const otherOperation = { ...row, identity: { ...row.identity, idempotency_key: "other" } };
  const actual = { ...row, revision: 2, state: "verifying" as const };
  assert.equal(new Set([row, otherSource, otherOperation].map(transferIdentityKey)).size, 3);
  assert.deepEqual(replaceTask([row, otherSource, otherOperation], actual), [actual, otherSource, otherOperation]);
});

test("legacy presentation remains a separate filtered source and never treats resource or model jobs as uploads", () => {
  const jobs = [{ job_type: "transfer.upload", job_id: "one" }, { job_type: "resource.scan", job_id: "two" },
    { job_type: "transfer.download", job_id: "three" }, { job_type: "llm.run", job_id: "four" }] as JobRecord[];
  assert.deepEqual(legacyTransferJobs(jobs).map(job => job.job_id), ["one", "three"]);
});

test("independent transfer module selects sources and local canonical lists do not claim the network-only empty state", () => {
  const html = renderToStaticMarkup(<TransferCenterView workspace={workspace} personId="person"
    personalWorkspaceId="personal" workspaces={workspaces} />);
  assert.match(html, /上传与下载/);
  assert.match(html, /<select/);
  assert.match(html, /Connected A/);
  assert.match(html, /Connected B/);
  assert.match(html, /早期传输记录/);
  assert.doesNotMatch(html, /Disconnected|当前来源不提供网络任务列表/);
  const native = renderToStaticMarkup(<TransferCenterSource workspace={workspace} personId="person" runtime={{
    queue: async () => assert.fail("render must not fetch"), query: async () => assert.fail("no duplicate driver"),
    cancelDownload: async () => assert.fail("no owner cancellation"),
  }} />);
  assert.match(native, /当前没有获准查看的传输任务/);
  const unavailable = renderToStaticMarkup(<TransferCenterView workspace={{ ...workspace, kind: "server", workspace_id: "server-C", display_name: "Disconnected" }}
    personId="person" personalWorkspaceId="personal" workspaces={workspaces} />);
  assert.match(unavailable, /当前传输来源不可用/);
  assert.doesNotMatch(unavailable, /当前没有获准查看的传输任务/);
});

test("transfer cancellation renders only the actual native capability for either file direction", () => {
  const row: TransferTaskStatus = { identity: { protocol_version: 1, source_id: "personal", transfer_id: "same", idempotency_key: "original" },
    category: "file", direction: "download", state: "transferring", total_bytes: 8, verified_bytes: 4, sent_bytes: 8,
    accepted_sequence: 1, revision: 1, display_name: "File", owner: null, can_cancel: true, error: null };
  for (const direction of ["upload", "download"] as const) {
    const html = renderToStaticMarkup(<TransferCancelButton task={{ ...row, direction }} busy={false} onCancel={() => assert.fail("render is not a command")} />);
    assert.match(html, new RegExp(`aria-label="取消${direction === "upload" ? "上传" : "下载"}"`));
    assert.match(renderToStaticMarkup(<TransferCancelButton task={{ ...row, direction }} busy onCancel={() => {}} />), /disabled=""/);
    assert.equal(renderToStaticMarkup(<TransferCancelButton task={{ ...row, direction, can_cancel: false }} busy={false} onCancel={() => {}} />), "");
  }
  const serverUpload = { ...row, identity: { ...row.identity, source_id: "server-A" }, direction: "upload" as const, can_cancel: false };
  assert.equal(renderToStaticMarkup(<TransferCancelButton task={serverUpload} busy={false} onCancel={() => {}} />), "",
    "a server upload does not acquire authority from the renderer");
  assert.equal(renderToStaticMarkup(<TransferCancelButton task={{ ...row, direction: "local_copy" }} busy={false} onCancel={() => {}} />), "");
  for (const state of ["committing", "effect_uncertain", "cancelled", "completed"] as const) {
    assert.equal(renderToStaticMarkup(<TransferCancelButton task={{ ...row, state }} busy={false} onCancel={() => {}} />), "");
  }
});
