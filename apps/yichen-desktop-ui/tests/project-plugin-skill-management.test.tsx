import assert from "node:assert/strict";
import { createRequire } from "node:module";
import { test } from "node:test";
import { act, type ReactNode } from "react";
import { ComponentProjectManagement } from "../src/components/component-project-management.js";
import { InteractiveConversationProvider, InteractiveWorkbenchPage, InteractiveWorkbenchSidebar } from "../src/modules/conversation/interactive-workbench.js";
import { ProjectPluginCreate } from "../src/modules/conversation/project-plugin-create.js";
import { createInteractiveConversationRuntime } from "../src/platform/interactive-conversation-runtime.js";
import { createProjectPluginRuntime } from "../src/platform/interactive-project-plugin-runtime.js";
import { DesktopRuntimeError } from "../src/platform/ipc-client.js";
import { createProjectPluginArchiveRuntime } from "../src/platform/project-plugin-archive-runtime.js";
import type { ProjectPluginBoundSkill, ProjectPluginSkillOperation } from "../src/platform/project-plugin-skill-runtime.js";

const projectId = "a".repeat(32), pluginId = "b".repeat(32), grant = "c".repeat(32), mutationId = "d".repeat(32);
const base = { project_id: projectId, plugin_id: pluginId, mutation_id: mutationId, expected_revision: 4 };
const firstSkill = { slot: "skill-1", name: "layout-notes", bound: true, current: true, registration_status: "current",
  workbench_available: false, beichen_available: true } satisfies ProjectPluginBoundSkill;
const secondSkill = { slot: "skill-2", name: "paint-panels", bound: true, current: true, registration_status: "current",
  workbench_available: true, beichen_available: true } satisfies ProjectPluginBoundSkill;
const bound = { plugin_id: pluginId, state: "active", name: "本机绘画项目", purpose: "保存作者提供的绘画流程。",
  directory_access: {}, grants_complete: false };
const view = (revision: number, options: Record<string, unknown> = {}) => ({ project_id: projectId, revision, binding: bound, ...options });
const noPages = (revision: number) => ({ project_id: projectId, plugin_id: pluginId, project_revision: revision,
  pages_revision: "0".repeat(64), pages: [] });
const malformed = { code: "conversation.framework.project_plugin_archive_skill_response_unconfirmed" };

test("Skill adapter checks binding context, unique slots and the exact mutation receipt", async () => {
  const original = { action: "remove", request: { ...base, slot: "skill-2" } } as const;
  let reply: unknown = view(4, { binding: { ...bound, archive_skills: [firstSkill, secondSkill] }, skill_change_pending: original });
  const calls: unknown[] = [];
  const runtime = createProjectPluginRuntime(async (command, operation, payload) => {
    assert.equal(command, operation.replaceAll(".", "_"));
    calls.push(payload);
    return reply;
  });
  const parsed = await runtime.view(projectId);
  assert.deepEqual(parsed.binding?.archive_skills, [firstSkill, secondSkill]);
  assert.deepEqual(parsed.skill_change_pending, original);
  for (const invalid of [
    view(4, { binding: { ...bound, archive_skills: [firstSkill, { ...secondSkill, slot: "skill-1" }] } }),
    view(4, { binding: { ...bound, archive_skills: [{ ...firstSkill, current: false, beichen_available: true }] } }),
    view(4, { skill_change_pending: { ...original, request: { ...original.request, plugin_id: "other" } } }),
    view(4, { skill_change_pending: { ...original, request: { ...original.request, path: "untrusted.zip" } } }),
  ]) {
    reply = invalid;
    await assert.rejects(runtime.view(projectId), malformed);
  }
  reply = { status: "committed", ...base, mutation_id: "e".repeat(32), committed_revision: 5 };
  await assert.rejects(runtime.skills!.mutate(original), malformed);
  reply = { status: "committed", ...base, committed_revision: 5 };
  assert.deepEqual(await runtime.skills!.receipt(original), { status: "committed" });
  assert.deepEqual(calls.at(-2), original.request);
  assert.deepEqual(calls.at(-1), original);
});

