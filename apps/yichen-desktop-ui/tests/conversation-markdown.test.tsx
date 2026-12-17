import assert from "node:assert/strict";
import { createRequire } from "node:module";
import test, { type TestContext } from "node:test";
import { act, type ReactNode } from "react";
import { createRoot } from "react-dom/client";
import { ConversationContentBody } from "../src/ai/conversation-content.js";
import { ConversationMarkdown } from "../src/ai/conversation-markdown.js";
import { expressionEntries, parseExpression } from "../src/ai/expression/document.js";
import { ConversationTargets } from "../src/ai/conversation-targets.js";
import { InteractiveMessages } from "../src/modules/conversation/interactive-messages.js";
import { ConversationMessageContent, ConversationMessageCopy } from "../src/modules/conversation/conversation-message-content.js";
import { ConversationSurface } from "../src/modules/conversation/conversation-surface.js";
import { DesignCanvas, DesignWritingCanvas } from "../src/modules/conversation/design/design-canvas.js";
import { presentFrameworkOutputs } from "../src/modules/conversation/framework-conversation-state.js";
import { PersonalConversationSurface } from "../src/modules/conversation/personal-conversation.js";
import { interactiveCompletedRounds } from "../src/modules/conversation/interactive-rounds.js";
import { interactiveTurnKey, type InteractiveTranscriptRow } from "../src/modules/conversation/interactive-transcript.js";
import { RemoteBeichenConversation } from "../src/modules/conversation/remote-beichen-conversation.js";
import type { FrameworkMessage } from "../src/platform/framework-conversation-runtime.js";
import type { InteractiveTurn } from "../src/platform/interactive-conversation-runtime.js";
import type { WorkspaceCapabilityRuntimePort } from "../src/platform/remote-capability-runtime.js";
import { parseWorkbenchConversationLink } from "../src/platform/workbench-conversation-link.js";
import { createAuthenticatedServerRuntimeBundle } from "../src/platform/authenticated-server-runtime-bundle.js";
import { conversationContentLegacyBody, type ConversationContentV1 } from "../src/platform/conversation-content.js";
import { createPersonalConversationRuntime, type PersonalConversationAuthor } from "../src/platform/personal-conversation-runtime.js";
import type { WorkspacePageDeclaration, WorkspaceRemoteCapabilityInvokeRequest } from "../../../.tmp/yichen-contracts/index.js";

const fence = "\u0060\u0060\u0060";
const id = (digit: string) => digit.repeat(32);
const tightCjk = "**页面表示的用途：**该域名 **不建议的用途：**它本身";

function mount(t: TestContext) {
  const { JSDOM } = createRequire(import.meta.url)("jsdom");
  const dom = new JSDOM("<!doctype html><div id='root'></div>", { url: "https://validation.invalid/" });
  const document: Document = dom.window.document;
  const globals = { window: dom.window, document, navigator: dom.window.navigator, IS_REACT_ACT_ENVIRONMENT: true };
  const previous = Object.keys(globals).map((name) => [name, Object.getOwnPropertyDescriptor(globalThis, name)] as const);
  for (const [name, value] of Object.entries(globals)) Object.defineProperty(globalThis, name, { configurable: true, value });
  const container = document.getElementById("root")!;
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
    click: (selector: string) => act(async () => {
      const element = container.querySelector<HTMLButtonElement>(selector);
      assert.ok(element, selector);
      element.click();
    }),
  };
}

test("Workbench shares the native media slot but can only place a matched committed artifact", async t => {
  const { container, render } = mount(t);
  const ref = "artifact:" + "2".repeat(64);
  const marker = [fence + "yc1", JSON.stringify({type:"media",ref}), fence].join("\n");
  const row: InteractiveTranscriptRow = { kind: "message", key: "final", message: {
    turn_id: "1".repeat(32), turn_epoch: "2".repeat(32), role: "assistant", message_id: "3".repeat(32),
    channel:"final_answer", text:["前文",marker,"后文",marker].join("\n\n"), complete:true, nextPart:1, attachmentIds:[],
  } };
  const view = (value: string) => <InteractiveMessages rows={[row]} expressionScope="owner/session"
    renderDeliveries={(_, place) => place?.(value, <b>交付</b>) ? null : <b>交付</b>} />;
  await render(view(ref));
  assert.match(container.textContent ?? "", /前文交付后文/u);
  assert.equal(container.querySelectorAll("b").length, 1);
  await render(view("artifact:" + "1".repeat(64)));
  assert.equal(container.querySelector(".conversation-inline-delivery"), null);
  assert.equal(container.querySelectorAll("b").length, 1);
});

test("paired media renders only emphasis and line breaks without consuming blanks or nested media", async t => {
  const { container, render } = mount(t);
  const ref = "att_" + "a".repeat(32);
  const nestedRef = "att_" + "b".repeat(32);
  const media = new Map([[ref, <b key="verified">原件</b>], [nestedRef, <b key="nested">不应加载</b>]]);
  const block = (side: string, text: string) => [fence + "yc1", JSON.stringify({
    type: "media", ref, side, text, caption: "**人物肖像**",
  }), fence].join("\n");
  const inertLines = ["____（填空）____", "<a>这不是链接</a> [外链](https://probe.invalid/)",
    "![外图](https://probe.invalid/a.png)", fence + "yc1", JSON.stringify({ type: "media", ref: nestedRef }), fence];
  const literal = String.raw`字面 \*\*不是强调\*\*，未闭合 **也保留`;
  const prose = ["**先猜一猜：**写下 *一条线索*", "", ...inertLines, literal].join("\r\n");
  const display = ["先猜一猜：写下 一条线索", "", ...inertLines, "字面 **不是强调**，未闭合 **也保留"].join("\n");
  const text = [block("left", prose), block("right", "**暂停看一看**")].join("\n\n");
  const identity = "design/file/0";
  await render(<ConversationMarkdown text={text} expression={{ identity, streaming:false, media }} />);
  assert.equal(container.querySelectorAll(".conversation-media-pair__visual b").length, 2);
  const narrative = container.querySelector('[data-side="left"] p');
  assert.equal(narrative?.textContent, display);
  assert.equal(narrative?.querySelector("strong")?.textContent, "先猜一猜：");
  assert.equal(narrative?.querySelector("em")?.textContent, "一条线索");
  assert.equal(container.querySelector('[data-side="right"] p strong')?.textContent, "暂停看一看");
  assert.equal(container.querySelector(".conversation-media-pair__caption")?.textContent, "**人物肖像**");
  assert.equal(container.querySelector("a, img, video"), null);
  assert.doesNotMatch(container.textContent ?? "", /不应加载/u);
  await render(<ConversationMarkdown text={text} expression={{ identity: "owner/session", streaming:false, media }} />);
  assert.equal(container.querySelectorAll(".conversation-media-pair__visual b").length, 1);
  assert.equal(container.querySelectorAll(".conversation-media-narrative strong").length, 2);
  await render(<ConversationMarkdown text={text} expression={{ identity, streaming:false }} />);
  assert.equal(container.querySelector(".conversation-inline-delivery, img, video"), null);
  assert.equal(container.querySelector(".conversation-media-narrative")?.textContent, display);
});

