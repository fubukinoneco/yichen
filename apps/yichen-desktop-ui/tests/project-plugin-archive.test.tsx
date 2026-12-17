import assert from "node:assert/strict";
import { createRequire } from "node:module";
import { test } from "node:test";
import { act, useState } from "react";
import { ProjectPluginArchiveDialog, useProjectPluginArchives } from "../src/modules/conversation/project-plugin-archive.js";
import { createProjectPluginArchiveRuntime, PROJECT_BUNDLE_V2 } from "../src/platform/project-plugin-archive-runtime.js";
import { createProjectPluginSkillLimitRuntime } from "../src/platform/project-plugin-skill-limit.js";

const project_id = "a".repeat(32);
const plugin_id = "b".repeat(32);
const preview_ref = "c".repeat(32);
const part = (present: boolean, size_bytes: number | null) => ({ present, size_bytes });
const sample = { status: "preview", preview_ref, name: "模板项目", purpose: "导航测试",
  presentations: { plugin: true, component: true }, roots: [{ slot: "root-1", label: "目录 1" }, { slot: "root-2", label: "目录 2" }],
  parts: { skill: part(true, 180), folders: part(true, 2048), chats: part(true, 480) } };
const packed = { ...sample, format: PROJECT_BUNDLE_V2, skill_limit: 1,
  skills: [{ slot: "skill-1", name: "painting-studio", sha256: "e".repeat(64), size_bytes: 180 }],
  pages: [{ page_id: "studio", title: "画室", entry: "index.html", asset_count: 2, size_bytes: 380 }],
  parts: { ...sample.parts, folders: part(false, null), pages: part(true, 380) } };

test("project archive IPC keeps local path selection native and rejects structurally invalid receipts", async () => {
  let result: unknown = sample;
  const calls: Array<[string, unknown]> = [];
  const runtime = createProjectPluginArchiveRuntime(async (command, operation, payload) => {
    assert.equal(command, operation.replaceAll(".", "_"));
    calls.push([operation.split(".").at(-1)!, payload]);
    return result;
  });
  assert.deepEqual(await runtime.previewExport(project_id, 1), sample);
  result = { ...sample, roots: [{ slot: "root-1", label: "目录 1" }, { slot: "root-1", label: "目录 2" }] };
  await assert.rejects(runtime.previewImport());
  result = { status: "saved" };
  assert.deepEqual(await runtime.save(preview_ref, { include_skill: true, include_folders: false, include_chats: false }), result);
  result = { status: "imported", project_id, plugin_id };
  assert.deepEqual(await runtime.import(preview_ref, "bind"), result);
  result = { status: "unverified", summary: "导航草稿", navigation: "读取目录中的 README" };
  assert.deepEqual(await runtime.inspectSkill(project_id, 2), result);
  assert.deepEqual(calls, [["preview_export", { project_id, expected_revision: 1 }], ["preview_import", {}],
    ["export", { preview_ref, include_skill: true, include_folders: false, include_chats: false }],
    ["import", { preview_ref, destination: "bind" }], ["inspect_skill", { project_id, expected_revision: 2 }]]);
});

test("a complete bundle cannot be confused with an old draft or an incomplete registration", async () => {
  let result: unknown = packed;
  const runtime = createProjectPluginArchiveRuntime(async () => result);
  assert.deepEqual(await runtime.previewImport(), packed);
  const pageOnly = { ...packed, skills: [], parts: { ...packed.parts, skill: part(false, 0) } };
  result = pageOnly; assert.deepEqual(await runtime.previewImport(), pageOnly);
  for (const invalid of [
    { ...packed, format: undefined }, { ...packed, skill_limit: 0 },
    { ...packed, pages: [{ ...packed.pages[0], page_id: "default-settings" }] },
    { ...packed, pages: [{ ...packed.pages[0], entry: "../project.html" }] },
    { ...packed, skills: [{ ...packed.skills[0], slot: "skill-2" }] },
    { ...pageOnly, pages: [], parts: { ...pageOnly.parts, pages: part(false, 0) } },
    { ...packed, parts: sample.parts },
  ]) { result = invalid; await assert.rejects(runtime.previewImport()); }
  result = { status: "already_imported", project_id, plugin_id, registered_skill_count: 1, bound_skill_count: 1, page_count: 1 };
  assert.deepEqual(await runtime.import(preview_ref, "bind"), { status: "already_imported", project_id, plugin_id, counts: { registered: 1, bound: 1, pages: 1 } });
  result = { status: "imported", project_id, plugin_id, registered_skill_count: 2, bound_skill_count: 1, page_count: 1 };
  await assert.rejects(runtime.import(preview_ref, "bind"));
  result = { status: "not_ready", reason: "skill_limit_exceeded", phase: "skills", skill_limit: 1 };
  assert.deepEqual(await runtime.import(preview_ref, "bind"), result);
});

test("the personal Skill limit requires an exact bounded settings receipt and expected revision", async () => {
  const calls: unknown[] = [];
  let response: unknown = { limit: 1, minimum: 1, maximum: 8, revision: 0 };
  const runtime = createProjectPluginSkillLimitRuntime(async (command, operation, payload) => {
    assert.equal(command, operation.replaceAll(".", "_")); calls.push(payload); return response;
  });
  assert.deepEqual(await runtime.read(), response);
  response = { limit: 2, minimum: 1, maximum: 8, revision: 1 };
  assert.deepEqual(await runtime.write(2, 0), response);
  await assert.rejects(runtime.write(3, 0));
  await assert.rejects(runtime.write(9, 1));
  assert.deepEqual(calls, [{}, { limit: 2, expected_revision: 0 }, { limit: 3, expected_revision: 0 }]);
});