test("private cleanup evidence is shared across immediate and queried commits, but never substitutes for a commit", async () => {
  const release = { action: "release", request: base } as const;
  const remove = { action: "remove", request: { ...base, slot: "skill-2" } } as const;
  const cleanup = { removed: 2, absent: 1, retained: 1 };
  const committed = { status: "committed", ...base, committed_revision: 5 };
  let reply: unknown = { ...committed, private_material_cleanup: cleanup };
  const runtime = createProjectPluginRuntime(async () => reply);
  const expected = { status: "committed", privateMaterialCleanup: cleanup };
  assert.deepEqual(await runtime.mutate(release), expected);
  assert.deepEqual(await runtime.receipt(release), expected);
  assert.deepEqual(await runtime.skills!.mutate(remove), expected);
  assert.deepEqual(await runtime.skills!.receipt(remove), expected);
  for (const unconfirmed of [undefined, { removed: 0, absent: 0, retained: 0 }, { ...cleanup, retained: -1 },
    { ...cleanup, absent: 0.5 }, { ...cleanup, absent: 17 }, { ...cleanup, path: "unexpected" }]) {
    reply = { ...committed, private_material_cleanup: unconfirmed };
    assert.deepEqual(await runtime.receipt(release), { status: "committed" });
    assert.deepEqual(await runtime.skills!.mutate(remove), { status: "committed" });
  }
  reply = { ...committed, committed_revision: 4, private_material_cleanup: cleanup };
  await assert.rejects(runtime.mutate(release), { code: "conversation.framework.project_plugin_response_unconfirmed" });
  await assert.rejects(runtime.skills!.receipt(remove), malformed);
});

async function fixtureDom() {
  const { JSDOM } = createRequire(import.meta.url)("jsdom");
  const dom = new JSDOM("<!doctype html><div id='root'></div>", { url: "https://validation.invalid/", pretendToBeVisual: true });
  const doc = dom.window.document as Document;
  Object.defineProperties(dom.window.HTMLDialogElement.prototype, {
    showModal: { configurable: true, value(this: HTMLDialogElement) { this.open = true; } },
    close: { configurable: true, value(this: HTMLDialogElement) { this.open = false; } },
  });
  const previous = new Map<string, PropertyDescriptor | undefined>();
  for (const [name, value] of Object.entries({ window: dom.window, document: doc, IS_REACT_ACT_ENVIRONMENT: true })) {
    previous.set(name, Object.getOwnPropertyDescriptor(globalThis, name));
    Object.defineProperty(globalThis, name, { configurable: true, writable: true, value });
  }
  const { createRoot } = await import("react-dom/client");
  const root = createRoot(doc.getElementById("root")!);
  const button = (label: string, area: ParentNode = doc) => [...area.querySelectorAll<HTMLButtonElement>("button")].find((entry) =>
    (entry.getAttribute("aria-label") ?? entry.textContent?.trim()) === label && entry.closest("[hidden]") === null);
  const click = (label: string, area?: ParentNode) => act(async () => {
    const target = button(label, area); assert.ok(target, label); target.click();
  });
  const input = (target: HTMLInputElement | HTMLTextAreaElement, value: string) => act(async () => {
    const prototype = target.tagName === "INPUT" ? dom.window.HTMLInputElement.prototype : dom.window.HTMLTextAreaElement.prototype;
    Object.getOwnPropertyDescriptor(prototype, "value")?.set?.call(target, value);
    target.dispatchEvent(new dom.window.Event("input", { bubbles: true }));
  });
  const page = () => { const result = doc.querySelector('[aria-label="项目插件首页"]'); assert.ok(result); return result; };
  const close = async () => {
    await act(async () => root.unmount());
    for (const [name, descriptor] of previous) {
      if (descriptor) Object.defineProperty(globalThis, name, descriptor);
      else Reflect.deleteProperty(globalThis, name);
    }
    dom.window.close();
  };
  return { doc, button, click, input, page, close, render: (node: ReactNode) => act(async () => root.render(node)) };
}

function projectRow(revision: number, manage: boolean) {
  return { project_id: projectId, parent_project_id: null, title: "绘画原项目", revision, has_directory: true,
    directory_display_path: "I:\\isolated\\paint", directories: [{ grant_ref: grant, display_path: "I:\\isolated\\paint" }],
    project_plugin: bound, created_at_unix_ms: 1, updated_at_unix_ms: 1,
    capabilities: { create_session: true, create_project: true, rename: true, delete: true,
      inspect_project_plugin: true, manage_project_plugin: manage, set_directories: true } };
}

