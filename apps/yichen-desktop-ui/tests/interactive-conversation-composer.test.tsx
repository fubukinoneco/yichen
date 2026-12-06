import assert from "node:assert/strict";
import { createRequire } from "node:module";
import test from "node:test";
import { type ComponentProps, act, useState } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import {
  InteractiveConversationComposer,
  type InteractiveConversationInput,
} from "../src/modules/conversation/interactive-conversation-composer.js";
import type { ConversationModelCatalog, ConversationModelChoice } from "../src/modules/conversation/conversation-model-picker.js";
import { InteractiveContextIndicator } from "../src/modules/conversation/interactive-context-indicator.js";

const catalog: ConversationModelCatalog = {
  defaultModelRef: "fixture:default",
  models: [
    { modelRef: "fixture:default", displayName: "默认模型", channelName: "主渠道" },
    { modelRef: "fixture:alternative", displayName: "其他模型", channelName: "备用渠道" },
  ],
};

test("the disabled empty composer does not claim a permission or suppress actual unavailable status", () => {
  const props = {
    value: "", onChange: () => {}, catalog: null, choice: { kind: "default" } as const,
    onSelectModel: () => {},
  };
  const empty = renderToStaticMarkup(<InteractiveConversationComposer {...props} unavailableText={null} />);
  assert.match(empty, /aria-label="创建后确认审批模式"[^>]*disabled/u);
  assert.doesNotMatch(empty, /role="status"|请选择或新建会话/u);
  const unavailable = renderToStaticMarkup(<InteractiveConversationComposer {...props} unavailableText="此工作区不支持本机对话" />);
  assert.match(unavailable, /role="status"[^>]*>此工作区不支持本机对话/u);
  for (const [mode, label] of [
    ["auto_review", "帮我审批"], ["user_approval", "由我审批"], ["full", "完全允许操作"], ["custom", "自定义"],
  ] as const) {
    const actual = renderToStaticMarkup(<InteractiveConversationComposer {...props} unavailableText={null}
      permission={{ mode, onChange: () => {} }} />);
    assert.ok(actual.includes(`aria-label="审批模式：${label}"`));
    assert.ok(actual.includes(`<span>${label}</span>`));
  }
});

function required<T>(value: T | null | undefined): T {
  assert.ok(value !== null && value !== undefined);
  return value;
}

async function mountComposer() {
  const { JSDOM } = createRequire(import.meta.url)("jsdom");
  const dom = new JSDOM("<!doctype html><div id='root'></div>", { url: "https://preview.invalid/" });
  const document = dom.window.document as Document;
  const previous = new Map<string, PropertyDescriptor | undefined>();
  for (const [key, value] of Object.entries({ window: dom.window, document, IS_REACT_ACT_ENVIRONMENT: true })) {
    previous.set(key, Object.getOwnPropertyDescriptor(globalThis, key));
    Object.defineProperty(globalThis, key, { value, writable: true, configurable: true });
  }
  const { createRoot } = await import("react-dom/client");
  const root = createRoot(required(document.getElementById("root")));
  const dispose = async () => {
    await act(async () => root.unmount());
    dom.window.close();
    for (const [key, descriptor] of previous) {
      if (descriptor) Object.defineProperty(globalThis, key, descriptor);
      else Reflect.deleteProperty(globalThis, key);
    }
  };
  return { root, document, window: dom.window as Window & typeof globalThis, dispose };
}

test("context ring retains its footprint and exposes the exact used and remaining shares to keyboard users", async () => {
  const { root, document, window, dispose } = await mountComposer();
  try {
    await act(async () => root.render(<InteractiveContextIndicator value={{ context: undefined,
      window: 1000, input: 370, remaining: 630, remainingInput: 500, usedPercent: 37, inputLabel: "最近装配输入", inputDisplay: "约 370 tokens",
    }} />));
    const button = required(document.querySelector<HTMLButtonElement>('button[aria-label="上下文窗口"]'));
    const tooltip = required(document.getElementById(required(button.getAttribute("aria-describedby"))));
    const svg = required(button.querySelector('svg[aria-hidden="true"]'));
    assert.equal(svg.getAttribute("width"), "17");
    assert.equal(svg.getAttribute("height"), "17");
    assert.equal(svg.querySelector(".interactive-context-indicator__used")?.getAttribute("stroke-dasharray"), "37 100");
    await act(async () => button.focus());
    assert.equal(document.activeElement, button);
    assert.equal(tooltip.getAttribute("role"), "tooltip");
    assert.match(tooltip.textContent ?? "", /已用 37% · 剩余 63%/u);
    await act(async () => button.dispatchEvent(new window.KeyboardEvent("keydown", { key: "Escape", bubbles: true })));
    assert.equal(button.parentElement?.getAttribute("data-dismissed"), "true");
    assert.equal(document.activeElement, button);
    await act(async () => root.render(<InteractiveContextIndicator value={undefined} />));
    assert.equal(svg.querySelector(".interactive-context-indicator__used"), null);
    assert.doesNotMatch(tooltip.textContent ?? "", /%/u);
  } finally {
    await dispose();
  }
});

