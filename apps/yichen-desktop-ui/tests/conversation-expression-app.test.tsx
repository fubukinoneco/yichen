import assert from "node:assert/strict";
import { createRequire } from "node:module";
import test, { type TestContext } from "node:test";
import { act, type ReactNode } from "react";
import { ConversationContentBody } from "../src/ai/conversation-content.js";
import { appEntry } from "../src/ai/expression/app.js";
import {
  appRuntime,
  canRunAppAction,
  parseAppProgram,
  startApp,
  stepApp,
} from "../src/ai/expression/app-program.js";

const fixture = appEntry.example;
const fence = "\u0060".repeat(3);
const block = (item: unknown) =>
  `${fence}yc1\n${JSON.stringify(item)}\n${fence}`;

function compile(state: unknown, ...controls: readonly unknown[]) {
  const program = parseAppProgram({ ...fixture, state, controls });
  assert.ok(program);
  return program;
}

test("application grammar is closed and fails before creating an instance", () => {
  assert.ok(parseAppProgram(fixture));
  for (const rejected of [
    { ...fixture, version: 2 },
    { ...fixture, runtime: "arbitrary-js" },
    { ...fixture, entry: "index.html" },
    { ...fixture, dependencies: ["https://example.invalid/dependency.js"] },
    { ...fixture, preview: " " },
    { ...fixture, state: JSON.parse('{"__proto__":0}') },
    { ...fixture, state: { a: 1e40 } },
    { ...fixture, state: { a: "x".repeat(129) } },
    {
      ...fixture,
      controls: [{ type: "output", label: "Value", value: ["var", "foreign"] }],
    },
    {
      ...fixture,
      controls: [{ type: "output", label: "Value", value: ["call", "tool"] }],
    },
    {
      ...fixture,
      controls: [
        { type: "button", label: "Change", set: { step: "wrong kind" } },
      ],
    },
    {
      ...fixture,
      controls: [
        {
          type: "button",
          label: "Change",
          set: { step: 1 },
          when: ["var", "total"],
        },
      ],
    },
    {
      ...fixture,
      controls: [
        { type: "button", label: "Change", set: { step: 1 }, submit: true },
      ],
    },
    {
      ...fixture,
      controls: [
        {
          type: "output",
          label: "Value",
          value: "plain",
          src: "https://example.invalid",
        },
      ],
    },
    {
      ...fixture,
      controls: [
        { type: "slider", label: "Step", var: "step", min: 0, max: 5, step: 3 },
      ],
    },
    {
      ...fixture,
      controls: [
        { type: "choice", label: "Step", var: "step", options: ["a", "b"] },
      ],
    },
  ])
    assert.equal(parseAppProgram(rejected), null, JSON.stringify(rejected));

  const readout = (value: unknown) => ({
    type: "output",
    label: "Value",
    value,
  });
  const tree = (depth: number): unknown =>
    depth === 0 ? 1 : ["add", tree(depth - 1), tree(depth - 1)];
  const deep = Array.from({ length: 9 }).reduce<unknown>(
    (value) => ["not", value],
    false,
  );
  assert.equal(
    parseAppProgram({ ...fixture, controls: [readout(deep)] }),
    null,
  );
  assert.ok(parseAppProgram({ ...fixture, controls: [readout(tree(5))] }));
  assert.equal(
    parseAppProgram({
      ...fixture,
      controls: Array.from({ length: 4 }, () => readout(tree(5))),
    }),
    null,
  );
  assert.equal(
    parseAppProgram({
      ...fixture,
      controls: Array.from({ length: 13 }, () => readout(1)),
    }),
    null,
  );
});