test("Component management saves a blank project and opens its default settings without any Skill or ZIP call", async () => {
  const { doc, button, click, input, page, close, render } = await fixtureDom();
  const rootPick = "e".repeat(32), extraPick = "2".repeat(32), extraGrant = "8".repeat(32);
  const paths = ["I:\\isolated\\empty-paint", "I:\\isolated\\reference"];
  const binding = { ...bound, state: "prepared", name: "空白绘画工作室", purpose: "保存绘画项目。",
    directory_access: { [grant]: "read", [extraGrant]: "read_write" }, grants_complete: true };
  const operations: string[] = [];
  let picks = 0, saved = false;
  const runtime = createInteractiveConversationRuntime(async (_command, operation, payload) => {
    const request = payload as Record<string, unknown>;
    operations.push(operation);
    if (operation === "conversation.framework.project.list") return { next_cursor: null, projects: saved ? [{
      ...projectRow(1, true), title: binding.name, project_plugin: binding, directory_display_path: paths[0],
      directories: [{ grant_ref: grant, display_path: paths[0] }, { grant_ref: extraGrant, display_path: paths[1] }],
    }] : [] };
    if (operation === "conversation.framework.project.directory.select") {
      const index = picks++;
      assert.ok(index < paths.length);
      return { request_id: request.request_id, status: "selected", directory_selection_ref: [rootPick, extraPick][index],
        display_path: paths[index] };
    }
    if (operation === "conversation.framework.project.plugin.view") return view(1, { binding });
    if (operation === "conversation.framework.project.plugin.pages.list") return noPages(1);
    assert.equal(operation, "conversation.framework.project.plugin.create");
    assert.equal(saved, false);
    assert.deepEqual(request.directory_selections, { [rootPick]: "read", [extraPick]: "read_write" });
    assert.deepEqual(request.directory_order, [rootPick, extraPick]);
    saved = true;
    return { project_id: projectId, plugin_id: pluginId, mutation_id: request.mutation_id,
      publish_mutation_id: mutationId, revision: 1, directory_access: binding.directory_access };
  }, { nativeProjectPlugins: true });
  try {
    await render(<ComponentProjectManagement runtime={runtime} onCatalogChanged={async () => assert.fail("not a new component installation")} />);
    await click("创建组件");
    const choice = doc.querySelector<HTMLSelectElement>("dialog select")!;
    await act(async () => { choice.value = "project"; choice.dispatchEvent(new doc.defaultView!.Event("change", { bubbles: true })); });
    await click("继续");
    const dialog = doc.querySelector("dialog"); assert.ok(dialog?.open);
    const [blank, generate] = dialog.querySelectorAll<HTMLInputElement>('input[type="radio"]');
    assert.ok(blank?.checked && generate && !generate.checked);
    assert.equal(blank.closest("label")?.textContent?.trim(), "从空白创建");
    await input(dialog.querySelector("input")!, binding.name);
    await input(dialog.querySelector("textarea")!, binding.purpose);
    assert.equal(button("创建", dialog)?.disabled, true);
    await click("添加文件夹", dialog);
    await click("添加文件夹", dialog);
    assert.match(dialog.textContent ?? "", /项目根目录.*empty-paint.*附加目录.*reference/su);
    const [primary, additional] = dialog.querySelectorAll("select");
    assert.ok(primary && additional);
    assert.equal(primary.value, "read");
    assert.equal(additional.value, "read");
    await act(async () => { additional.value = "read_write"; additional.dispatchEvent(new doc.defaultView!.Event("change", { bubbles: true })); });
    await click("创建", dialog);
    assert.equal(doc.querySelector("dialog"), null);
    assert.equal(doc.querySelector('[role="status"]')?.textContent, "易辰项目已保存。");
    const settings = page();
    const tabs = [...settings.querySelectorAll('[role="tab"]')];
    assert.deepEqual(tabs.map(tab => [tab.textContent, tab.getAttribute("aria-selected")]), [["默认设置页", "true"]]);
    assert.match(settings.textContent ?? "", /项目设置.*empty-paint.*主目录.*reference.*附加目录.*尚未绑定完整 Skill.*默认设置页是当前首页/su);
    assert.doesNotMatch(settings.textContent ?? "", /旧导航 Skill：|查看旧包导航原稿/u);
    assert.equal(button("添加 Skill", settings)?.disabled, false);
    assert.equal(button("编辑插件资料", settings)?.disabled, false);
    assert.equal(operations.includes("conversation.framework.project.plugin.pages.list"), true);
    assert.deepEqual(operations.filter(op => !["conversation.framework.project.list", "conversation.framework.project.plugin.view",
      "conversation.framework.project.plugin.pages.list"].includes(op)), ["conversation.framework.project.directory.select",
      "conversation.framework.project.directory.select", "conversation.framework.project.plugin.create"]);
    await click("返回组件列表", settings);
    assert.match(doc.body.textContent ?? "", /空白绘画工作室易辰项目 · 已保存/u);
    assert.doesNotMatch(doc.body.textContent ?? "", /导航待核对/u);
  } finally { await close(); }
});

