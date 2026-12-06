import assert from "node:assert/strict";
import { createRequire } from "node:module";
import { test } from "node:test";
import { act, useState } from "react";
import { ProjectPluginArchiveDialog, useProjectPluginArchives } from "../src/modules/conversation/project-plugin-archive.js";
import { createProjectPluginArchiveRuntime } from "../src/platform/project-plugin-archive-runtime.js";

const project_id = "a".repeat(32);
const plugin_id = "b".repeat(32);
const preview_ref = "c".repeat(32);
const part = (present: boolean, size_bytes: number | null) => ({ present, size_bytes });
const sample = { status: "preview", preview_ref, name: "模板项目", purpose: "导航测试",
  presentations: { plugin: true, component: true }, roots: [{ slot: "root-1", label: "目录 1" }, { slot: "root-2", label: "目录 2" }],
  parts: { skill: part(true, 180), folders: part(true, 2048), chats: part(true, 480) } };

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
  const runtime = createProjectPluginArchiveRuntime(async (_command, operation, payload) => {
    if (operation.endsWith(".preview_export")) return sample;
    if (operation.endsWith(".preview_import")) return { ...sample, parts: { ...sample.parts, folders: part(false, null) } };
    calls.push(payload);
    return operation.endsWith(".export") ? { status: "saved" } : { status: "imported", project_id, plugin_id };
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
    assert.equal(host.querySelector("output")?.textContent, `${project_id}未验证，请使用 AI 校准。`);
    assert.deepEqual(calls, [{ preview_ref, include_skill: true, include_folders: false, include_chats: false },
      { preview_ref, destination: "bind" }]);
  } finally {
    await act(async () => react.unmount());
    for (const [key, value] of old) {
      if (value) Object.defineProperty(globalThis, key, value);
      else Reflect.deleteProperty(globalThis, key);
    }
    dom.window.close();
  }
});