test("only local gestures can apply finite values or guarded atomic state transitions", () => {
  const program = compile(
    { a: 1, b: 2, flag: false, side: "left", fraction: 0.1 },
    { type: "checkbox", label: "Locked", var: "flag" },
    { type: "choice", label: "Side", var: "side", options: ["left", "right"] },
    {
      type: "slider",
      label: "Level",
      var: "fraction",
      min: 0.1,
      max: 0.3,
      step: 0.1,
    },
    {
      type: "button",
      label: "Exchange",
      when: ["not", ["var", "flag"]],
      set: { a: ["var", "b"], b: ["var", "a"] },
    },
    {
      type: "button",
      label: "Invalid",
      set: { a: 8, fraction: ["div", 1, 0] },
    },
    { type: "button", label: "Out of domain", set: { side: "up" } },
    {
      type: "output",
      label: "Value",
      value: ["if", ["lt", ["var", "a"], ["var", "b"]], 42, ["div", 1, 0]],
    },
  );
  const initial = startApp(program);
  const exchange = program.controls[3];
  const result = program.controls[6];
  assert.ok(exchange?.type === "button" && result?.type === "output");
  assert.equal(
    result.value.read(initial),
    42,
    "unselected expression does not force an undefined value",
  );

  assert.equal(stepApp(program, initial, 2, 0.15), initial);
  assert.equal(stepApp(program, initial, 2, Infinity), initial);
  assert.equal(stepApp(program, initial, 1, "elsewhere"), initial);
  assert.equal(stepApp(program, initial, 90), initial);
  assert.deepEqual(stepApp(program, initial, 2, 0.3), [
    1,
    2,
    false,
    "left",
    0.3,
  ]);
  assert.deepEqual(stepApp(program, initial, 1, "right"), [
    1,
    2,
    false,
    "right",
    0.1,
  ]);

  const locked = stepApp(program, initial, 0, true);
  assert.ok(locked);
  assert.equal(canRunAppAction(exchange, locked), false);
  assert.equal(stepApp(program, locked, 3), locked);

  const swapped = stepApp(program, initial, 3);
  assert.ok(swapped);
  assert.deepEqual(swapped, [2, 1, false, "left", 0.1]);
  assert.equal(result.value.read(swapped), null);
  assert.equal(stepApp(program, swapped, 4), null);
  assert.equal(stepApp(program, swapped, 5), null);
  assert.deepEqual(
    swapped,
    [2, 1, false, "left", 0.1],
    "no write survives the failed action",
  );
  assert.deepEqual(startApp(program), [1, 2, false, "left", 0.1]);
});

async function mount(t: TestContext) {
  const { JSDOM } = createRequire(import.meta.url)("jsdom");
  const dom = new JSDOM("<!doctype html><div id='root'></div>", {
    url: "https://app-fixture.invalid/",
  });
  const document: Document = dom.window.document;
  const globals = {
    window: dom.window,
    document,
    navigator: dom.window.navigator,
    IS_REACT_ACT_ENVIRONMENT: true,
  };
  const previous = Object.keys(globals).map(
    (name) =>
      [name, Object.getOwnPropertyDescriptor(globalThis, name)] as const,
  );
  for (const [name, value] of Object.entries(globals))
    Object.defineProperty(globalThis, name, { configurable: true, value });
  const container = document.getElementById("root");
  assert.ok(container);
  const { createRoot } = await import("react-dom/client");
  const root = createRoot(container);
  t.after(async () => {
    await act(async () => root.unmount());
    dom.window.close();
    for (const [name, descriptor] of previous) {
      if (descriptor === undefined) Reflect.deleteProperty(globalThis, name);
      else Object.defineProperty(globalThis, name, descriptor);
    }
  });
  const command = (label: string, scope = "") =>
    [...container.querySelectorAll<HTMLButtonElement>(`${scope} button`)].find(
      (item) =>
        item.textContent === label || item.getAttribute("aria-label") === label,
    );
  const menu = async (scope: string, keyboard = false) => {
    const expression = container.querySelector<HTMLElement>(`${scope} .yc-expression`);
    assert.ok(expression, scope);
    await act(async () => {
      if (keyboard) {
        expression.focus();
        expression.dispatchEvent(new dom.window.KeyboardEvent("keydown", {
          key: "F10", shiftKey: true, bubbles: true, cancelable: true,
        }));
      } else {
        expression.dispatchEvent(new dom.window.MouseEvent("contextmenu", {
          button: 2, bubbles: true, cancelable: true,
        }));
      }
    });
    const popup = document.querySelector('body > [role="menu"]');
    assert.ok(popup, "the Expression menu is rendered outside the message");
    return [...popup.querySelectorAll<HTMLButtonElement>('button[role="menuitem"]')];
  };
  return {
    container,
    command,
    menu,
    render: (node: ReactNode) => act(async () => root.render(node)),
    click: (label: string, scope = "") =>
      act(async () => {
        const item = command(label, scope);
        assert.ok(item, label);
        item.click();
      }),
    clickMenu: async (label: string, scope: string, keyboard = false) => {
      const item = (await menu(scope, keyboard)).find((entry) => entry.textContent === label);
      assert.ok(item, label);
      await act(async () => item.click());
      assert.equal(document.querySelector('body > [role="menu"]'), null);
    },
  };
}