test("legacy navigation generation requires explicit selection and folder permissions", async () => {
  const { doc, button, click, input, close, render } = await fixtureDom();
  const writes: string[] = [], created: string[] = [];
  const runtime = createInteractiveConversationRuntime(async (_command, operation, payload) => {
    const request = payload as Record<string, unknown>;
    if (operation === "conversation.framework.project.directory.select") return { request_id: request.request_id, status: "selected",
      directory_selection_ref: grant, display_path: "I:\\isolated\\paint" };
    writes.push(operation);
    if (operation.endsWith(".create")) {
      assert.equal("directory_order" in request, false);
      assert.deepEqual(request.directory_selections, { [grant]: "read_write" });
      return { project_id: projectId, plugin_id: pluginId, mutation_id: request.mutation_id,
        publish_mutation_id: mutationId, revision: 1, directory_access: { [grant]: "read_write" } };
    }
    assert.equal(operation, "conversation.framework.project.plugin.update");
    assert.equal(request.mutation_id, mutationId);
    assert.deepEqual(request.directory_access, { [grant]: "read_write" });
    return { status: "committed", project_id: projectId, plugin_id: pluginId, mutation_id: request.mutation_id, committed_revision: 2 };
  }, { nativeProjectPlugins: true });
  try {
    await render(<ProjectPluginCreate runtime={runtime} onCreated={(id) => created.push(id)} onClose={() => assert.fail()} />);
    const dialog = doc.querySelector("dialog"); assert.ok(dialog?.open);
    const [blank, generate] = dialog.querySelectorAll<HTMLInputElement>('input[type="radio"]');
    assert.ok(blank?.checked && generate && !generate.checked);
    await input(dialog.querySelector("input")!, "绘画工作室");
    await input(dialog.querySelector("textarea")!, "按作者工作流使用项目。");
    await click("添加文件夹", dialog);
    assert.equal(button("创建", dialog)?.disabled, false);
    await act(async () => generate.click());
    assert.equal(button("创建", dialog)?.disabled, true, "the default read-only value is not implicit permission for legacy generation");
    const select = dialog.querySelector("select"); assert.ok(select);
    await act(async () => { select.value = "read_write"; select.dispatchEvent(new doc.defaultView!.Event("change", { bubbles: true })); });
    await click("创建", dialog);
    assert.deepEqual(created, [projectId]);
    assert.deepEqual(writes, ["conversation.framework.project.plugin.create", "conversation.framework.project.plugin.update"]);
  } finally { await close(); }
});

