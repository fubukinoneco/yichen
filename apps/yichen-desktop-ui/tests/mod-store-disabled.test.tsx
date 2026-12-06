import assert from "node:assert/strict";
import { createRequire } from "node:module";
import test from "node:test";
import { act } from "react";
import type { CommandEnvelope, ModPendingInstallRecord } from "../../../.tmp/yichen-contracts/index.js";
import { DesktopRuntimeError } from "../src/core/desktop-runtime-error.js";

const { JSDOM } = createRequire(import.meta.url)("jsdom");

test("reading the original blocked review shows its safe error code without changing the review", async () => {
  const dom = new JSDOM("<!doctype html><div id='root'></div>");
  const document = dom.window.document as Document;
  const previous = new Map<string, PropertyDescriptor | undefined>();
  for (const [key, value] of Object.entries({ window: dom.window, document, IS_REACT_ACT_ENVIRONMENT: true })) {
    previous.set(key, Object.getOwnPropertyDescriptor(globalThis, key));
    Object.defineProperty(globalThis, key, { configurable: true, writable: true, value });
  }
  const { createRoot } = await import("react-dom/client");
  const { ModStoreReviewPanel } = await import("../src/components/mod-store/mod-store-review-panel.js");
  const { modStoreReviewRuntime } = await import("../src/platform/mod-store-review-runtime.js");
  const originals = { ...modStoreReviewRuntime };
  const root = createRoot(document.getElementById("root")!);
  const calls: string[] = [];
  const executionRef = `task:${"a".repeat(64)}`;
  const run = { run_ref: "modstore-review:fixture", pending_id: "pending:fixture" };
  modStoreReviewRuntime.list = async () => { calls.push("list"); return [run]; };
  modStoreReviewRuntime.get = async (ref) => {
    calls.push(`get:${ref}`);
    return { schema_version: "2.0", operation: "llm.task.get.result", execution_ref: executionRef,
      disposition: "final", error: null, task: { execution_ref: executionRef, lifecycle_state: "terminal",
        terminal_disposition: "blocked", errors: [{ code: "review_tool_denied", sanitized_summary: "not for UI" }] } };
  };
  modStoreReviewRuntime.persist = async () => { calls.push("persist"); throw new Error("unexpected persist"); };
  modStoreReviewRuntime.finishUnsuccessful = async (ref) => {
    assert.equal(ref, run.run_ref);
    calls.push("finish");
    return { ...run, finish_disposition: "terminal_report_dropped", terminal_disposition: "blocked",
      released: false, release_state: "not_released",
      original_loan: {phase:"admission_pending", root_observed:false, attempt_count:0},
      archive_material_coverage: {text_members_required:4, text_members_covered:0, handbook_covered:false} };
  };
  function button(label: string) {
    const found = [...document.querySelectorAll<HTMLButtonElement>("button")].find(value => value.textContent?.trim() === label);
    assert.ok(found, label);
    return found;
  }
  try {
    await act(async () => root.render(<ModStoreReviewPanel records={[]} onInstalled={async () => { calls.push("install"); }} />));
    assert.doesNotMatch(document.body.textContent ?? "", /审查错误码/u);
    await act(async () => button("读取状态").click());
    assert.match(document.body.textContent ?? "", /terminal · blocked.*审查错误码：review_tool_denied/u);
    assert.doesNotMatch(document.body.textContent ?? "", /not for UI/u);
    assert.match(document.body.textContent ?? "", /原授权尚未确认归还/u);
    assert.equal(button("保存审查材料并归还").disabled, true);
    assert.deepEqual(calls, ["list", `get:${run.run_ref}`]);
    await act(async () => button("结束未通过的本次审查").click());
    assert.match(document.body.textContent ?? "", /原未通过报告已确认丢弃/u);
    assert.match(document.body.textContent ?? "", /本次未确认归还/u);
    assert.match(document.body.textContent ?? "", /等待原任务绑定；原生工具尝试：0/u);
    assert.match(document.body.textContent ?? "", /完整读取的文本成员：0\/4/u);
    assert.match(document.body.textContent ?? "", /手册：未完整覆盖/u);
    assert.deepEqual(calls, ["list", `get:${run.run_ref}`, "finish"]);
  } finally {
    await act(async () => root.unmount());
    Object.assign(modStoreReviewRuntime, originals);
    for (const [key, descriptor] of previous) {
      if (descriptor) Object.defineProperty(globalThis, key, descriptor);
      else Reflect.deleteProperty(globalThis, key);
    }
    dom.window.close();
  }
});

