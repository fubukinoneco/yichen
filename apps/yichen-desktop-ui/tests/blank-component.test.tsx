import assert from "node:assert/strict";
import { createRequire } from "node:module";
import test from "node:test";
import { clearMocks, mockIPC } from "@tauri-apps/api/mocks";
import { act } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { BlankComponentCreate } from "../src/components/blank-component-create.js";
import { BlankComponentPage, BlankComponentSurface } from "../src/components/blank-component-page.js";

test("the default page shows the exact name and path as inert text", () => {
  const name = "<script>样例</script>";
  const path = String.raw`I:\易辰 Data\组件 A&B\project_` + "a".repeat(200);
  const html = renderToStaticMarkup(<BlankComponentPage name={name} path={path} />);
  assert.match(html, /<h1[^>]+>&lt;script&gt;样例&lt;\/script&gt;<\/h1>/u);
  assert.ok(html.includes(path.replace("&", "&amp;")));
  assert.doesNotMatch(html, /<(script|button|input)\b/u);
});

test("creation retries the same native request and the page loads only its live binding", async () => {
  const { JSDOM } = createRequire(import.meta.url)("jsdom");
  const dom = new JSDOM("<!doctype html><div id='root'></div>", { url: "https://validation.invalid/" });
  const doc = dom.window.document as Document;
  const previous = new Map<string, PropertyDescriptor | undefined>();
  for (const [name, value] of Object.entries({ window: dom.window, document: doc, IS_REACT_ACT_ENVIRONMENT: true })) {
    previous.set(name, Object.getOwnPropertyDescriptor(globalThis, name));
    Object.defineProperty(globalThis, name, { configurable: true, writable: true, value });
  }
  Object.defineProperty(dom.window.HTMLDialogElement.prototype, "showModal", { value(this: HTMLDialogElement) { this.open = true; } });
  Object.defineProperty(dom.window.HTMLDialogElement.prototype, "close", { value(this: HTMLDialogElement) { this.open = false; } });
  const { createRoot } = await import("react-dom/client");
  const root = createRoot(doc.getElementById("root")!);
  const requests: unknown[] = [];
  const info = { component_id: "local.blank.test", name: "工具箱", data_path: String.raw`I:\Data\组件\空白目录` };
  let released: ((value: typeof info) => void) | undefined;
  mockIPC((command, payload) => {
    if (command === "component_blank_create") {
      requests.push(payload);
      if (requests.length === 1) return Promise.reject(Error("IPC acknowledgement lost"));
      if (requests.length === 2) return Promise.reject("component.source_unavailable");
      if (requests.length === 4) return Promise.reject("component.blank_data_conflict");
      return info;
    }
    assert.equal(command, "component_blank_info");
    assert.deepEqual(payload, { componentId: info.component_id, bindingId: "binding-1", revision: 4 });
    return new Promise<typeof info>((resolve) => { released = resolve; });
  });
  const results: unknown[] = [];
  try {
    await act(async () => root.render(<BlankComponentCreate onCreated={(result) => results.push(result)} onClose={() => {}} />));
    const input = doc.querySelector("input")!;
    await act(async () => {
      Object.getOwnPropertyDescriptor(dom.window.HTMLInputElement.prototype, "value")!.set!.call(input, " 工具箱 ");
      input.dispatchEvent(new dom.window.Event("input", { bubbles: true }));
    });
    const form = doc.querySelector("form")!;
    const submit = () => form.dispatchEvent(new dom.window.Event("submit", { bubbles: true, cancelable: true }));
    await act(async () => { submit(); });
    assert.match(doc.querySelector('[role="alert"]')?.textContent ?? "", /未能确认/);
    await act(async () => { submit(); });
    assert.match(doc.querySelector('[role="alert"]')?.textContent ?? "", /组件目录暂时无法读取，本次请求未进入保存/);
    assert.equal(results.length, 0);
    await act(async () => { submit(); });
    assert.equal(requests.length, 3);
    assert.deepEqual(requests[0], requests[1]);
    assert.deepEqual(requests[0], requests[2]);
    assert.match((requests[0] as { requestId: string }).requestId, /^[0-9a-f-]{36}$/u);
    assert.equal((requests[0] as { name: string }).name, info.name);
    assert.deepEqual(results, [info]);
    for (const cancelled of [false, true]) {
      await act(async () => root.render(<BlankComponentSurface key={String(cancelled)} componentId={info.component_id} bindingId="binding-1" revision={4} />));
      assert.equal(doc.querySelector("code"), null);
      if (cancelled) await act(async () => root.render(null));
      await act(async () => released?.(info));
      assert.equal(doc.querySelector("code")?.textContent, cancelled ? undefined : info.data_path);
    }
    await act(async () => root.render(<BlankComponentCreate onCreated={(result) => results.push(result)} onClose={() => {}} />));
    await act(async () => {
      const replacement = doc.querySelector("input")!;
      Object.getOwnPropertyDescriptor(dom.window.HTMLInputElement.prototype, "value")!.set!.call(replacement, "新组件");
      replacement.dispatchEvent(new dom.window.Event("input", { bubbles: true }));
    });
    const retry = () => doc.querySelector("form")!.dispatchEvent(new dom.window.Event("submit", { bubbles: true, cancelable: true }));
    await act(async () => { retry(); });
    assert.match(doc.querySelector('[role="alert"]')?.textContent ?? "", /本次未创建，原数据已保留/);
    assert.equal(doc.querySelector<HTMLButtonElement>('button[type="submit"]')?.disabled, true);
    await act(async () => { retry(); });
    assert.equal(requests.length, 4);
    assert.deepEqual(results, [info]);
  } finally {
    await act(async () => root.unmount());
    clearMocks();
    dom.window.close();
    for (const [name, value] of previous) {
      if (value) Object.defineProperty(globalThis, name, value);
      else Reflect.deleteProperty(globalThis, name);
    }
  }
});