test("Workbench settings preserve legacy text, add one ZIP and reconcile a lost remove reply without replay", async () => {
  const { doc, button, click, page, close, render } = await fixtureDom();
  let revision = 4, limit = 1, cancelNext = true, reveal = false;
  let rows: ProjectPluginBoundSkill[] = [firstSkill];
  const written: { command: string; request: Record<string, unknown> }[] = [];
  const metadataWrites: unknown[] = [];
  const receipts: unknown[] = [];
  const archives: unknown[] = [];
  const runtime = createInteractiveConversationRuntime(async (command, operation, payload) => {
    assert.equal(command, operation.replaceAll(".", "_"));
    const request = payload as Record<string, unknown>;
    if (operation === "conversation.framework.project.list") return { projects: [projectRow(revision, true)], next_cursor: null };
    if (operation === "conversation.framework.session.list") return { sessions: [], next_cursor: null };
    if (operation === "conversation.framework.project.plugin.pages.list") return noPages(revision);
    if (operation === "conversation.framework.project.plugin.view") return view(revision,
      { binding: { ...bound, archive_skills: rows, archive_draft_present: true } });
    if (operation === "conversation.framework.project.plugin.skill.receipt") {
      receipts.push(payload);
      return reveal ? { status: "committed", ...written.at(-1)!.request, committed_revision: revision,
        private_material_cleanup: { removed: 0, absent: 0, retained: 1 } } : { status: "unknown" };
    }
    if (operation === "conversation.framework.project.plugin.update") {
      assert.equal(request.mode, "metadata_only");
      assert.equal("directory_access" in request, false);
      metadataWrites.push(request);
      return { status: "committed", ...request, committed_revision: ++revision };
    }
    assert.match(operation, /^conversation\.framework\.project\.plugin\.skill\.(add|remove)$/u);
    written.push({ command, request });
    assert.equal(request.expected_revision, revision);
    assert.equal(request.project_id, projectId);
    assert.equal(request.plugin_id, pluginId);
    assert.match(String(request.mutation_id), /^[a-f0-9]{32}$/u);
    if (operation.endsWith(".add")) {
      assert.deepEqual(Object.keys(request).sort(), ["expected_revision", "mutation_id", "plugin_id", "project_id"]);
      if (cancelNext) { cancelNext = false; return { status: "cancelled" }; }
      if (rows.length >= limit) throw new DesktopRuntimeError("conversation.framework.project_plugin_archive_skill_limit_exceeded", "");
      rows = [...rows, secondSkill];
      return { status: "committed", ...request, committed_revision: ++revision };
    }
    assert.equal(request.slot, "skill-1");
    rows = rows.filter((row) => row.slot !== request.slot);
    revision++;
    throw new DesktopRuntimeError("conversation.framework.project_plugin_archive_skill_result_unknown", "");
  }, { nativeProjectPlugins: true });
  const archival = createProjectPluginArchiveRuntime(async (_command, operation, payload) => {
    archives.push({ operation, payload });
    return operation.endsWith(".inspect_skill") ? { status: "unverified", summary: "旧作者的导航", navigation: "原稿不经 AI 改写。" } : { status: "cancelled" };
  });
  const open = () => click(bound.name, doc.querySelector('ul[aria-label="易辰项目插件"]')!);
  try {
    await render(<InteractiveConversationProvider active workspaceId="workspace" runtime={runtime} archiveRuntime={archival}>
      <InteractiveWorkbenchSidebar /><InteractiveWorkbenchPage localAvailable />
    </InteractiveConversationProvider>);
    await click("插件");
    await open();
    assert.match(page().textContent ?? "", /layout-notes.*序轨登记已核验.*项目绑定已绑定.*北辰可发现.*工作台不可借用/su);
    await click("查看旧包导航原稿", page());
    const original = page().querySelector<HTMLTextAreaElement>('textarea[aria-label="旧包导航原稿正文"]');
    assert.ok(original?.readOnly);
    assert.equal(original.value, "原稿不经 AI 改写。");
    assert.match(page().textContent ?? "", /旧包原稿 · 未验证、未登记/u);
    assert.doesNotMatch(page().textContent ?? "", /请使用 AI 校准/u);
    await click("添加 Skill", page());
    assert.match(page().textContent ?? "", /操作已取消，绑定未变更/u);
    assert.equal(written.length, 1);
    await click("添加 Skill", page());
    assert.match(page().textContent ?? "", /已达项目 Skill 绑定上限/u);
    limit = 2;
    await click("添加 Skill", page());
    assert.match(page().textContent ?? "", /paint-panels.*工作台可借用/su);
    assert.equal(written.length, 3);
    assert.equal(doc.querySelector("dialog"), null, "native selection and consent do not open a second UI confirmation");
    await click("编辑插件资料", page());
    const metadata = doc.querySelector("dialog"); assert.ok(metadata?.open);
    assert.equal(metadata.querySelector('input[type="checkbox"]'), null);
    await click("保存", metadata);
    assert.equal(metadataWrites.length, 1);
    await click("预览打包内容", page());
    assert.deepEqual(archives.at(-1), { operation: "conversation.framework.project.plugin.archive.preview_export",
      payload: { project_id: projectId, expected_revision: 6 } });

    await click("解除 layout-notes 的绑定", page());
    assert.ok(button("添加 Skill", page())?.disabled);
    assert.ok(button("预览打包内容", page())?.disabled);
    await click("返回对话", page());
    await open();
    await click("核对原 Skill 操作", page());
    assert.match(page().textContent ?? "", /未找到原回执/u);
    assert.equal(written.length, 4);
    assert.deepEqual(receipts, [{ action: "remove", request: written.at(-1)!.request }]);
    reveal = true;
    await click("核对原 Skill 操作", page());
    assert.match(page().querySelector('[role="status"]')?.textContent ?? "",
      /已解除这份项目 Skill 的绑定。项目私有副本：保留或未确认清理 1 项。请勿重复提交原操作。/u);
    assert.equal(button("核对原 Skill 操作", page()), undefined);
    assert.doesNotMatch(page().textContent ?? "", /layout-notes/u);
    assert.ok(button("解除 paint-panels 的绑定", page()));
    assert.equal(written.length, 4, "receipt reads never resend the remove command");
  } finally { await close(); }
});