test("a selected smaller channel opens an amber hint before any turn without carrying it to a different channel", async () => {
  const { root, document, window, dispose } = await mountComposer();
  const capacity = { modelRef: "fixture-first", channel: 64_000, conversation: 512_000, source: "configured_context_window" };
  try {
    await act(async () => root.render(<InteractiveContextIndicator value={undefined} capacity={capacity} />));
    const indicator = required(document.querySelector(".interactive-context-indicator"));
    const button = required(indicator.querySelector("button"));
    assert.equal(indicator.getAttribute("data-warning-open"), "true");
    assert.match(indicator.textContent ?? "", /当前模型渠道上下文设置低于对话窗口上下文/u);
    assert.match(indicator.textContent ?? "", /512,000 tokens.*64,000 tokens/u);
    await act(async () => button.dispatchEvent(new window.KeyboardEvent("keydown", { key: "Escape", bubbles: true })));
    assert.equal(indicator.getAttribute("data-warning-open"), "false");
    await act(async () => root.render(<InteractiveContextIndicator value={undefined}
      capacity={{ ...capacity, modelRef: "fixture-unset", channel: null, source: "unknown" }} />));
    assert.equal(indicator.getAttribute("data-warning"), "false");
    await act(async () => root.render(<InteractiveContextIndicator value={undefined} capacity={{ ...capacity, channel: 96_000 }} />));
    assert.equal(indicator.getAttribute("data-warning-open"), "true");
    assert.match(indicator.textContent ?? "", /96,000 tokens/u);
  } finally {
    await dispose();
  }
});

test("the composer keeps default routing server-owned and offers only usable model choices", async () => {
  const { root, document, window, dispose } = await mountComposer();
  const sends: InteractiveConversationInput[] = [];
  function Fixture({ options, built = true }: Readonly<{ options: ConversationModelCatalog | null; built?: boolean }>) {
    const [choice, setChoice] = useState<ConversationModelChoice>({ kind: "default" });
    return <InteractiveConversationComposer value=" 测试消息 " onChange={() => {}} catalog={options}
      choice={choice} onSelectModel={setChoice} {...(built ? { onSend: (input) => sends.push(input) } : {})} />;
  }
  const send = () => required(document.querySelector<HTMLButtonElement>('button[aria-label="发送消息"]'));
  const model = () => required(document.querySelector<HTMLButtonElement>('button[aria-haspopup="listbox"]'));
  const option = (text: string) => required(Array.from(document.querySelectorAll<HTMLButtonElement>('[role="option"]')).find(
    (button) => button.querySelector("strong")?.textContent === text,
  ));
  const click = (button: HTMLButtonElement) => act(async () => button.click());
  const assertStatusAboveComposer = (message: string) => {
    const form = required(send().form);
    const status = required(document.getElementById(required(send().getAttribute("aria-describedby"))));
    assert.equal(status.getAttribute("role"), "status");
    assert.equal(status.textContent, message);
    assert.equal(status.nextElementSibling, form, "the status is a sibling before the input form");
    assert.equal(form.contains(status), false);
    assert.equal(send().disabled, true);
  };
  try {
    await act(async () => root.render(<Fixture options={null} />));
    assertStatusAboveComposer("没有可用的默认模型");
    assert.equal(model().disabled, true);
    await act(async () => root.render(<Fixture options={null} built={false} />));
    assertStatusAboveComposer("工作台对话暂未接入");
    assert.equal(sends.length, 0);

    await act(async () => root.render(<Fixture options={catalog} />));
    assert.equal(model().getAttribute("aria-label"), "选择模型：默认模型");
    await click(send());
    assert.equal(sends.length, 1);
    assert.deepEqual(sends[0], { text: "测试消息", modelRef: null, attachmentIds: [] });

    await act(async () => model().dispatchEvent(new window.KeyboardEvent("keydown", { key: "ArrowUp", bubbles: true })));
    assert.equal(model().getAttribute("aria-expanded"), "true");
    assert.equal(document.activeElement, option("默认模型"));
    assert.equal(option("默认模型").querySelector("small")?.textContent, "工作台默认");
    assert.equal(Array.from(document.querySelectorAll('[role="option"] strong'))
      .filter((item) => item.textContent === "默认模型").length, 1);
    await act(async () => document.activeElement?.dispatchEvent(new window.KeyboardEvent("keydown", { key: "End", bubbles: true })));
    assert.equal(document.activeElement, option("其他模型"));
    assert.equal(document.querySelectorAll('[role="option"]').length, 2);
    assert.equal(option("其他模型").querySelector("small")?.textContent, "备用渠道");
    await click(option("其他模型"));
    assert.equal(send().disabled, false);
    await click(send());
    assert.deepEqual(sends[1], { text: "测试消息", modelRef: "fixture:alternative", attachmentIds: [] });

    await act(async () => root.render(<Fixture options={{ ...catalog, models: catalog.models.slice(0, 1) }} />));
    assert.equal(send().disabled, true, "catalog revocation does not silently switch to the default");
    assert.match(model().textContent ?? "", /所选模型不可用/u);

    await act(async () => root.render(<Fixture options={{ ...catalog, defaultModelRef: "fixture:alternative" }} />));
    await click(model());
    assert.equal(option("其他模型").getAttribute("aria-selected"), "true", "an explicit choice now matching the default has one selected row");
    assert.equal(option("其他模型").querySelector("small")?.textContent, "工作台默认");
    await click(option("其他模型"));
    await click(send());
    assert.equal(sends.at(-1)?.modelRef, null, "selecting the combined default row follows the backend default");
  } finally {
    await dispose();
  }
});