test("local warehouse stays available without remote discovery and only reconciles an unknown delivery", async () => {
  const dom = new JSDOM("<!doctype html><div id='root'></div>", { url: "https://preview.invalid/" });
  const previous = new Map<string, PropertyDescriptor | undefined>();
  for (const [key, value] of Object.entries({ window: dom.window, document: dom.window.document,
    HTMLElement: dom.window.HTMLElement, IS_REACT_ACT_ENVIRONMENT: true })) {
    previous.set(key, Object.getOwnPropertyDescriptor(globalThis, key));
    Object.defineProperty(globalThis, key, { configurable: true, writable: true, value });
  }
  const { createRoot } = await import("react-dom/client");
  const { ModStorePanel } = await import("../src/components/mod-store/mod-store-panel.js");
  const { modStoreRuntime } = await import("../src/platform/mod-store-runtime.js");
  const { modStoreOwnedArchiveRuntime, modStoreReviewRuntime } = await import("../src/platform/mod-store-review-runtime.js");
  const originals = { ...modStoreRuntime };
  const ownedOriginals = { ...modStoreOwnedArchiveRuntime };
  const reviewList = modStoreReviewRuntime.list;
  const document = dom.window.document as Document;
  const root = createRoot(document.getElementById("root")!);
  const hash = "a".repeat(64);
  const candidate: ModPendingInstallRecord = {
    pending_id: `archive.${hash}`, zip_reference_id: `archive.zip.${hash}`, status: "awaiting_user_confirmation", imported_at_unix_ms: 1,
    package: { schema_version: 1, package_kind: "conversation_plugin", package_id: "fixture.plugin", display_name: "本地插件",
      version_label: "1", zip_sha256: hash, zip_size_bytes: 100, description: "", install_handbook_ref: "handbooks/conversation_plugin_install.md" },
  };
  const unrelated: ModPendingInstallRecord = { ...candidate, pending_id: "archive.other",
    package: { ...candidate.package, package_id: "fixture.other", display_name: "另一候选" } };
  const review = { review_id: "original-review", result_summary: "原审查结果", accepted_ack_stored: true,
    binding: { pending_id: candidate.pending_id, package_kind: "conversation_plugin" as const, package_id: "fixture.plugin",
      version: "1", zip_sha256: hash, owner_content_sha256: "b".repeat(64), handbook_ref: candidate.package.install_handbook_ref } };
  let records: ModPendingInstallRecord[] = [];
  let remoteCalls = 0;
  let statusReads = 0;
  let deliveries = 0;
  let projectionReads = 0;
  const noRemote = async () => { remoteCalls++; throw new Error("remote repository must remain inactive"); };
  modStoreRuntime.pendingList = async () => ({ records });
  modStoreRuntime.handbookList = async () => ({ handbooks: [] });
  modStoreRuntime.officialRepositoryHealth = noRemote;
  modStoreRuntime.repositoryPackageList = noRemote;
  modStoreRuntime.repositoryPackageDownload = noRemote;
  modStoreReviewRuntime.list = async () => [];
  modStoreOwnedArchiveRuntime.importZip = async (request) => {
    assert.match(request, /^mod-import:/u);
    records = [candidate, unrelated];
    return candidate;
  };
  modStoreOwnedArchiveRuntime.status = async (pendingId) => {
    assert.equal(pendingId, candidate.pending_id);
    if (++statusReads === 1) return { state: "review", reviews: [review], receipt: null };
    records = [unrelated];
    return { state: "registered", reviews: [], receipt: { delivery_id: "c".repeat(32), package_kind: "conversation_plugin",
      package_id: "fixture.plugin", version: "1", owner_content_sha256: review.binding.owner_content_sha256,
      owner_record_ref: "original-receipt", active: false } };
  };
  modStoreOwnedArchiveRuntime.deliver = async (pendingId, reviewId) => {
    assert.deepEqual([pendingId, reviewId], [candidate.pending_id, review.review_id]);
    deliveries++;
    throw new Error("original reply lost");
  };
  function button(label: string) {
    const found = [...document.querySelectorAll<HTMLButtonElement>("button")].find(value => value.textContent?.trim() === label);
    assert.ok(found, label);
    return found;
  }
  function reviewButtons() {
    return [...document.querySelectorAll<HTMLButtonElement>('[aria-label="对话插件和北辰序轨交付"] .mod-store-row button')];
  }
  async function click(label: string) { await act(async () => button(label).click()); }
  try {
    await act(async () => root.render(<ModStorePanel onRefreshInstalledWorkspace={async () => { projectionReads++; }} />));
    assert.match(document.body.textContent ?? "", /未配置远端仓库/u);
    assert.equal(button("导入组件 ZIP").disabled, false);
    await click("导入插件或序轨 ZIP");
    assert.match(document.body.textContent ?? "", /已取得 本地插件/u);
    assert.equal(deliveries, 0);
    await click("查看审阅与交付");
    assert.equal(deliveries, 0);
    await click("确认本机交付");
    assert.equal(deliveries, 1);
    assert.equal(button("确认本机交付").disabled, true);
    assert.deepEqual(reviewButtons().map(item => item.disabled), [false, true]);
    await click("核对原交付");
    assert.match(document.body.textContent ?? "", /original-receipt · 未启用/u);
    assert.equal(deliveries, 1);
    assert.equal(statusReads, 2);
    assert.equal(projectionReads, 1);
    assert.equal(remoteCalls, 0);
    assert.deepEqual(reviewButtons().map(item => item.disabled), [false]);
  } finally {
    await act(async () => root.unmount());
    Object.assign(modStoreRuntime, originals);
    Object.assign(modStoreOwnedArchiveRuntime, ownedOriginals);
    modStoreReviewRuntime.list = reviewList;
    for (const [key, descriptor] of previous) {
      if (descriptor) Object.defineProperty(globalThis, key, descriptor);
      else Reflect.deleteProperty(globalThis, key);
    }
    dom.window.close();
  }
});