test("Component settings enforce manage admission, cold-reconcile and distinguish an old release receipt from cleanup", async () => {
  const { doc, button, click, page, close, render } = await fixtureDom();
  const stored = { action: "add", request: base } satisfies ProjectPluginSkillOperation;
  const replies: unknown[] = [];
  let released = false;
  const runtime = (mayManage: boolean) => createInteractiveConversationRuntime(async (_command, operation, payload) => {
    if (operation === "conversation.framework.project.list") return { projects: released ? [] : [projectRow(4, mayManage)], next_cursor: null };
    if (operation === "conversation.framework.project.plugin.pages.list") return noPages(4);
    if (operation === "conversation.framework.project.plugin.view") return view(4,
      { binding: { ...bound, archive_draft_present: false, archive_skills: [{ ...firstSkill, bound: false, current: false,
        beichen_available: false, workbench_available: false, registration_status: "unavailable" }] },
      ...(replies.length === 0 ? { skill_change_pending: stored } : {}) });
    if (operation === "conversation.framework.project.plugin.release") {
      assert.ok(mayManage && !released);
      released = true;
      return { ...(payload as object), status: "committed", committed_revision: 5 };
    }
    assert.equal(operation, "conversation.framework.project.plugin.skill.receipt");
    replies.push(payload);
    return { status: "rejected" };
  }, { nativeProjectPlugins: true });
  try {
    await render(<ComponentProjectManagement runtime={runtime(false)} onCatalogChanged={async () => {}} />);
    await click(bound.name);
    assert.match(page().textContent ?? "", /序轨登记暂无法核对.*项目绑定已保存，待核对.*北辰未确认可发现.*工作台未确认可借用/su);
    assert.equal(button("添加 Skill", page()), undefined);
    assert.equal(button("核对原 Skill 操作", page()), undefined);
    assert.equal(button("还原为普通项目", page()), undefined);
    assert.equal(button("删除项目及对话", page()), undefined);
    assert.deepEqual(replies, []);
    await render(<ComponentProjectManagement key="owner" runtime={runtime(true)} onCatalogChanged={async () => {}} />);
    await click(bound.name);
    assert.ok(button("添加 Skill", page())?.disabled);
    await click("核对原 Skill 操作", page());
    assert.match(page().textContent ?? "", /原绑定已保留/u);
    assert.equal(button("添加 Skill", page())?.disabled, false);
    assert.deepEqual(replies, [stored]);
    await click("还原为普通项目", page());
    const release = doc.querySelector("dialog"); assert.ok(release?.open);
    await click("还原为普通项目", release);
    assert.match(doc.querySelector('[role="status"]')?.textContent ?? "",
      /已还原为普通项目，项目、会话和外部原件均保留。本次回执未确认项目私有副本的清理情况。/u);
    assert.equal(button("核对原操作"), undefined);
    assert.equal(button("继续原操作"), undefined);
  } finally { await close(); }
});