test("only the design page and its writing preview opt in to bounded emphasis colors", async t => {
  const { container, render } = mount(t);
  const ref = "att_" + id("d");
  const media = new Map([[ref, <b key="picture">受管图</b>]]);
  const swatches = ["**:red[红光]**", ":violet[紫光]", ":teal[青光]", ":blue[蓝光]", ":amber[琥珀光]", ":green[绿光]"];
  const protectedText = [
    "` :red[代码内不变]`", String.raw`\(\text{:violet[formula]}\)`,
    "[链接 :amber[标签]](https://probe.invalid/)", ":red[参考]", "https://probe.invalid/:blue[地址内不变]",
    ":red[已有链接](https://probe.invalid/)", ":pink[不认识]", ":red[<b>不是纯文本</b>]", String.raw`\:red[转义不着色]`,
    `:green[${"长".repeat(33)}]`,
  ];
  const art = ["**暂停观察：**再看 :violet[紫色反光]", "", "____（填空）____ *保留斜体*",
    "` :red[并排代码]`", "https://probe.invalid/:blue[并排地址]", String.raw`\[`, ":amber[跨行数学]", String.raw`\]`,
    fence + "yc1", '{"type":"bar","title":":green[并排 JSON]","values":[["甲",3]]}', fence].join("\r\n");
  const chart = [fence + "yc1", JSON.stringify({ type: "bar", title: ":red[图内标题]", values: [["甲", 3]] }), fence].join("\n");
  const mediaBlock = [fence + "yc1", JSON.stringify({ type: "media", ref, side: "left", text: art }), fence].join("\n");
  const body = [swatches.join("、"), ...protectedText, "[参考]: https://probe.invalid/", chart, mediaBlock].join("\n\n");
  const file = { file_id: id("f"), title: "颜色样例", format: "chat" as const, revision: 1, page_count: 1, updated_at_ms: 0,
    pages: [{ title: ":red[章节标题原样]", body }] };
  const colors = () => [...container.querySelectorAll<HTMLElement>(".conversation-design-text-color")];
  const expected = ["红光", "紫光", "青光", "蓝光", "琥珀光", "绿光", "紫色反光"];
  await render(<DesignCanvas file={file} page={0} onPageChange={() => {}} presenting={false} contentRef={{ current: null }} media={media} />);
  assert.deepEqual(colors().map(node => node.textContent), expected);
  assert.equal(colors()[0]?.closest("strong")?.textContent, "红光");
  assert.equal(container.querySelector(".conversation-media-narrative strong")?.textContent, "暂停观察：");
  assert.equal(container.querySelector(".conversation-media-narrative em")?.textContent, "保留斜体");
  assert.match(container.querySelector(".conversation-media-narrative")?.textContent ?? "", /紫色反光\n\n____（填空）____/u);
  assert.equal(container.querySelectorAll(".conversation-inline-delivery").length, 1);
  assert.equal(container.querySelectorAll(".yc-expression").length, 1);
  assert.equal(container.querySelector("a"), null);
  for (const literal of [":red[章节标题原样]", ":red[代码内不变]", ":red[转义不着色]", ":red[图内标题]", ":amber[跨行数学]", ":green[并排 JSON]"])
    assert.ok(container.textContent?.includes(literal), literal);

  const luminance = (hex: string) => {
    const channels = [1, 3, 5].map(offset => Number.parseInt(hex.slice(offset, offset + 2), 16) / 255)
      .map(channel => channel <= .04045 ? channel / 12.92 : ((channel + .055) / 1.055) ** 2.4);
    return channels[0]! * .2126 + channels[1]! * .7152 + channels[2]! * .0722;
  };
  for (const tag of colors()) {
    const lightInk = luminance(tag.style.getPropertyValue("--design-ink-light"));
    const darkInk = luminance(tag.style.getPropertyValue("--design-ink-dark"));
    for (const background of ["#FFFFFF", "#FAFBF7", "#F7FBFF", "#F7F9FA"])
      assert.ok((luminance(background) + .05) / (lightInk + .05) >= 4.5, tag.textContent ?? "");
    assert.ok((darkInk + .05) / (luminance("#2B2D2F") + .05) >= 4.5, tag.textContent ?? "");
  }

  await render(<DesignWritingCanvas preview={{ format: "chat", title: "在编", page_number: 1, page_title: "", body }}
    format="chat" presenting={false} controls={null} />);
  assert.deepEqual(colors().map(node => node.textContent), expected);
  await render(<ConversationMarkdown text={body} expression={{ identity: "design/not-opted-in", streaming: false, media }} />);
  assert.equal(colors().length, 0);
  assert.match(container.textContent ?? "", /:red\[红光\].*:violet\[紫色反光\]/su);
  await render(<ConversationMarkdown text={body} designTextColors shared={{ complete: true, expressionIdentity: "design/no-color" }} />);
  assert.equal(colors().length, 0);
  assert.match(container.textContent ?? "", /:red\[红光\]/u);
});