test("active send switches from stop to the selected follow-up without sending or clearing on selection", async () => {
  const { root, document, window, dispose } = await mountComposer();
  const sends: { action: string; input: InteractiveConversationInput }[] = [];
  const selections: string[] = [];
  let stops = 0;
  function Fixture({ draft = "", working = true, canStop = true, canSteer = true, withFile = false }: Readonly<{
    draft?: string; working?: boolean; canStop?: boolean; canSteer?: boolean; withFile?: boolean;
  }>) {
    const [selected, setSelected] = useState<"queue" | "steer">("queue");
    const submission = !working ? "start" : selected === "steer" && canSteer ? "steer" : "queue";
    return <InteractiveConversationComposer value={draft} onChange={() => {}} catalog={catalog} choice={{ kind: "default" }}
      onSelectModel={() => {}} submission={submission}
      contextIndicator={<span aria-label="上下文用量" />}
      onSend={(input) => sends.push({ action: submission, input })}
      {...(!working ? {} : { followup: { canStop, canSteer, onStop: () => { stops += 1; }, onSelect: (mode) => {
        selections.push(mode);
        setSelected(mode);
      } } })}
      {...(!withFile ? {} : { files: { choosing: false, onChoose: () => {}, onRemove: () => {},
        items: [{ id: "fixture-file", displayName: "草稿.txt", sizeBytes: 10 }] } })} />;
  }
  const render = (props: ComponentProps<typeof Fixture>) => act(async () => root.render(<Fixture {...props} />));
  const findButton = (label: string) => document.querySelector<HTMLButtonElement>(`button[aria-label="${label}"]`);
  const button = (label: string) => required(findButton(label));
  const item = (label: string) => required(Array.from(document.querySelectorAll<HTMLButtonElement>('[role="menuitemradio"]')).find(
    (candidate) => candidate.textContent === label,
  ));
  const input = () => required(document.querySelector("textarea"));
  const click = (target: HTMLButtonElement) => act(async () => target.click());
  const key = (target: Element, value: string, init?: KeyboardEventInit) => act(async () => target.dispatchEvent(
    new window.KeyboardEvent("keydown", { key: value, bubbles: true, cancelable: true, ...init }),
  ));
  try {
    await render({ working: false, draft: "开始" });
    assert.equal(findButton("选择发送方式"), null);
    assert.equal(findButton("停止本轮"), null);
    const contextSlot = required(document.querySelector(".conversation-interactive-compose__context-slot"));
    assert.equal(contextSlot.nextElementSibling?.className, "conversation-model-picker");
    await click(button("发送消息"));
    assert.deepEqual(sends.map(({ action }) => action), ["start"]);

    await render({ draft: "  " });
    assert.equal(button("停止本轮").type, "button");
    assert.equal(findButton("选择发送方式"), null);
    await key(input(), "Enter");
    assert.equal(stops, 0, "empty Enter does not stop a turn");
    await click(button("停止本轮"));
    await render({ canStop: false });
    assert.equal(button("停止本轮").disabled, true);
    await click(button("停止本轮"));
    assert.equal(stops, 1);
    assert.equal(sends.length, 1, "stop never submits a message");

    await render({ draft: " 继续工作 " });
    assert.equal(button("排队发送").textContent, "排队");
    assert.equal(findButton("停止本轮"), null);
    const trigger = button("选择发送方式");
    assert.equal(trigger.previousElementSibling, button("排队发送"));
    await key(trigger, "ArrowUp");
    assert.equal(trigger.getAttribute("aria-expanded"), "true");
    assert.equal(document.activeElement, item("排队"));
    assert.equal(item("排队").getAttribute("aria-checked"), "true");
    await key(item("排队"), "ArrowDown");
    assert.equal(document.activeElement, item("插话"));
    await key(item("插话"), "Escape");
    assert.equal(trigger.getAttribute("aria-expanded"), "false");
    assert.equal(document.activeElement, trigger);
    await click(trigger);
    await click(item("插话"));
    assert.deepEqual(selections, ["steer"]);
    assert.equal(input().value, " 继续工作 ");
    assert.equal(sends.length, 1, "mode selection must not send");
    assert.equal(button("插话到本轮").textContent, "插话");
    await key(input(), "Enter", { shiftKey: true });
    await key(input(), "Enter", { isComposing: true });
    assert.equal(sends.length, 1, "Shift and IME Enter do not send");
    await key(input(), "Enter");
    assert.deepEqual(sends[1], { action: "steer", input: { text: "继续工作", modelRef: null, attachmentIds: [] } });

    await render({ working: false, draft: "新一轮" });
    assert.equal(findButton("插话到本轮"), null);
    await render({ draft: "下一条" });
    assert.equal(button("插话到本轮").disabled, false, "mode persists between drafts in the same session");
    await render({ withFile: true, draft: "  \n " });
    assert.equal(button("插话到本轮").disabled, true);
    assert.equal(findButton("停止本轮"), null, "an attachment draft must not become a stop command");
    await click(button("选择发送方式"));
    await click(item("排队"));
    assert.deepEqual(selections, ["steer", "queue"]);
    await click(button("排队发送"));
    assert.deepEqual(sends[2], { action: "queue", input: { text: "", modelRef: null, attachmentIds: ["fixture-file"] } });

    await render({ draft: "受限", canSteer: false });
    await click(button("选择发送方式"));
    assert.equal(item("插话").disabled, true);
    await click(item("插话"));
    assert.deepEqual(selections, ["steer", "queue"]);
    await act(async () => input().dispatchEvent(new window.Event("pointerdown", { bubbles: true })));
    assert.equal(document.querySelector('[role="menu"]'), null);
  } finally {
    await dispose();
  }
});