test("packaging defaults to Skill only; import of a metadata-only archive binds original slots natively", async () => {
  const { JSDOM } = createRequire(import.meta.url)("jsdom");
  const dom = new JSDOM("<!doctype html><div id='root'></div>", { url: "https://validation.invalid/" });
  const doc = dom.window.document as Document;
  Object.defineProperties(dom.window.HTMLDialogElement.prototype, {
    showModal: { configurable: true, value(this: HTMLDialogElement) { this.open = true; } },
    close: { configurable: true, value(this: HTMLDialogElement) { this.open = false; } },
  });
  const globals = { window: dom.window, document: doc, IS_REACT_ACT_ENVIRONMENT: true };
  const old = Object.keys(globals).map((name) => [name, Object.getOwnPropertyDescriptor(globalThis, name)] as const);
  for (const [key, value] of Object.entries(globals)) Object.defineProperty(globalThis, key, { value, writable: true, configurable: true });
  const { createRoot } = await import("react-dom/client");
  const host = doc.getElementById("root")!; const react = createRoot(host);
  const calls: unknown[] = [];
  let complete = false;
  let imported: unknown = { status: "imported", project_id, plugin_id };
  const runtime = createProjectPluginArchiveRuntime(async (_command, operation, payload) => {
    if (operation.endsWith(".preview_export")) return complete ? packed : sample;
    if (operation.endsWith(".preview_import")) return complete ? packed : { ...sample, parts: { ...sample.parts, folders: part(false, null) } };
    calls.push(payload);
    return operation.endsWith(".export") ? { status: "saved" } : imported;
  });
  const owner = {};
  function Harness() {
    const controller = useProjectPluginArchives(runtime, owner);
    const [created, setCreated] = useState("");
    return <>
      <button onClick={() => void controller.previewExport({ project_id, revision: 1 })}>预览导出</button>
      <button onClick={() => void controller.previewImport()}>预览导入</button>
      <ProjectPluginArchiveDialog controller={controller} onImported={(value) => setCreated(value.project_id)} />
      <output>{created}{controller.notice}</output>
    </>;
  }
  async function click(label: string, parent: ParentNode = host) {
    const element = [...parent.querySelectorAll<HTMLButtonElement>("button")].find((button) => button.textContent?.trim() === label);
    assert.ok(element, label);
    await act(async () => element.click());
  }
  try {
    await act(async () => react.render(<Harness />));
    await click("预览导出");
    const exporting = host.querySelector("dialog"); assert.ok(exporting?.open);
    assert.deepEqual([...exporting.querySelectorAll<HTMLInputElement>("input[type=checkbox]")].map((el) => el.checked), [true, false, false]);
    assert.match(exporting.textContent ?? "", /当前项目的对话工作台记录/u);
    await click("保存 ZIP", exporting);
    assert.match(host.querySelector("output")?.textContent ?? "", /已保存/u);
    await click("预览导入");
    const importing = host.querySelector("dialog"); assert.ok(importing?.open);
    assert.match(importing.textContent ?? "", /2 个项目目录选择本机现有文件夹/u);
    assert.equal(importing.querySelector("select"), null);
    await click("导入", importing);
    assert.equal(host.querySelector("output")?.textContent, `${project_id}旧版项目包只保存导航草稿，未在序轨注册 Skill。`);
    assert.deepEqual(calls, [{ preview_ref, include_skill: true, include_folders: false, include_chats: false },
      { preview_ref, destination: "bind" }]);
    complete = true;
    await click("预览导出");
    const full = host.querySelector("dialog")!;
    assert.match(full.textContent ?? "", /painting-studio/);
    assert.deepEqual([...full.querySelectorAll<HTMLInputElement>("input[type=checkbox]")].map(el => el.checked), [false, false]);
    await click("保存 ZIP", full);
    assert.deepEqual(calls.at(-1), { preview_ref, include_skill: true, include_pages: true, include_folders: false, include_chats: false });
    await click("预览导入");
    await click("导入并绑定", host.querySelector("dialog")!);
    assert.match(host.querySelector("dialog")!.textContent ?? "", /回执与包内清单不一致/);
    const blocked = [...host.querySelectorAll("dialog button")].find(b => b.textContent?.trim() === "导入并绑定") as HTMLButtonElement;
    assert.ok(blocked.disabled); assert.doesNotMatch(host.querySelector("output")?.textContent ?? "", /已绑定 1 项/);
    await click("取消", host.querySelector("dialog")!);
    for (const [status, reason, expected] of [
      ["not_ready", "skill_not_staged", /尚未发起 Skill 注册.*同一份 ZIP/u],
      ["not_ready", "skill_not_applied", /重复导入不会重新注册/u],
      ["unknown", "skill_result_unknown", /核对原回执.*不会再次发起注册/u],
      ["unknown", "partial_retained", /导入中断/u],
    ] as const) {
      imported = { status, reason, phase: "skills" };
      await click("预览导入"); await click("导入并绑定", host.querySelector("dialog")!);
      assert.match(host.querySelector("dialog")!.textContent ?? "", expected);
      await click("取消", host.querySelector("dialog")!);
    }
    imported = { status: "already_imported", project_id, plugin_id, registered_skill_count: 1, bound_skill_count: 1, page_count: 1 };
    await click("预览导入"); await click("导入并绑定", host.querySelector("dialog")!);
    assert.match(host.querySelector("output")?.textContent ?? "", /已核对此前导入的项目：已绑定 1 项 Skill，已接入 1 个自制页/);
  } finally {
    await act(async () => react.unmount());
    for (const [key, value] of old) {
      if (value) Object.defineProperty(globalThis, key, value);
      else Reflect.deleteProperty(globalThis, key);
    }
    dom.window.close();
  }
});