test("Workbench yc1 snapshots grow in place; final and replay match without sending local choices", async (t) => {
  const { container, render } = mount(t);
  const body = ["前文🌱", "", fence + "yc1", '{"type":"sum","inputs":[["科目",10,0,100]],"target":30}', fence].join("\r\n");
  const requests: string[] = [];
  const writes: string[] = [];
  Object.defineProperty(navigator, "clipboard", { value: { async writeText(text: string) { writes.push(text); } } });
  const show = (text: string, streaming: boolean, identity = "local-owner-qa") => render(<InteractiveMessages
    rows={[{ kind: "message", key: "reply", message: {
      turn_id: id("1"), turn_epoch: id("2"), message_id: id("3"), role: "assistant", channel: "final_answer",
      text, complete: !streaming, nextPart: 1, attachmentIds: [],
    } }]} expressionScope={identity} onFollowUp={(text) => requests.push(text)} />);
  const doc = container.ownerDocument;
  const popup = () => doc.querySelector('body > [role="menu"]');
  const menuItems = () => {
    const menu = popup();
    assert.ok(menu, "the Expression menu is rendered outside the message");
    return [...menu.querySelectorAll<HTMLButtonElement>('button[role="menuitem"]')];
  };
  async function rightClick(target: Element) {
    const event = new window.MouseEvent("contextmenu", { button: 2, bubbles: true, cancelable: true });
    await act(async () => { target.dispatchEvent(event); });
    return event.defaultPrevented;
  }
  async function clickMenu(label: string) {
    const item = menuItems().find((entry) => entry.textContent === label);
    assert.ok(item, label);
    await act(async () => item.click());
    assert.equal(popup(), null);
  }
  for (let i = 0; i < body.length; ++i) {
    await show(body.slice(0, i), true);
    assert.equal(container.querySelector("input"), null);
  }
  await show(body, true);
  const input = container.querySelector("input")!;
  assert.ok(input);
  const expression = container.querySelector<HTMLElement>(".yc-expression");
  assert.ok(expression);
  await act(async () => {
    input.value = "25";
    input.dispatchEvent(new window.Event("input", { bubbles: true }));
  });
  const final = body + "\r\n\r\n后续正文\n\n" + fence + "yc1\n{broken}\n" + fence + "\n\n结尾";
  await show(final, true);
  assert.equal(container.querySelector("input"), input);
  assert.equal(await rightClick(expression), true);
  assert.deepEqual(menuItems().map((item) => item.textContent), ["放大"]);
  await show(final, false);
  assert.equal(container.querySelector("input"), input);
  assert.equal(input.value, "25");
  assert.match(container.textContent!, /后续正文.*broken.*结尾/su);
  assert.equal(popup(), null, "an old streaming menu cannot survive authoritative completion");
  assert.equal(expression.querySelector('[role="toolbar"], button[aria-label="针对这项追问"]'), null);
  assert.equal(requests.length, 0);

  assert.equal(await rightClick(input), false, "the native input keeps its own context menu");
  assert.equal(popup(), null);
  const output = expression.querySelector("output");
  const selection = doc.getSelection();
  assert.ok(output && selection);
  const range = doc.createRange();
  range.selectNodeContents(output);
  selection.removeAllRanges();
  selection.addRange(range);
  const selected = selection.toString();
  assert.match(selected, /合计 25/u);
  assert.equal(await rightClick(output), false, "selected text keeps its native context menu");
  assert.equal(popup(), null);
  assert.equal(selection.toString(), selected);
  selection.removeAllRanges();

  await act(async () => {
    expression.focus();
    expression.dispatchEvent(new window.KeyboardEvent("keydown", { key: "F10", shiftKey: true, bubbles: true, cancelable: true }));
  });
  assert.ok(popup()?.contains(doc.activeElement));
  await clickMenu("复制可读内容");
  assert.deepEqual(writes, ["科目：10\n合计 10\n目标 30 · 还差 20"]);
  assert.equal(expression.querySelector('[role="status"]')?.textContent, "已复制");
  assert.equal(doc.activeElement, expression);
  assert.equal(requests.length, 0);
  assert.equal(await rightClick(expression), true);
  await clickMenu("针对这项追问");
  assert.equal(requests.length, 1);
  assert.doesNotMatch(requests[0]!, /local-owner-qa/u);
  await show(final, false, "other-session");
  assert.equal(container.querySelector("input")?.value, "10");
  await show(body + "\n\n" + "文".repeat(35_000) + "尾", false);
  assert.equal(container.querySelectorAll("input").length, 1);
  assert.ok(container.querySelector(".conversation-markdown")?.textContent?.endsWith("尾"));
  const plot = [fence + "yc1", '{"type":"bar","values":{"甲":3,"乙":5}}', fence].join("\n");
  await show(plot, true);
  const chart = container.querySelector(".yc-expression-visual")!;
  assert.equal(await rightClick(chart), true);
  assert.deepEqual(menuItems().map((item) => item.textContent), ["放大"]);
  await show(plot + "\n\n结尾", false);
  assert.equal(popup(), null);
  assert.equal(container.querySelector(".yc-expression-visual"), chart);
  assert.equal(await rightClick(chart), true);
  assert.ok(menuItems().some((item) => item.textContent === "查看数据表"));
  await clickMenu("查看数据表");
  assert.ok(chart.querySelector("table"));
});