test("send, queue, and steer preserve an over-limit draft and submit the full edited UTF-8 boundary", async () => {
  const { root, document, window, dispose } = await mountComposer();
  const sent: InteractiveConversationInput[] = [];
  const tail = "\n中文\u{1f4ac}末尾";
  const exact = "a".repeat(24_576 - Buffer.byteLength(tail)) + tail;
  const oversized = `${exact}!`;
  try {
    for (const submission of ["start", "queue", "steer"] as const) {
      const items = submission === "steer" ? [] : [{ id: "image", displayName: "clipboard.png", sizeBytes: 68 }];
      const render = (value: string) => act(async () => root.render(<InteractiveConversationComposer value={value} onChange={() => {}}
        catalog={catalog} choice={{ kind: "default" }} onSelectModel={() => {}} onSend={(input) => sent.push(input)}
        submission={submission} files={{ items, choosing: false, onChoose: () => {}, onRemove: () => {} }} />));
      const input = () => required(document.querySelector("textarea"));
      const button = () => required(document.querySelector<HTMLButtonElement>('button[type="submit"]'));
      const before = sent.length;
      await render(oversized);
      assert.equal(input().getAttribute("maxlength"), null);
      assert.equal(input().value, oversized);
      assert.equal(input().disabled, false);
      assert.equal(input().getAttribute("aria-invalid"), "true");
      const error = required(document.getElementById(required(input().getAttribute("aria-describedby"))));
      assert.match(error.textContent ?? "", /24,576 字节（UTF-8）/u);
      assert.equal(error.getAttribute("role"), "alert");
      assert.equal(button().disabled, true);
      await act(async () => {
        button().click();
        input().dispatchEvent(new window.KeyboardEvent("keydown", { key: "Enter", bubbles: true, cancelable: true }));
        input().form?.requestSubmit();
      });
      assert.equal(sent.length, before, "none of the submit paths may write a prefix or an attachment-only message");

      await render("坏字符\u0000");
      assert.equal(button().disabled, true);
      assert.match(document.querySelector('[role="alert"]')?.textContent ?? "", /无法发送的字符/u);
      await render(` ${exact} `);
      assert.equal(input().hasAttribute("aria-invalid"), false);
      assert.equal(button().disabled, false);
      await act(async () => button().click());
      assert.equal(sent.length, before + 1);
      assert.deepEqual(sent.at(-1), { text: exact, modelRef: null, attachmentIds: items.map((item) => item.id) });
    }
  } finally {
    await dispose();
  }
});
