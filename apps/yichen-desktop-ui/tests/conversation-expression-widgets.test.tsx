import assert from "node:assert/strict";
import { createRequire } from "node:module";
import test, { type TestContext } from "node:test";
import { act, type ReactNode } from "react";
import { widgetEntries } from "../src/ai/expression/widgets.js";

function entry(type: string) {
  const value = widgetEntries.find((item) => item.type === type);
  assert.ok(value, type);
  return value;
}

function widget(type: string, input?: Readonly<Record<string, unknown>>) {
  const value = entry(type);
  const parsed = value.parse(input ?? value.example);
  assert.ok(parsed, type);
  return parsed;
}

async function mount(t: TestContext) {
  const { JSDOM } = createRequire(import.meta.url)("jsdom");
  const dom = new JSDOM("<!doctype html><div id='root'></div>", {
    url: "https://widget.invalid/",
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
  return {
    container,
    render: (content: ReactNode) => act(async () => root.render(content)),
    enter: (selector: string, value: string) =>
      act(async () => {
        const input = container.querySelector<HTMLInputElement>(selector);
        const setter = Object.getOwnPropertyDescriptor(
          dom.window.HTMLInputElement.prototype,
          "value",
        )?.set;
        assert.ok(input && setter, selector);
        setter.call(input, value);
        input.dispatchEvent(new dom.window.Event("input", { bubbles: true }));
      }),
    click: (selector: string) =>
      act(async () => {
        const target = container.querySelector<HTMLElement>(selector);
        assert.ok(target, selector);
        target.click();
      }),
  };
}

test("every registered widget's canonical example has a readable summary and renders a local view", async (t) => {
  const { container, render } = await mount(t);
  const types = widgetEntries.map(({ type }) => type);
  assert.deepEqual(types, [
    "sum",
    "quiz",
    "experiment",
    "timeline",
    "tree",
    "flow",
    "network",
    "columns",
    "table",
  ]);
  for (const value of widgetEntries) {
    assert.equal(value.example.type, value.type);
    const parsed = widget(value.type);
    assert.ok(parsed.summary.trim(), value.type);
    await render(parsed.render());
    assert.ok(
      container.querySelector(".yc-widget")?.textContent?.trim(),
      value.type,
    );
    assert.equal(
      container.querySelector(
        "script, iframe, [src], [href], button:not([type=button])",
      ),
      null,
    );
  }
});

test("the 311 calculator changes the local score and difference, rejects invalid input, and resets only itself", async (t) => {
  const { container, render, enter, click } = await mount(t);
  const parsed = widget("sum");
  let submits = 0;
  const view = (prose: string) => (
    <form
      onSubmit={(event) => {
        event.preventDefault();
        submits += 1;
      }}
    >
      <p>{prose}</p>
      <div data-calc="one">{parsed.render()}</div>
      <div data-calc="two">{parsed.render()}</div>
    </form>
  );
  await render(view("初始总分 370"));
  const result = (n: string) =>
    container.querySelector(`[data-calc=${n}] output`)?.textContent;
  assert.match(result("one") ?? "", /合计 370 分.*已达目标/u);
  const english = "[data-calc=one] .yc-widget__field:nth-child(2) input";
  await enter(english, "60");
  assert.match(result("one") ?? "", /合计 375 分.*超出 5 分/u);
  await render(view("初始总分 370。后续正文。"));
  assert.match(result("one") ?? "", /375/u);
  assert.match(result("two") ?? "", /370/u);
  assert.match(container.querySelector("p")?.textContent ?? "", /370/u);
  assert.match(parsed.summary, /合计 370 分/u);
  await enter(english, "101");
  assert.equal(
    container.querySelector(english)?.getAttribute("aria-invalid"),
    "true",
  );
  assert.equal(result("one"), "合计 未计算");
  await enter(english, "50");
  assert.match(result("one") ?? "", /合计 365 分.*还差 5 分/u);
  await click('[data-calc=one] button[aria-label="重置"]');
  assert.match(result("one") ?? "", /合计 370 分.*已达目标/u);
  assert.equal(submits, 0);
  await render(
    widget("sum", {
      inputs: [
        ["a", 0.1, 0, 1],
        ["b", 0.2, 0, 1],
      ],
      target: 0.3,
    }).render(),
  );
  assert.match(
    container.querySelector("output")?.textContent ?? "",
    /合计 0\.3目标 0\.3 · 已达目标/u,
  );
});

test("the proximity experiment binds both views to bounded local sliders without changing the plot scale", async (t) => {
  const { container, render, enter, click } = await mount(t);
  const parsed = widget("experiment");
  await render(parsed.render());
  const plot = container.querySelector("figure svg");
  assert.ok(plot);
  const circles = [...plot.querySelectorAll("circle")];
  assert.equal(circles.length, 20);
  const viewBox = plot.getAttribute("viewBox");
  const caption = () => container.querySelector("figcaption")?.textContent;
  const readout = () => container.querySelector("output strong")?.textContent;
  const vertical = () =>
    Number(circles[5]?.getAttribute("cy")) -
    Number(circles[0]?.getAttribute("cy"));
  const horizontal = () =>
    Number(circles[1]?.getAttribute("cx")) -
    Number(circles[0]?.getAttribute("cx"));
  assert.equal(vertical(), 20);
  assert.equal(horizontal(), 52);
  assert.equal(readout(), "0.384615384615");
  await enter(".yc-widget__field:first-child input", "60");
  await enter(".yc-widget__field:nth-child(2) input", "12");
  assert.equal(vertical(), 60);
  assert.equal(horizontal(), 12);
  assert.equal(plot.getAttribute("viewBox"), viewBox);
  assert.equal(readout(), "5");
  assert.match(caption() ?? "", /行距 60，列距 12/u);
  assert.match(parsed.summary, /行距 20，列距 52/u);
  await click('button[aria-label="重置"]');
  assert.equal(vertical(), 20);
  assert.equal(horizontal(), 52);
  assert.equal(readout(), "0.384615384615");
});

test("bounded experiments isolate undefined arithmetic from other views and handle slider endpoints", async (t) => {
  const { container, render, enter } = await mount(t);
  const compiled = widget("experiment", {
    inputs: [["x", "变化量", 0, -1, 1, 0.125]],
    views: [
      { type: "number", label: "倒数", value: ["div", 1, ["var", "x"]] },
      {
        type: "number",
        label: "幅度",
        value: ["max", 0.25, ["abs", ["var", "x"]]],
        unit: "V",
      },
      { type: "number", label: "溢出", value: ["mul", 1e300, 1e300] },
      {
        type: "dots",
        rows: 2,
        columns: 2,
        rowGap: ["add", 8, ["var", "x"]],
        columnGap: 8,
      },
    ],
  });
  await render(compiled.render());
  const values = () =>
    [...container.querySelectorAll("output strong")].map(
      (item) => item.textContent,
    );
  assert.deepEqual(values(), ["未定义", "0.25 V", "未定义"]);
  assert.equal(container.querySelectorAll("circle").length, 4);
  await enter('input[type="range"]', "0.125");
  assert.deepEqual(values(), ["8", "0.25 V", "未定义"]);
  await enter('input[type="range"]', "-1");
  assert.deepEqual(values(), ["-1", "1 V", "未定义"]);
  assert.equal(container.querySelectorAll("circle").length, 0);
  assert.match(
    container.querySelector("figure")?.textContent ?? "",
    /点距超出绘图区间/u,
  );
});

test("quiz requires a deliberate check and keeps its answer out of the initial projection", async (t) => {
  const { container, render, click } = await mount(t);
  const parsed = widget("quiz");
  assert.doesNotMatch(parsed.summary, /两个 2 相加/u);
  await render(parsed.render());
  assert.equal(
    container.querySelector<HTMLButtonElement>(".yc-widget__command")?.disabled,
    true,
  );
  await click("fieldset label:first-of-type input");
  assert.equal(
    container.querySelector(".yc-widget__feedback")?.textContent,
    "",
  );
  await click(".yc-widget__command");
  assert.match(container.textContent ?? "", /与预设答案不符/u);
  assert.doesNotMatch(container.textContent ?? "", /两个 2 相加/u);
  await click("fieldset label:nth-of-type(2) input");
  assert.equal(
    container.querySelector(".yc-widget__feedback")?.textContent,
    "",
  );
  await click(".yc-widget__command");
  assert.match(container.textContent ?? "", /符合预设答案.*两个 2 相加/u);
  await click('button[aria-label="重置"]');
  assert.equal(container.querySelector("input:checked"), null);
  assert.equal(
    container.querySelector(".yc-widget__feedback")?.textContent,
    "",
  );
  await render(null);
  await render(
    widget("quiz", { question: "先观察", options: ["A", "B"] }).render(),
  );
  assert.equal(container.querySelector(".yc-widget__command"), null);
});

test("general tables filter locally without reordering data; values shorthand follows the same path", async (t) => {
  const { container, render, enter, click } = await mount(t);
  const hostile = '<img src="https://fixture.invalid/x" onerror="alert(1)">';
  const parsed = widget("table", {
    columns: ["名称", "分数", "状态"],
    rows: [
      ["Ａlpha", 5, true],
      [hostile, null, false],
      ["Beta", 10, null],
    ],
  });
  await render(parsed.render());
  const table = container.querySelector("table");
  assert.ok(table);
  const names = () =>
    [...table.querySelectorAll("tbody tr td:first-child")].map(
      (item) => item.textContent,
    );
  const search = 'input[type="search"]';
  const count = () => container.querySelector("output")?.textContent;
  assert.deepEqual(names(), ["Ａlpha", hostile, "Beta"]);
  assert.equal(count(), "3 / 3 行");
  assert.equal(container.querySelector("img, [src], [onerror]"), null);
  await enter(search, "alpha");
  assert.deepEqual(names(), ["Ａlpha"]);
  assert.equal(count(), "1 / 3 行");
  await enter(search, "false");
  assert.deepEqual(names(), [hostile]);
  await enter(search, "missing");
  assert.deepEqual(names(), ["无匹配行"]);
  assert.equal(count(), "0 / 3 行");
  await click('button[aria-label="清除筛选"]');
  assert.deepEqual(names(), ["Ａlpha", hostile, "Beta"]);
  assert.equal(
    container.ownerDocument.activeElement,
    container.querySelector(search),
  );
  assert.equal(
    container
      .querySelector('[aria-label="数据表格"]')
      ?.getAttribute("tabindex"),
    "0",
  );
  assert.match(parsed.summary, /Ａlpha\t5\t是/u);
  await render(widget("table").render());
  assert.deepEqual(
    [...container.querySelectorAll("tbody tr td")].map(
      (item) => item.textContent,
    ),
    ["甲", "3", "乙", "5"],
  );
});

test("timeline, tree, columns and graph preserve the authored reading order and expose full text", async (t) => {
  const { container, render } = await mount(t);
  const longNode = "独立的较长节点名称需要完整换行显示".repeat(3);
  await render(
    <>
      {widget("timeline", {
        items: [
          ["后记", "先讲"],
          ["早年", "再回溯"],
        ],
      }).render()}
      {widget("tree").render()}
      {widget("columns").render()}
      {widget("flow", {
        nodes: [
          ["a", "开始"],
          ["b", "复查"],
        ],
        edges: [
          ["a", "b", "送审"],
          ["b", "a", "退回"],
          ["a", "a", "重复"],
        ],
      }).render()}
      {widget("network", {
        nodes: [
          ["a", "料件"],
          ["b", "工具"],
          ["isolated", longNode],
        ],
        edges: [["b", "a", "配用"]],
      }).render()}
    </>,
  );
  assert.deepEqual(
    [...container.querySelectorAll(".yc-widget__timeline li > span")].map(
      (item) => item.textContent,
    ),
    ["后记", "早年"],
  );
  assert.deepEqual(
    [...container.querySelectorAll(".yc-widget__tree > li > ul > li")].map(
      (item) => item.textContent,
    ),
    ["尝试与错误", "顿悟"],
  );
  assert.deepEqual(
    [...container.querySelectorAll(".yc-widget__columns dt")].map(
      (item) => item.textContent,
    ),
    ["桑代克", "苛勒"],
  );
  assert.equal(
    container.querySelectorAll(
      '.yc-widget__scroll[aria-label="流程图"] path[marker-end]',
    ).length,
    3,
  );
  assert.equal(
    container.querySelectorAll(
      '.yc-widget__scroll[aria-label="关系图"] path[marker-end]',
    ).length,
    0,
  );
  const isolated = container.querySelector<HTMLElement>(
    `.yc-widget__node[title="${longNode}"]`,
  );
  assert.equal(isolated?.textContent, longNode);
  assert.ok(Number.parseFloat(isolated?.style.blockSize ?? "0") > 44);
  assert.deepEqual(
    [...container.querySelectorAll(".yc-widget__relations li")].map(
      (item) => item.textContent,
    ),
    [
      "开始 → 复查 · 送审",
      "复查 → 开始 · 退回",
      "开始 → 开始 · 重复",
      "工具 ↔ 料件 · 配用",
    ],
  );
});

test("malformed shapes, wrong references, executable expressions and resource-sized data are rejected", () => {
  const deeplyNested = (depth: number): unknown =>
    depth ? ["abs", deeplyNested(depth - 1)] : 0;
  const inputs = [["x", "间距", 8, 8, 64]];
  const bad: [string, Record<string, unknown>][] = [
    ["sum", { inputs: [["超出", 25, 0, 20]] }],
    ["sum", { inputs: [["越界精度", 1.00000001, 0, 2]] }],
    ["quiz", { question: "Q", options: ["A", "B"], answer: 2 }],
    ["quiz", { question: "Q", options: ["A", "A"], answer: 1 }],
    [
      "experiment",
      {
        inputs,
        views: [{ type: "number", label: "坏", value: "eval('1 + 2')" }],
      },
    ],
    [
      "experiment",
      {
        inputs,
        views: [{ type: "number", label: "坏", value: ["var", "missing"] }],
      },
    ],
    [
      "experiment",
      {
        inputs,
        views: [{ type: "number", label: "坏", value: deeplyNested(12) }],
      },
    ],
    [
      "experiment",
      {
        inputs,
        views: [
          { type: "dots", rows: 30, columns: 4, rowGap: 8, columnGap: 8 },
        ],
      },
    ],
    [
      "experiment",
      {
        inputs: [["x", "间距", 9, 8, 64, 2]],
        views: [{ type: "number", label: "坏", value: 0 }],
      },
    ],
    ["timeline", { items: [["只剩日期"]] }],
    ["tree", { nodes: [{ label: "根", children: ["坏"] }] }],
    ["flow", { nodes: [["a", "输入"]], edges: [["a", "undeclared"]] }],
    [
      "network",
      {
        nodes: [
          ["a", "一"],
          ["a", "二"],
        ],
        edges: [],
      },
    ],
    ["columns", { columns: [["一列", "不足"]] }],
    ["table", { values: { 甲: Infinity } }],
    ["table", { columns: ["一", "二"], rows: [[3]] }],
    ["table", { columns: ["一"], rows: [[{ html: "<canvas>" }]] }],
    [
      "table",
      { columns: ["一"], rows: Array.from({ length: 121 }, () => [1]) },
    ],
  ];
  for (const [type, payload] of bad)
    assert.equal(
      entry(type).parse(payload),
      null,
      JSON.stringify({ type, ...payload }),
    );
});