test("yc1 examples stay literal outside scoped top-level assistant content and the documented catalog actually parses", async (t) => {
  const { container, render } = mount(t);
  const example = [fence + "yc1", '{"type":"bar","values":{"甲":3,"乙":5}}', fence].join("\n");
  for (const value of [example.slice(0, -1), example.replace("yc1", "yc"), example.replaceAll(fence, fence + "\u0060"),
    example.split("\n").map(s => "> " + s).join("\n"), [fence + "\u0060", example, fence + "\u0060"].join("\n")]) {
    await render(<ConversationContentBody assistant legacyText={value} expression={{ identity: "a", streaming: false }} />);
    assert.equal(container.querySelector(".yc-expression"), null);
    assert.match(container.textContent!, /values/u);
  }
  await render(<ConversationContentBody assistant legacyText={example} />);
  assert.equal(container.querySelector(".yc-expression"), null);
  await render(<ConversationContentBody legacyText={example} expression={{ identity: "a", streaming: false }} />);
  assert.equal(container.querySelector(".yc-expression"), null);
  assert.equal(new Set(expressionEntries.map(entry => entry.type)).size, expressionEntries.length);
  for (const entry of expressionEntries) assert.ok(parseExpression(JSON.stringify(entry.example)), entry.type);
  assert.equal(parseExpression('{"type":"html","body":"<script>"}'), null);
  assert.equal(parseExpression('{"type":"bar","version":2,"values":{"x":1}}'), null);
  const group = '{"type":"group","values":{"甲":3,"乙":5},"views":[{"type":"bar"},{"type":"table"}]}';
  assert.equal(parseExpression(group)?.views.length, 2);
});

test("local Human and assistant parts share real Markdown without granting HTML or YC1 authority", async (t) => {
  const { container, render, click } = mount(t);
  const body = [
    "# Summary", "", "First line\nSecond line", "", "> **Quoted**", "",
    "3. First\n   - Nested", "", "| Name | Count |\n| --- | ---: |\n| Value | 5 |",
  ].join("\n");
  const split = body.indexOf("| Value");
  const marker = [fence + "yc1", '{"type":"bar","values":{"test":5}}', fence].join("\n");
  const tail = ["**After image**", "<img src='https://example.test/raw.png'>", marker].join("\n\n");
  const parts = [
    { kind: "text", part_id: "body-1", text: body.slice(0, split) },
    { kind: "text", part_id: "body-2", text: body.slice(split) },
    { kind: "attachment", part_id: "image", attachment: { display_name: "fixture.png", metadata: {},
      media_ref: { version: 1, media_id: id("3"), sha256: "4".repeat(64), byte_length: 4,
        mime_type: "image/png", width: 1, height: 1, animated: false } } },
    { kind: "text", part_id: "tail", text: tail },
  ] as const;
  await render(<ConversationContentBody parts={parts} legacyText="fallback" assistant />);
  assert.equal(container.querySelector("h1")?.textContent, "Summary");
  assert.ok(container.querySelector("p > br"));
  assert.equal(container.querySelector("blockquote strong")?.textContent, "Quoted");
  assert.equal(container.querySelector("ol")?.start, 3);
  assert.equal(container.querySelector("ol ul li")?.textContent, "Nested");
  assert.equal(container.querySelector("th[data-align=right]")?.textContent, "Count");
  assert.equal(container.querySelector("tbody tr td:last-child")?.textContent, "5");
  const [first, pictures, last] = container.children;
  assert.ok(first?.querySelector("table"));
  assert.ok(pictures?.querySelector('figure.conversation-content-image[aria-label="fixture.png"]'));
  assert.equal(last?.querySelector("strong")?.textContent, "After image");
  assert.equal(container.querySelector("img, .yc-expression"), null);
  const opened: string[] = [];
  const citation = `[[cite:web-source:${"a".repeat(64)}]]`;
  const url = "https://example.test/source";
  await render(<ConversationTargets.Provider value={{ openLink: async (address) => { opened.push(address); } }}>
    <ConversationContentBody parts={parts} legacyText="fallback" expression={{ identity: "fixture", streaming: false }} />
    <ConversationContentBody legacyText={[tightCjk, String.raw`\(x^2=4\)`, url, citation,
      "![remote image](https://example.test/image.png)", "<script>run()</script>"].join("\n\n")}
      citations={{ references: new Map([[`web-source:${"a".repeat(64)}`, 1]]), open: async () => assert.fail("not a citation") }} />
  </ConversationTargets.Provider>);
  assert.equal(container.querySelector("h1")?.textContent, "Summary");
  assert.equal(container.querySelector("tbody tr td:last-child")?.textContent, "5");
  assert.ok(container.querySelector(".yc-math"));
  assert.ok(container.textContent?.includes(citation));
  assert.ok(container.textContent?.includes(marker));
  assert.equal(container.querySelectorAll("img, a, iframe, script, .yc-expression, .conversation-markdown__citation").length, 0);
  assert.ok(container.children[1]?.querySelector('figure.conversation-content-image[aria-label="fixture.png"]'));
  assert.equal(container.querySelectorAll('[role="link"]').length, 1);
  assert.deepEqual(opened, []);
  await click('button[role="link"]');
  assert.deepEqual(opened, [url]);

  const path = String.raw`I:\[draft]\(folder)\notes_[1].md`;
  await render(<ConversationContentBody legacyText={path} />);
  assert.equal(container.textContent, path);
  assert.equal(container.querySelectorAll('[role="link"], .yc-math').length, 0);
});

test("tight Chinese punctuation in complete labels renders through the same shared parser", async (t) => {
  const { container, render } = mount(t);
  const show = (text: string, streaming: boolean) => <ConversationMarkdown text={text}
    expression={{ identity: "native-answer", streaming }} />;
  for (const node of [<ConversationMarkdown text={tightCjk} />, show(tightCjk, true), show(tightCjk, false),
    <ConversationMarkdown text={tightCjk} shared={{ complete: true }} />,
    <ConversationMarkdown text={tightCjk} shared={{ complete: true, expressionIdentity: "remote-answer" }} />]) {
    await render(node);
    assert.deepEqual([...container.querySelectorAll("strong")].map((node) => node.textContent),
      ["页面表示的用途：", "不建议的用途："]);
    assert.equal(container.textContent, "页面表示的用途：该域名 不建议的用途：它本身");
  }
  const conclusion = "白光本来就是由多种色光组成的；三棱镜把它们分开，而不是凭空制造颜色。";
  for (const streaming of [true, false]) {
    await render(show("**" + conclusion + "**其中", streaming));
    assert.equal(container.querySelector("strong")?.textContent, conclusion);
  }
  const unclosed = "**页面表示的用途：";
  for (const [node, literal] of [[show(unclosed, true), unclosed],
    [<ConversationMarkdown text={tightCjk} shared={{ complete: false }} />, tightCjk]] as const) {
    await render(node);
    assert.equal(container.textContent, literal);
    assert.equal(container.querySelectorAll("strong").length, 0);
  }
});