test("the shared message body stays static until explicit run and binds state to one view and source", async (t) => {
  const { container, command, menu, render, click, clickMenu } = await mount(t);
  let followUps = 0;
  let submits = 0;
  const node = (key: string, text: string, streaming = false) => (
    <ConversationContentBody
      assistant
      legacyText={text}
      expression={{
        identity: key,
        streaming,
        onFollowUp: () => {
          followUps++;
        },
      }}
    />
  );
  const app = block(fixture);
  const show = (text: string, streaming = false, key = "session/a") =>
    render(
      <form
        onSubmit={(event) => {
          event.preventDefault();
          submits++;
        }}
      >
        <section id="first">{node(key, text, streaming)}</section>
        <section id="second">{node("session/b", app)}</section>
      </form>,
    );
  const read = (scope: string) =>
    container.querySelector(`${scope} output`)?.textContent;

  await show(app, true);
  assert.match(
    container.querySelector("#first")?.textContent ?? "",
    /逐步观察累计距离/u,
  );
  assert.equal(command("运行应用", "#first"), undefined);
  assert.equal(command("查看源码", "#first"), undefined);
  assert.equal(read("#first"), undefined);
  assert.deepEqual((await menu("#first")).map((item) => item.textContent), ["放大"]);

  await show(app);
  assert.equal(read("#first"), undefined);
  const expression = () => container.querySelector<HTMLElement>("#first .yc-expression");
  assert.equal(expression()?.querySelector('[role="toolbar"]'), null);
  for (const label of ["针对这项追问", "查看源码", "复制可读内容", "放大"]) {
    assert.equal(command(label, "#first"), undefined);
  }
  assert.equal(container.ownerDocument.querySelector('body > [role="menu"]'), null);
  await click("运行应用", "#first");
  assert.equal(read("#first"), "0");
  await click("前进一步", "#first");
  assert.equal(read("#first"), "2");
  assert.equal(read("#second"), undefined);
  await click("运行应用", "#second");
  assert.equal(read("#second"), "0");
  await clickMenu("放大", "#first");
  assert.equal(expression()?.dataset.expanded, "true");
  assert.equal(read("#first"), "2");
  await clickMenu("缩小", "#first");
  assert.equal(expression()?.dataset.expanded, "false");
  await show(`${app}\n\nTail prose`);
  assert.equal(read("#first"), "2");
  assert.match(container.textContent ?? "", /Tail prose/u);

  await clickMenu("查看源码", "#first", true);
  assert.equal(read("#first"), undefined);
  assert.equal(expression()?.querySelector("pre > code")?.textContent, JSON.stringify(fixture));
  await clickMenu("返回预览", "#first");
  assert.equal(expression()?.querySelector("pre > code"), null);
  assert.equal(read("#first"), undefined);
  await click("运行应用", "#first");
  await click("前进一步", "#first");
  await click("重置应用", "#first");
  assert.equal(read("#first"), "0");
  await click("停止应用", "#first");
  assert.equal(read("#first"), undefined);

  await click("运行应用", "#first");
  await show(app, true);
  assert.equal(read("#first"), undefined);
  await show(app);
  assert.equal(read("#first"), undefined);
  await click("运行应用", "#first");
  await show(block({ ...fixture, state: { step: 3, total: 2 } }));
  assert.equal(
    read("#first"),
    undefined,
    "a new source never inherits the prior session",
  );
  await click("运行应用", "#first");
  assert.equal(read("#first"), "2");
  await show(app, false, "session/c");
  assert.equal(
    read("#first"),
    undefined,
    "an unrelated message or view never inherits state",
  );
  assert.equal(read("#second"), "0");
  await render(null);
  await show(app);
  assert.equal(
    read("#first"),
    undefined,
    "a reopened history begins with static content",
  );
  assert.equal(read("#second"), undefined);
  assert.equal(followUps, 0);
  assert.equal(submits, 0);
});

test("unsupported apps and a failed instance leave readable inert content without affecting their siblings", async (t) => {
  const { container, command, render, click } = await mount(t);
  const literal = "<b>https://example.invalid/a</b>";
  const app = block({
    type: "app",
    runtime: appRuntime,
    preview: literal,
    state: { n: 1 },
    controls: [
      { type: "output", label: "Literal", value: literal },
      { type: "button", label: "Undefined", set: { n: ["div", 1, 0] } },
    ],
  });
  const unsupported = block({
    ...fixture,
    runtime: "future-runtime",
    preview: "Readable static fallback",
  });
  const wrap = (value: string, assistant = true) => (
    <ConversationContentBody
      assistant={assistant}
      legacyText={value}
      expression={{ identity: "local-test", streaming: false }}
    />
  );
  await render(
    <>
      <section id="app">
        {wrap(`${app}\n\nNext part remains readable.`)}
      </section>
      <section id="other">{wrap(unsupported)}</section>
      <section id="literal">{wrap(app, false)}</section>
    </>,
  );
  const result = () => container.querySelector("#app output")?.textContent;
  assert.equal(command("运行应用", "#literal"), undefined);
  assert.equal(command("运行应用", "#other"), undefined);
  assert.match(
    container.querySelector("#other")?.textContent ?? "",
    /Readable static fallback/u,
  );
  await click("运行应用", "#app");
  assert.equal(result(), literal);
  assert.equal(
    container.querySelector(
      "#app :is(b, a, iframe, script, [href], [src], button:not([type=button]))",
    ),
    null,
  );
  await click("Undefined", "#app");
  assert.equal(result(), undefined);
  assert.match(
    container.querySelector("#app")?.textContent ?? "",
    /已停止.*Next part remains readable/su,
  );
  assert.ok(command("运行应用", "#app"));
  await click("运行应用", "#app");
  assert.equal(result(), literal);
});