test("distribution import distinguishes native format rejection, unknown outcome and cancellation", async () => {
  const dom = new JSDOM("<!doctype html><div id='root'></div>", { url: "https://preview.invalid/" });
  const previous = new Map<string, PropertyDescriptor | undefined>();
  for (const [key, value] of Object.entries({ window: dom.window, document: dom.window.document,
    HTMLElement: dom.window.HTMLElement, IS_REACT_ACT_ENVIRONMENT: true })) {
    previous.set(key, Object.getOwnPropertyDescriptor(globalThis, key));
    Object.defineProperty(globalThis, key, { configurable: true, writable: true, value });
  }
  const { createRoot } = await import("react-dom/client");
  const { ModStorePanel } = await import("../src/components/mod-store/mod-store-panel.js");
  const { modStoreRuntime } = await import("../src/platform/mod-store-runtime.js");
  const { modStoreReviewRuntime } = await import("../src/platform/mod-store-review-runtime.js");
  const originals = { ...modStoreRuntime };
  const reviewList = modStoreReviewRuntime.list;
  const document = dom.window.document as Document;
  const root = createRoot(document.getElementById("root")!);
  const hash = "a".repeat(64);
  let pendingReads = 0;
  let installRefreshes = 0;
  let failure: string | undefined;
  let refreshFails = false;
  let data: unknown = { status: "cancelled" };
  const calls: string[] = [];
  modStoreRuntime.pendingList = async () => {
    pendingReads++;
    if (refreshFails) throw new DesktopRuntimeError("mod_store.distribution_invalid", "");
    return { records: [] };
  };
  modStoreRuntime.handbookList = async () => ({ handbooks: [] });
  modStoreReviewRuntime.list = async () => [];
  Object.defineProperty(dom.window, "__TAURI_INTERNALS__", { value: {
    invoke: async (command: string, { request }: { request: CommandEnvelope<unknown> }) => {
      calls.push(command);
      if (failure) throw failure;
      return { protocol_version: request.protocol_version, trace: request.trace, command_id: request.command_id,
        outcome: { status: "succeeded", data } };
    },
  } });

  const alert = () => document.querySelector('[role="alert"]')?.textContent;
  async function importZip() {
    const button = [...document.querySelectorAll("button")].find(item => item.textContent?.trim() === "导入分发 ZIP");
    assert.ok(button);
    assert.equal(button.disabled, false);
    await act(async () => button.click());
  }
  try {
    await act(async () => root.render(<ModStorePanel onRefreshInstalledWorkspace={async () => { installRefreshes++; }} />));
    assert.equal(pendingReads, 1);

    failure = "mod_store.distribution_invalid";
    await importZip();
    assert.match(alert() ?? "", /不是有效的易辰分发包。未导入或安装/u);
    assert.equal(pendingReads, 1);

    failure = "mod_store.distribution_unavailable";
    await importZip();
    assert.match(alert() ?? "", /未确认分发包导入结果/u);
    assert.equal(pendingReads, 1);

    failure = undefined;
    await importZip();
    assert.equal(alert(), undefined);
    assert.equal(pendingReads, 1);

    data = { status: "candidate", pending_id: `archive.${hash}`, original_sha256: hash, name: "Fixture" };
    refreshFails = true;
    await importZip();
    assert.match(alert() ?? "", /列表刷新失败；候选回执已收到，不必再次导入/u);
    assert.match(document.body.textContent ?? "", /已核对候选：Fixture。未安装或启用/u);
    assert.equal(pendingReads, 2);
    assert.equal(installRefreshes, 0);
    assert.deepEqual(calls, Array(4).fill("mod_store_distribution_import"));
  } finally {
    await act(async () => root.unmount());
    Object.assign(modStoreRuntime, originals);
    modStoreReviewRuntime.list = reviewList;
    for (const [key, descriptor] of previous) {
      if (descriptor) Object.defineProperty(globalThis, key, descriptor);
      else Reflect.deleteProperty(globalThis, key);
    }
    dom.window.close();
  }
});