test("Chinese label rule leaves code, links, TeX, escapes and other delimiter syntax alone", async (t) => {
  const { container, render } = mount(t);
  const sample = "**页面表示的用途：**该域名";
  const url = "https://example.test/fixture";
  const source = ["`" + sample + "`", "[" + sample + "](" + url + ")", String.raw`\(\text{${sample}}\)`,
    "\\*" + sample.slice(1), "**English:**next", [fence + "text", sample, fence].join("\n")].join("\n\n");
  await render(<ConversationTargets.Provider value={{ openLink: async () => {} }}>
    <ConversationMarkdown text={source} expression={{ identity: "native-verbatim", streaming: false }} />
  </ConversationTargets.Provider>);
  assert.equal(container.querySelectorAll("strong").length, 0);
  assert.equal(container.querySelector("p > code")?.textContent, sample);
  assert.equal(container.querySelector("pre > code")?.textContent, sample);
  assert.equal(container.querySelector('button[role="link"]')?.textContent, sample);
  assert.equal(container.querySelectorAll(".yc-math").length, 1);
  assert.match(container.textContent ?? "", /\*\*English:\*\*next/u);
  for (const text of ["`未完成 " + sample, String.raw`\(未完成 ${sample}`, String.raw`\[未完成` + "\n" + sample,
    String.raw`\*` + sample.slice(1), "*" + sample, sample.replace("用途：**", "用途：*")]) {
    await render(<ConversationMarkdown text={text} />);
    assert.equal(container.querySelectorAll("strong").length, 0);
    assert.ok(container.textContent?.includes("**页面表示的用途："));
  }
});

test("Markdown cannot load resources or bypass the existing link handlers and scoped routes", async (t) => {
  const { container, render, click } = mount(t);
  const url = "https://example.test/read_(one)";
  const internal = "yichen://workbench/workspace/" + id("1") + "/" + id("2") + "?agent_uid=" + id("3");
  const source = [
    "[**Reference**](" + url + ")", "[Related](" + internal + ")",
    "https://example.test/bare，next abc" + url, "www.example.test",
    "[Local](file:///fixture.txt) [Script](javascript:void(0)) [IPC](http://ipc.localhost/)",
    "[Unknown](yichen://unrecognized/)", "![Untrusted image](https://example.test/image.png)",
    "<img src='https://example.test/raw.png'>\n\n" + fence + "\n" + url + "\n" + fence,
  ].join("\n\n");
  const web: string[] = [];
  const related: unknown[] = [];
  const openLink = async (address: string) => { web.push(address); };
  const openConversation = async (target: NonNullable<ReturnType<typeof parseWorkbenchConversationLink>>) => {
    related.push(target);
    throw new Error("Fixture target not allowed");
  };
  const view = (links: boolean, workbench: boolean) => <ConversationTargets.Provider value={{
    openLink, ...(workbench ? { openConversation } : {}),
  }}><ConversationMarkdown text={source} linkTargets={links} /></ConversationTargets.Provider>;
  await render(view(false, true));
  assert.equal(container.querySelectorAll('[role="link"]').length, 0);
  await render(view(true, false));
  assert.deepEqual([...container.querySelectorAll('[role="link"]')].map((link) => link.textContent), [
    "Reference", "https://example.test/bare",
  ]);
  assert.equal(container.querySelector("img, a, iframe, script, [href], [src]"), null);
  assert.match(container.textContent ?? "", /Untrusted image/u);
  assert.deepEqual(web, []);
  await click('button[role="link"]');
  assert.deepEqual(web, [url]);
  await render(view(true, true));
  await click('button[role="link"][title="' + internal + '"]');
  assert.deepEqual(related, [parseWorkbenchConversationLink(internal)]);
  assert.match(container.querySelector(".conversation-target-error")?.textContent ?? "", /链接可能已失效，或当前无法读取该会话/u);
});

test("long or dense replies fall back to full plain text under the same link permissions", async (t) => {
  const { container, render, click } = mount(t);
  const url = "https://example.test/source";
  const web: string[] = [];
  const openLink = async (address: string) => { web.push(address); };
  const display = (text: string, linkTargets: boolean) => render(
    <ConversationTargets.Provider value={{ openLink }}>
      <ConversationMarkdown text={text} linkTargets={linkTargets} />
    </ConversationTargets.Provider>,
  );
  const long = "# Full text\n\n" + "word ".repeat(7_000) + "\n" + url;
  const wideTable = "| head".repeat(96) + " |\n" + "| -".repeat(96) + " |\n" + "short row\n".repeat(50);
  const denseList = "- compact item\n".repeat(750);
  for (const text of [long, wideTable, denseList]) {
    await display(text, false);
    assert.equal(container.querySelector(".conversation-markdown > p")?.textContent, text);
    assert.equal(container.querySelector('h1, table, ul, [role="link"]'), null);
  }
  await display(long, true);
  assert.equal(container.querySelector(".conversation-markdown > p")?.textContent, long);
  assert.deepEqual(web, []);
  await click('button[role="link"]');
  assert.deepEqual(web, [url]);
});

test("workbench streaming, final and restored Markdown share block copy without replacing raw message copy", async (t) => {
  const { container, render, click } = mount(t);
  const writes: string[] = [];
  let clipboardUnavailable = false;
  Object.defineProperty(navigator, "clipboard", { value: { async writeText(text: string) {
    if (clipboardUnavailable) throw new Error("Clipboard unavailable");
    writes.push(text);
  } } });
  const ref = { turn_id: id("1"), turn_epoch: id("2") };
  type Row = Extract<InteractiveTranscriptRow, { kind: "message" }>;
  const row = (role: "user" | "assistant", text: string, complete: boolean): Row => ({
    kind: "message", key: role, message: { ...ref, role, text, complete, nextPart: 1, attachmentIds: [],
      message_id: id(role === "user" ? "3" : "4"), ...(role === "assistant" ? { item_id: id("4"), channel: "final_answer" } : {}) },
  });
  const input = ["# Format the user's draft", "", tightCjk, "", fence, "  prompt", fence].join("\n");
  const first = "  one  ";
  const second = "  two\n    later";
  const prefix = ["**Answer**", "", tightCjk, "", fence + "text", first, fence, "", fence + "text", "  two"].join("\n");
  const answer = prefix + "\n    later\n" + fence;
  const answerRow = 'article[data-self="false"]';
  const answerMarkdown = answerRow + " .conversation-markdown";
  const code = () => [...container.querySelectorAll(answerMarkdown + " pre > code")].map((node) => node.textContent);
  const copy = answerRow + " .conversation-markdown__copy";
  const user = row("user", input, true);
  await render(<InteractiveMessages rows={[user, row("assistant", prefix, false)]} />);
  assert.deepEqual(code(), [first, "  two"]);
  assert.equal(container.querySelector('article[data-self="true"] h1')?.textContent, "Format the user's draft");
  assert.equal(container.querySelector('article[data-self="true"] .conversation-markdown strong')?.textContent, "页面表示的用途：");
  assert.equal(container.querySelectorAll(answerMarkdown + " strong")[1]?.textContent, "页面表示的用途：");
  await click(copy);
  assert.equal(container.querySelector(answerMarkdown + " [role=status]")?.textContent, "已复制代码");
  const turn: InteractiveTurn = { ...ref, state: "completed", code: null, final_item_id: id("4") };
  const turns = new Map([[interactiveTurnKey(ref), turn]]);
  const rows = [user, row("assistant", answer, true)];
  const completed = <InteractiveMessages rows={rows} turns={turns} rounds={interactiveCompletedRounds(rows, turns)}
    finalActions={(_row, raw) => <output data-raw-answer="true">{raw}</output>} />;
  await render(completed);
  assert.deepEqual(code(), [first, second]);
  await act(async () => container.querySelectorAll<HTMLButtonElement>(copy)[1]!.click());
  await click('button[aria-label="复制消息"]');
  assert.deepEqual(writes, [first, second, input]);
  assert.equal(container.querySelector("[data-raw-answer]")?.textContent, answer);
  await render(null);
  await render(completed);
  assert.deepEqual(code(), [first, second]);
  clipboardUnavailable = true;
  await click(copy);
  assert.equal(container.querySelector(answerMarkdown + " [role=alert]")?.textContent, "复制失败");
  assert.deepEqual(writes, [first, second, input]);
});

test("trusted-device Beichen history renders both roles, joins verified replies and does not attach a local link handler", async (t) => {
  const { container, render } = mount(t);
  const workspace = id("a");
  const conversation = "fixture-history";
  const parts = ["## Reply\n\n[Source](https://example.test/)\n\n" + fence + "text\none", "\n  two\n" + fence];
  const human = "## Remote human **216**";
  const messages: FrameworkMessage[] = [
    { role: "user", message_id: "human", session_id: conversation, text: human, created_at_unix_ms: 1 },
    ...parts.map((text, index): FrameworkMessage => ({
      role: "assistant", message_id: "segment-" + index, session_id: conversation, text, created_at_unix_ms: index + 2,
      response_id: "reply", response_ordinal: index, response_segment_count: parts.length, response_delivery_status: "delivered",
      content: { version: 1, parts: index === 0 ? [
        { kind: "text", part_id: "heading", text: text.slice(0, 5) },
        { kind: "text", part_id: "start", text: text.slice(5) },
      ] : [{ kind: "text", part_id: "text-" + index, text }] },
    })),
  ];
  const reads: string[] = [];
  const runtime: WorkspaceCapabilityRuntimePort = { async invoke(request) {
    assert.equal(request.workspace_id, workspace);
    assert.equal(request.effect, "read_only");
    reads.push(request.action);
    const data = request.action === "framework.profile" ? { enabled: true, display_name: "Example Beichen", avatar_data_url: null }
      : request.action === "framework.content_messages_v1" ? { messages, next_cursor: null } : assert.fail(request.action);
    return { content_id: request.content_id, action: request.action, data };
  } };
  await render(<RemoteBeichenConversation runtime={runtime} workspaceId={workspace} conversationId={conversation} active readOnly />);
  assert.deepEqual(reads, ["framework.profile", "framework.content_messages_v1"]);
  assert.equal(container.querySelector('article[data-self="true"] h2 strong')?.textContent, "216");
  const reply = container.querySelector('article[data-assistant="true"]');
  assert.equal(reply?.querySelector("h2")?.textContent, "Reply");
  assert.deepEqual([...reply?.querySelectorAll("pre > code") ?? []].map((code) => code.textContent), ["one\n  two"]);
  assert.equal(reply?.querySelector('[role="link"], a'), null);
});

const sharedChart = [fence + "yc1", '{"type":"bar","values":{"青组":12,"红组":19,"蓝组":7}}', fence].join("\n");
const sharedSample = ["青弦13 **216**  @友🌱", tightCjk, String.raw`\(x^2=4\)`,
  "| Name | Value |\n| --- | ---: |\n| Example | 216 |", sharedChart, "归帆82"].join("\n\n");

test("network Markdown preserves ordinary source and does not grant source, media, or HTML access", async (t) => {
  const { container, render } = mount(t);
  const writes: string[] = [];
  Object.defineProperty(navigator, "clipboard", { value: { async writeText(text: string) { writes.push(text); } } });
  const plain = "  @友🌱\t  两个空格  \r\n\r\n  内容  \n";
  await render(<ConversationMarkdown text={plain} shared={{ complete: true }} />);
  assert.equal(container.firstElementChild?.textContent, plain);

  const citation = `[[cite:web-source:${"a".repeat(64)}]]`;
  const media = [fence + "yc1", `{"type":"media","ref":"att_${id("b")}"}`, fence].join("\n");
  const source = [sharedSample, '<img src="https://fixture.invalid/raw.png" onerror="run()">',
    "![bad](https://fixture.invalid/image.png)", `[native](yichen://fixture/path) ${citation}`, media].join("\n\n");
  await render(<><ConversationMarkdown text={source} shared={{ complete: true, expressionIdentity: "fixture" }}
    citations={{ references: new Map([[`web-source:${"a".repeat(64)}`, 1]]), open: async () => assert.fail("not a native citation") }} />
    <ConversationMessageCopy text={source} /></>);
  assert.equal(container.querySelector("strong")?.textContent, "216");
  assert.equal(container.querySelector("td:last-child")?.textContent, "216");
  assert.match(container.querySelector(".yc-math")?.textContent ?? "", /x/u);
  assert.equal(container.querySelectorAll("svg[data-expression-plot]").length, 1);
  assert.equal(container.querySelector("img, a, [role=link], script, .conversation-markdown__citation, .conversation-inline-delivery"), null);
  assert.ok(container.textContent?.includes(citation));
  assert.ok(container.textContent?.includes(media));
  await act(async () => container.querySelector<HTMLButtonElement>('button[aria-label="复制消息原文"]')!.click());
  assert.deepEqual(writes, [source]);
});

test("shared declarative app can start manually, while HTML only shows preview and source on cold reopen", async (t) => {
  const { container, render } = mount(t);
  const examples = ["app", "html"].map((type) => [fence + "yc1",
    JSON.stringify(expressionEntries.find((entry) => entry.type === type)?.example), fence].join("\n"));
  const show = () => render(<ConversationMarkdown text={examples.join("\n\n")}
    shared={{ complete: true, expressionIdentity: "cold-message" }} />);
  const button = (label: string) => [...container.querySelectorAll("button")].find((item) => item.textContent?.trim() === label);
  await show();
  assert.equal(container.querySelectorAll(".yc-expression").length, 2);
  assert.equal(button("前进一步"), undefined);
  assert.match(container.textContent ?? "", /点击增加一次/u);
  assert.equal(container.querySelector("iframe, script"), null);
  assert.equal(button("运行 HTML"), undefined);
  assert.ok(button("运行应用"));
  await act(async () => button("运行应用")?.click());
  assert.ok(button("前进一步"));

  const html = container.querySelectorAll<HTMLElement>(".yc-expression")[1]!;
  const { MouseEvent } = container.ownerDocument.defaultView!;
  await act(async () => html.dispatchEvent(new MouseEvent("contextmenu", { bubbles: true, cancelable: true })));
  const menu = container.ownerDocument.querySelector('[role="menu"]');
  assert.ok(menu?.textContent?.includes("查看源码"));
  assert.ok(menu?.textContent?.includes("复制可读内容"));
  assert.doesNotMatch(menu?.textContent ?? "", /追问|另存/u);
  const sourceItem = [...menu!.querySelectorAll<HTMLElement>('[role="menuitem"]')].find((item) => item.textContent?.includes("查看源码"));
  assert.ok(sourceItem);
  await act(async () => sourceItem.click());
  assert.ok(html.querySelector("pre code")?.textContent?.includes("<script>"));

  await render(null);
  await show();
  assert.ok(button("运行应用"));
  assert.equal(button("前进一步"), undefined);
  assert.equal(container.querySelector("iframe, script"), null);
});

test("display retains an actual attachment between complete text runs and degrades fragment or future formats", async (t) => {
  const { container, render } = mount(t);
  const workspaceId = id("1"), conversationId = id("2");
  const early = { conversationId, messageId: id("3"), legacyText: "**21", sourceReady: false };
  const content: ConversationContentV1 = { version: 1, parts: [
    { kind: "text", part_id: "tail", text: "6**" },
    { kind: "attachment", part_id: "photo", attachment: { display_name: "actual.png", metadata: {}, media_ref: {
      version: 1, media_id: id("4"), sha256: "5".repeat(64), mime_type: "image/png", byte_length: 4,
      width: 1, height: 1, animated: false,
    } } },
    { kind: "text", part_id: "after", text: sharedChart },
  ] };
  const next = { conversationId, messageId: id("6"), legacyText: conversationContentLegacyBody(content), content, sourceReady: false };
  const show = (complete: boolean) => render(<ConversationMessageContent workspaceId={workspaceId} scope="server" assistant
    contentComplete={complete} segments={[early, next]} />);
  await show(true);
  assert.equal(container.querySelector("strong")?.textContent, "216");
  assert.match(container.children[1]?.textContent ?? "", /actual\.png/u);
  assert.ok(container.children[2]?.querySelector("[data-expression-plot]"));
  assert.equal(container.textContent?.includes("[图片："), false);
  await show(false);
  assert.ok(container.textContent?.includes("**21"));
  assert.ok(container.textContent?.includes(sharedChart));
  assert.equal(container.querySelectorAll(".conversation-markdown strong, [data-expression-plot]").length, 0);

  const unsupported = { version: 2, parts: [] } as unknown as ConversationContentV1;
  await render(<ConversationMessageContent workspaceId={workspaceId} scope="personal" assistant
    {...next} content={unsupported} legacyText={sharedChart} />);
  assert.equal(container.firstElementChild?.textContent, sharedChart);
  const quoted = sharedChart.split("\n").map((line) => `> ${line}`).join("\n");
  const future = sharedChart.replace('"type":"bar"', '"type":"bar","version":2');
  await render(<ConversationMarkdown text={[quoted, future, sharedChart].join("\n\n")} shared={{ complete: true }} />);
  assert.equal(container.querySelector("[data-expression-plot]"), null);
  assert.equal(container.querySelectorAll("pre code").length, 3);
});

test("output grouping cannot fill a missing part from another source or overwrite a duplicate", () => {
  const part = (source: string, ordinal: number, text: string) => ({
    source, text, response_id: "same-response", response_ordinal: ordinal, response_segment_count: 2,
    response_delivery_status: "delivered" as const,
  });
  const present = (rows: ReturnType<typeof part>[]) => presentFrameworkOutputs(rows, (row) => row.text, () => true, (row) => row.source);
  const sameSource = [part("first", 0, "a"), part("first", 1, "c")];
  assert.deepEqual(present(sameSource).map((row) => [row.complete, row.text]), [[true, "ac"]]);
  assert.deepEqual(present([part("first", 0, "a"), part("second", 1, "b")]).map((row) => [row.complete, row.text]),
    [[false, "a"], [false, "b"]]);
  const rejected = [
    [...sameSource.slice(0, 1), part("second", 1, "b"), part("first", 0, "duplicate"), sameSource[1]!],
    [sameSource[0]!, { ...sameSource[1]!, response_segment_count: 3 }],
    [...sameSource].reverse(),
  ];
  for (const rows of rejected) {
    const groups = present(rows);
    assert.deepEqual(groups.map((group) => group.segments.map((row) => row.text)), rows.map((row) => [row.text]));
    assert.ok(groups.every((group) => !group.contentComplete));
  }
});

test("Server public history and same-root Personal history share the Human and independent AI display", async (t) => {
  const { container, render } = mount(t);
  const workspaceId = id("1"), threadId = id("2"), personId = id("3"), botId = id("4");
  const server = createAuthenticatedServerRuntimeBundle("shared-display", async () => { throw new Error("No real IPC"); });
  const page: WorkspacePageDeclaration = {
    schema_version: 1, workspace_id: workspaceId, display_name: "Fixture", kind: "server", components: [], missing_components: [],
    fixed_modules: [{ module_id: "server.conversation", kind: "conversation", display_name: "Chat", availability: "available", service_mode: "workspace_service" }],
  };
  const roles = ["member", "framework", "guest_framework"] as const;
  const messages = roles.map((role, index) => ({
    message_id: id(String(index + 5)), thread_id: threadId, author_member_id: [personId, botId, id("8")][index]!,
    author_display_name: role, author_role_id: role, author_role_label: role, author_role_kind: "member" as const,
    reply_to_message_id: index === 0 ? null : id("5"), body_text: sharedSample, thread_sequence: index + 1,
    workspace_event_sequence: index + 1, created_at_unix_ms: index + 1,
  }));
  const serverRuntimes = { ...server, remotePresence: { ...server.remotePresence, acquireOnline: () => () => {} },
    remoteConversation: { ...server.remoteConversation, contentCapabilities: async () => null, fileCapabilities: async () => null,
      listDisplayCache: async () => [], async directory() {
        return { members: [], public_history_visibility: "all_active_members" as const, next_after_member_id: null };
      }, async threads() {
        return { threads: [{ thread_id: threadId, kind: "public_room" as const, display_name: "Public", peer_member_id: null,
          peer_role_id: null, peer_role_label: null, latest_thread_sequence: 3,
          latest_workspace_event_sequence: 3, last_read_thread_sequence: 3, unread_count: 0, last_message_preview: "", updated_at_unix_ms: 3 }],
          snapshot_workspace_event_sequence: 3, next_before_workspace_event_sequence: null, next_before_thread_id: null };
      }, async messages() {
        return { messages, thread_id: threadId, next_before_thread_sequence: null };
      },
    },
  };
  await render(<ConversationSurface active workspacePage={page} serverRuntimes={serverRuntimes}
    assistantName="Fixture AI" assistantAvatar={null} beichenConversation={null} beichenEnabled={false} />);
  const sourceRows = () => [...container.querySelectorAll(".conversation-module__message")];
  assert.deepEqual(sourceRows().map(row => [row.getAttribute("data-assistant"), row.querySelector("p strong")?.textContent,
    row.querySelectorAll("[data-expression-plot]").length]), [["false", "216", 0], ["true", "216", 1], ["true", "216", 1]]);
  assert.ok(sourceRows().every(row => row.querySelectorAll("p strong")[1]?.textContent === "页面表示的用途："));
  assert.match(sourceRows()[2]?.querySelector(".conversation-module__reply-context")?.textContent ?? "", /member.*\*\*216\*\*/u);
  assert.equal(sourceRows()[2]?.querySelectorAll(".conversation-module__reply-context strong").length, 0);

  const author: PersonalConversationAuthor = { actor_id: "3".repeat(64), actor_kind: "human", display_name: "Device human",
    source_device_id: id("9"), source_workspace_id: workspaceId, avatar_data_url: null };
  const device = { ...author, actor_id: botId, actor_kind: "ai" as const, display_name: "Device AI", source_device_id: id("a") };
  const personal = createPersonalConversationRuntime(async <TRequest, TResponse>(_tauri: string, _protocol: string, raw: TRequest) => {
    const request = raw as WorkspaceRemoteCapabilityInvokeRequest;
    const data = request.action === "personal.context" ? { workspace_id: workspaceId, binding_fence: "b".repeat(64),
      can_manage_groups: false, native_author: author }
      : request.action === "pdi.directory" ? { public_conversation_id: threadId, directory_revision: "1", contacts: [], next_cursor: null }
      : request.action === "pdi.groups" ? { groups: [], directory_revision: "1", next_cursor: null }
      : request.action === "personal.pending" ? { intents: [], group_intents: [], file_intents: [], content_intents: [] }
      : assert.fail(`Unexpected ${request.action}`);
    return { content_id: request.content_id, action: request.action, data } as TResponse;
  });
  const runtime = { ...personal, contentCapabilities: async () => null, fileCapabilities: async () => null,
    listDisplayCache: async () => [], async history() {
      return { conversation_id: threadId, messages: [author, device].map((entry, index) => ({ author: entry, conversation_id: threadId,
        message_id: id(String(index + 5)), created_at_ms: index + 1, body: sharedSample })), next_cursor: null };
    },
  };
  await render(<PersonalConversationSurface active workspaceId={workspaceId} workspaceName="Fixture" runtime={runtime} />);
  assert.deepEqual(sourceRows().map(row => [row.getAttribute("data-assistant"), row.querySelector("p strong")?.textContent,
    row.querySelectorAll("[data-expression-plot]").length]), [["false", "216", 0], ["true", "216", 1]]);
  assert.ok(sourceRows().every(row => row.querySelectorAll("p strong")[1]?.textContent === "页面表示的用途："));
  assert.match(sourceRows()[1]?.querySelector("header")?.textContent ?? "", /Device AI.*AI · aaaaaaaa/u);
});
