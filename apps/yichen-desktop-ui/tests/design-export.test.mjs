import assert from "node:assert/strict";
import { createRequire } from "node:module";
import test, { after } from "node:test";
import { fileURLToPath } from "node:url";
import { MessageChannel } from "node:worker_threads";
import { build, stop } from "esbuild";
import { XMLParser, XMLValidator } from "fast-xml-parser";
import JSZip from "jszip";
import { parseHTML } from "linkedom";

after(() => stop());
const realRequire = createRequire(import.meta.url);
const source = fileURLToPath(new URL("../src/", import.meta.url));
async function compile(contents, platform) {
  const result = await build({ stdin: { contents, resolveDir: source, loader: "ts" }, bundle: true,
    write: false, target: "es2022", platform, format: "cjs", jsx: "automatic", loader: { ".css": "empty" },
    define: { "process.env.NODE_ENV": '"production"' } });
  const module = { exports: {} };
  new Function("require", "module", "exports", result.outputFiles[0].text)(realRequire, module, module.exports);
  return module.exports;
}

const { exportDesignCopy, designCopyFailure } = await compile(
  "export { exportDesignCopy, designCopyFailure } from './modules/conversation/design/design-export.ts';", "browser");
const xml = new XMLParser({ ignoreAttributes: false, removeNSPrefix: true, parseTagValue: false, trimValues: false });
const orderedXml = new XMLParser({ preserveOrder: true });
const list = value => value === undefined ? [] : Array.isArray(value) ? value : [value];
const valueOfText = value => typeof value === "string" ? value : value?.["#text"] ?? "";
const paragraphText = paragraph => list(paragraph.r).map(run => valueOfText(run.t)).join("");
const cellText = cell => list(cell.txBody.p).map(paragraphText).join("");
function assertDrawingParagraphProperties(nodes) {
  for (const node of nodes) for (const [tag, children] of Object.entries(node)) {
    if (!Array.isArray(children)) continue;
    if (tag === "a:p") {
      const order = children.flatMap(child => Object.keys(child).filter(name => !name.startsWith("#")));
      assert.ok(order.indexOf("a:pPr") <= 0 && order.filter(name => name === "a:pPr").length <= 1, order.join(", "));
    }
    assertDrawingParagraphProperties(children);
  }
}
const yc = value => "```yc1\n" + JSON.stringify(value) + "\n```";
const markdownTable = "| 名称 | 核对数 |\n| --- | ---: |\n| 表格左 **强调** 表格右 | 123 |";
const chart = yc({ type: "bar", title: "合成读数", unit: "本", values: Array.from({ length: 10 }, (_, i) => [`读数${i + 10}`, i - 1]) });
const line = yc({ type: "line", title: "趋势", values: [["=未执行&lt;", 1.25], ["二 & 三", -3.5], ["四", 5]] });
const pie = yc({ type: "pie", title: "占比", values: [["青组", 5], ["红组", 2]] });
const scatter = yc({ type: "scatter", title: "样本分布", points: [[-3, 5, "原标记"], [8, 2.125, "第二点"]] });
const timeline = yc({ type: "timeline", items: [["六月", "开展", "讨论条目"], ["七月", "复盘"]] });
const app = yc({ type: "html", title: "程序占位", preview: "仅保留安全预览", html: "<script>PRIVATE_PROGRAM</script><img src='https://invalid.example/probe'>" });
const hostile = '<img src="https://invalid.example/image" onerror="alert(1)"><script>RAW_HTML</script>';
const longBody = `## 长页深处\n\n${Array.from({ length: 24 }, (_, i) => `第${i + 1}节　` + "序言后结合人物、观察记录与对照结果。".repeat(7)).join("\n\n")}\n\n冷读尾标89`;
const design = Object.freeze({ file_id: "a".repeat(32), format: "chat", revision: 3, page_count: 2, updated_at_ms: 0,
  title: "CON.章节 <b>总览</b>", pages: Object.freeze([
    Object.freeze({ title: "第一页", body: ["## 样例标题", "**重点：**文字不作 HTML 执行，\\(x^2+1\\)。",
      "- 核对甲\n- 核对乙", "3. 编号甲 **保留**\n4. 编号乙", markdownTable, chart, timeline, app, hostile,
      "[不安全链接](javascript:alert%281%29)", "```js\nalert(\"正文示例\")\n```"].join("\n\n") }),
    Object.freeze({ title: "第二页", body: [line, pie, scatter, longBody].join("\n\n") }),
  ]) });

// One second of a synthetic 32x16 solid blue frame sequence (MP4/AVC baseline, no audio).
const blueMp4 = Buffer.from(`
AAAAJGZ0eXBpc29tAAACAGlzb21pc282aXNvMmF2YzFtcDQxAAACwm1vb3YAAABsbXZoZAAAAAAAAAAAAAAAAAAAA+gAAAAAAAEAAAEA
AAAAAAAAAAAAAAABAAAAAAAAAAAAAAAAAAAAAQAAAAAAAAAAAAAAAAAAQAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAIAAAHp
dHJhawAAAFx0a2hkAAAAAwAAAAAAAAAAAAAAAQAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAABAAAAAAAAAAAAAAAAAAAAAQAAAAAAAAAA
AAAAAAAAQAAAAAAgAAAAEAAAAAABhW1kaWEAAAAgbWRoZAAAAAAAAAAAAAAAAAAAKAAAAAAAVcQAAAAAAC1oZGxyAAAAAAAAAAB2aWRl
AAAAAAAAAAAAAAAAVmlkZW9IYW5kbGVyAAAAATBtaW5mAAAAFHZtaGQAAAABAAAAAAAAAAAAAAAkZGluZgAAABxkcmVmAAAAAAAAAAEA
AAAMdXJsIAAAAAEAAADwc3RibAAAAKRzdHNkAAAAAAAAAAEAAACUYXZjMQAAAAAAAAABAAAAAAAAAAAAAAAAAAAAAAAgABAASAAAAEgA
AAAAAAAAAQxMYXZjIGxpYngyNjQAAAAAAAAAAAAAAAAAAAAAAAAAABj//wAAAC5hdmNDAULACv/hABZnQsAK2QuwEQAAAwABAAADABQP
EiZIAQAFaMuDyyAAAAAQcGFzcAAAAAEAAAABAAAAEHN0dHMAAAAAAAAAAAAAABBzdHNjAAAAAAAAAAAAAAAUc3RzegAAAAAAAAAAAAAA
AAAAABBzdGNvAAAAAAAAAAAAAAAobXZleAAAACB0cmV4AAAAAAAAAAEAAAABAAAAAAAAAAAAAAAAAAAAPXVkdGEAAAA1bWV0YQAAAAAA
AAAhaGRscgAAAAAAAAAAbWRpcmFwcGwAAAAAAAAAAAAAAAAIaWxzdAAAAJhtb29mAAAAEG1maGQAAAAAAAAAAQAAAIB0cmFmAAAAJHRm
aGQAAAA5AAAAAQAAAAAAAALmAAAEAAAAABgBAQAAAAAAFHRmZHQBAAAAAAAAAAAAAAAAAABAdHJ1bgAAAgUAAAAKAAAAoAIAAAAAAAAY
AAAACQAAAAoAAAAJAAAACQAAAAkAAAAJAAAACQAAAAkAAAAJAAAAcm1kYXQAAAAUZYiED/EYoAAjvxwABHyjgACODJ4AAAAFQZo4H+4A
AAAGQZpUB/uAAAAABUGaYD/cAAAABUGagD/cAAAABUGaoD/cAAAABUGawD/cAAAABUGa4D/cAAAABUGbADvcAAAABUGbIDfcAAAAQ21m
cmEAAAArdGZyYQEAAAAAAAABAAAAAAAAAAEAAAAAAAAAAAAAAAAAAALmAQEBAAAAEG1mcm8AAAAAAAAAQw==`, "base64");
const secondMp4 = Buffer.concat([blueMp4, Buffer.from("0000000866726565", "hex")]);
const videoRef = `att_${"e".repeat(32)}`;
const videoRef2 = `att_${"a".repeat(32)}`;
const clip = yc({ type: "media", ref: videoRef });
const clip2 = yc({ type: "media", ref: videoRef2 });
const videoName = "开场 <静帧> & 分镜.mp4";
const videoFile = { ...design, pages: [{ title: "开场页", body: ["片段之前", clip, "片段之后", clip2, "原稿尾标"].join("\n\n") },
  { title: "回顾页", body: ["回顾之前", clip, "回顾之后"].join("\n\n") }] };

const videoResult = (ref) => ({ mime_type: "video/mp4", name: ref === videoRef ? `C:\\test-only\\private-path\\${videoName}` : "第二段.mp4",
  bytes: ref === videoRef ? blueMp4 : secondMp4 });
const portraitPng = Buffer.from("iVBORw0KGgoAAAANSUhEUgAAABIAAAAqCAIAAAAxhZzAAAAACXBIWXMAAAABAAAAAQBPJcTWAAAAJklEQVR4nGNUaipgIB2wkKFnVNuotlFto9pGtY1qG9U2qm0QaQMArq4Buj+ARngAAAAASUVORK5CYII=", "base64");
const photoRef = `att_${"c".repeat(32)}`;
const photoSource = "https://source.example.invalid/frame=1&sort=asc/portrait.png";
const clipSource = "https://source.example.invalid/sequence.mp4";
const inertLink = "[外链](https://probe.invalid/)";
const photoNarrative = `左图解释\n比较 <b>不是标记</b>\n${inertLink}`;
const photoContinued = `右图解释\n${"观察记录与现象对照。".repeat(52)}\n图文续页终标`;
const videoNarrative = "请观察镜头：写下 小组猜想\n\n______（答案）______\n不自动播放";
const sideLeft = { type: "media", ref: photoRef, side: "left", caption: "肖像图注", text: photoNarrative.replace("左图解释", "**左图解释**") };
const sideRight = { type: "media", ref: photoRef, side: "right", caption: "重复图注", text: photoContinued.replace("图文续页终标", "**:green[图文续页终标]**") };
const videoPair = { type: "media", ref: videoRef, side: "right", caption: "原件视频图注",
  text: "**请观察镜头：**写下 *小组猜想*\r\n\r\n______（答案）______\n不自动播放" };
const mixedFile = { ...design, pages: [{ title: "图文样例", body: [yc(sideLeft), yc(videoPair)].join("\n\n") },
  { title: "长文右图", body: [yc(sideRight), "另一章节尾标"].join("\n\n") }] };
const mixedResult = ref => ref === photoRef ? { mime_type: "image/png", bytes: portraitPng,
  name: "C:\\test-only\\private-path\\portrait.png", source_url: photoSource }
  : { ...videoResult(ref), source_url: clipSource };

async function withPicker(operation) {
  const names = ["window", "document", "MessageChannel"];
  const originals = names.map(name => Object.getOwnPropertyDescriptor(globalThis, name));
  const requests = [];
  const channels = [];
  let status = "saved";
  const fixtureWindow = { __TAURI_INTERNALS__: { async invoke(name, { request }) {
    assert.equal(name, "system_file_picker_save_file");
    assert.equal(request.command, "system_file_picker.save_file");
    assert.equal(request.payload.component_scope, null);
    const file = request.payload.file;
    assert.deepEqual(Object.keys(file).sort(), ["bytes", "format", "mime_type", "suggested_name"]);
    assert.match(file.suggested_name, /^_CON\.章节 .*副本\./u);
    assert.ok(Buffer.byteLength(file.suggested_name) < 256);
    assert.ok(!/[<>:"/\\|?*]/u.test(file.suggested_name));
    requests.push(file);
    const data = status === "cancelled" ? { status } : { status: "saved", size_bytes: file.bytes.length - (status === "short" ? 1 : 0) };
    return { ...request, outcome: { status: "succeeded", data } };
  } } };
  class FixtureChannel extends MessageChannel {
    constructor() { super(); channels.push(this); }
  }
  [fixtureWindow, { baseURI: "http://tauri.localhost/", compatMode: "CSS1Compat" }, FixtureChannel].forEach((value, i) =>
    Object.defineProperty(globalThis, names[i], { configurable: true, value }));
  try {
    return await operation({ requests, setStatus: next => { status = next; } });
  } finally {
    for (const { port1, port2 } of channels) { port1.close(); port2.close(); }
    originals.forEach((descriptor, i) => {
      if (descriptor) Object.defineProperty(globalThis, names[i], descriptor);
      else Reflect.deleteProperty(globalThis, names[i]);
    });
  }
}

test("offline HTML includes both pages, native chart and complete source data without active content", async t => {
  await withPicker(async ({ requests }) => {
    assert.equal(await exportDesignCopy(design, "html"), "saved");
    assert.equal(requests.length, 1);
    const req = requests[0];
    assert.equal(req.mime_type, "text/html");
    const html = Buffer.from(req.bytes).toString("utf8");
    const { document } = parseHTML(html);
    assert.equal(document.querySelectorAll("main section.page").length, 2);
    assert.equal(document.querySelector("strong")?.textContent, "重点：");
    assert.equal(document.querySelectorAll("section.page:first-of-type svg[data-expression-plot] [data-plot-mark]").length, 10);
    assert.match(document.querySelector("details table")?.textContent ?? "", /读数198/u);
    assert.equal(document.querySelectorAll(".yc-widget__timeline li").length, 2);
    assert.equal(document.querySelectorAll("math").length, 1);
    assert.match(document.querySelectorAll("section.page")[1].textContent, /冷读尾标89/u);
    assert.match(document.body.textContent, /仅保留安全预览/u);
    assert.match(document.body.textContent, /RAW_HTML/u);
    assert.doesNotMatch(html, /PRIVATE_PROGRAM/u);
    assert.match(document.querySelector('meta[http-equiv="Content-Security-Policy"]')?.getAttribute("content") ?? "", /script-src 'none'/u);
    assert.equal(document.querySelectorAll("script, iframe, object, img, link, [src], [href], [onerror], [onclick]").length, 0);
    t.diagnostic(`HTML copy readback: ${req.bytes.length} bytes, 2 sections, 10 SVG marks and 10 underlying rows`);
  });
});

test("Markdown preserves authored source across pages; cancellation and short receipt cannot save it", async () => {
  await withPicker(async ({ requests, setStatus }) => {
    const before = JSON.stringify(design);
    setStatus("cancelled");
    assert.equal(await exportDesignCopy(design, "md"), "cancelled");
    assert.equal(JSON.stringify(design), before);
    const output = Buffer.from(requests[0].bytes).toString("utf8");
    assert.ok(output.includes(design.pages[0].body));
    assert.ok(output.includes(design.pages[1].body));
    assert.equal(requests[0].mime_type, "text/markdown");
    setStatus("short");
    await assert.rejects(exportDesignCopy(design, "md"), /未能确认/u);
    await assert.rejects(exportDesignCopy({ ...design, pages: [design.pages[0]] }, "md"), /内容不完整/u);
    assert.equal(requests.length, 2);
    assert.equal(JSON.stringify(design), before);
  });
});

test("offline HTML places exact video bytes and same-document repeats without active content or paths", async () => {
  await withPicker(async ({ requests }) => {
    const seen = [];
    await exportDesignCopy(videoFile, "html", async ref => { seen.push(ref); return videoResult(ref); });
    assert.deepEqual(seen, [videoRef, videoRef2]);
    const html = Buffer.from(requests[0].bytes).toString("utf8");
    const { document } = parseHTML(html);
    const [first, second] = [...document.querySelectorAll("section.page")];
    const videos = [...first.querySelectorAll("video")];
    assert.equal(videos.length, 2);
    assert.deepEqual(videos.map(video => video.getAttribute("aria-label")), [videoName, "第二段.mp4"]);
    for (const [index, video] of videos.entries()) {
      assert.ok(video.hasAttribute("controls"));
      assert.equal(video.getAttribute("preload"), "none");
      assert.ok(!video.hasAttribute("autoplay"));
      const data = video.getAttribute("src");
      assert.match(data, /^data:video\/mp4;base64,[A-Za-z0-9+/]+=*$/u);
      assert.deepEqual(Buffer.from(data.split(",")[1], "base64"), index ? secondMp4 : blueMp4);
    }
    assert.ok(first.textContent.indexOf("片段之前") < first.textContent.indexOf(videoName));
    assert.ok(first.textContent.indexOf(videoName) < first.textContent.indexOf("片段之后"));
    assert.equal(second.querySelector("video"), null);
    assert.equal(second.querySelector("a")?.getAttribute("href"), `#${videos[0].id}`);
    assert.equal(document.querySelectorAll("script, iframe, object, link, [onerror], [onclick], [autoplay]").length, 0);
    assert.equal(document.querySelectorAll("[href]").length, 1);
    assert.equal(document.querySelectorAll("[src]").length, 2);
    assert.match(document.querySelector('meta[http-equiv="Content-Security-Policy"]').getAttribute("content"), /media-src data:(?:;|$)/u);
    assert.doesNotMatch(html, /private-path|att_[a-f0-9]{32}/u);
  });
});

test("Office exports store each referenced MP4 once with the expected page and player contracts", async () => {
  await withPicker(async ({ requests }) => {
    const docReads = [];
    await exportDesignCopy(videoFile, "docx", async ref => { docReads.push(ref); return videoResult(ref); });
    assert.deepEqual(docReads, [videoRef, videoRef2]);
    const wordZip = await JSZip.loadAsync(Uint8Array.from(requests[0].bytes));
    const wordXml = await wordZip.file("word/document.xml").async("string");
    assert.equal(XMLValidator.validate(wordXml), true);
    const wordParagraphs = list(xml.parse(wordXml).document.body.p).map(paragraphText).join("\n");
    assert.match(wordParagraphs, /片段之前[\s\S]*静帧[\s\S]*片段之后[\s\S]*第二段[\s\S]*原稿尾标/u);
    assert.match(wordParagraphs, /回顾之前[\s\S]*静帧[\s\S]*回顾之后/u);
    assert.match(wordParagraphs, /原导出的 DOCX/u);
    assert.equal(wordParagraphs.match(/word\/media\/design-video-1\.mp4/gu).length, 2);
    assert.doesNotMatch(wordXml, /private-path|<w:object|<o:OLEObject|<w:hyperlink/u);
    const contentTypes = xml.parse(await wordZip.file("[Content_Types].xml").async("string")).Types;
    const wordRel = xml.parse(await wordZip.file("word/_rels/document.xml.rels").async("string")).Relationships;
    const videoRels = list(wordRel.Relationship).filter(rel => rel["@_Type"].endsWith("/video"));
    assert.deepEqual(videoRels.map(rel => rel["@_Target"]), ["media/design-video-1.mp4", "media/design-video-2.mp4"]);
    assert.ok(videoRels.every(rel => rel["@_TargetMode"] !== "External"));
    for (const [index, rel] of videoRels.entries()) {
      const path = `word/${rel["@_Target"]}`;
      assert.ok(list(contentTypes.Override).some(part => part["@_PartName"] === `/${path}` && part["@_ContentType"] === "video/mp4"));
      assert.deepEqual(await wordZip.file(path).async("nodebuffer"), index ? secondMp4 : blueMp4);
    }
    assert.equal(wordZip.file(/\.mp4$/u).length, 2);
    assert.equal(wordZip.file(/vbaProject|embeddings|activeX/u).length, 0);

    const slideReads = [];
    await exportDesignCopy(videoFile, "pptx", async ref => { slideReads.push(ref); return videoResult(ref); });
    assert.deepEqual(slideReads, [videoRef, videoRef2]);
    const deckZip = await JSZip.loadAsync(Uint8Array.from(requests[1].bytes));
    const stored = deckZip.file(/\.mp4$/u);
    assert.deepEqual(stored.map(part => part.name).sort(), ["ppt/media/design-video-1.mp4", "ppt/media/design-video-2.mp4"]);
    for (const [index, part] of stored.sort((a, b) => a.name.localeCompare(b.name)).entries()) {
      assert.deepEqual(await part.async("nodebuffer"), index ? secondMp4 : blueMp4);
    }
    const slideParts = deckZip.file(/^ppt\/slides\/slide\d+\.xml$/u);
    const placements = [];
    for (const part of slideParts) {
      const body = await part.async("string");
      assert.equal(XMLValidator.validate(body), true);
      const { cSld, timing } = xml.parse(body).sld;
      const shapes = cSld.spTree;
      const ids = [...list(shapes.nvGrpSpPr).map(props => props.cNvPr["@_id"]),
        ...list(shapes.sp).map(shape => shape.nvSpPr.cNvPr["@_id"]), ...list(shapes.pic).map(pic => pic.nvPicPr.cNvPr["@_id"])];
      assert.equal(new Set(ids).size, ids.length);
      const relPart = part.name.replace(/(slide\d+\.xml)$/u, "_rels/$1.rels");
      const rels = list(xml.parse(await deckZip.file(relPart).async("string")).Relationships.Relationship);
      for (const { nvPicPr, spPr } of list(shapes.pic)) {
        if (!nvPicPr.nvPr.videoFile) continue;
        const rel = rels.find(value => value["@_Id"] === nvPicPr.nvPr.videoFile["@_link"]);
        const native = rels.find(value => value["@_Id"] === nvPicPr.nvPr.extLst.ext.media["@_embed"]);
        assert.equal(rel["@_Target"], native["@_Target"]);
        assert.match(rel["@_Type"], /\/video$/u);
        assert.match(native["@_Type"], /\/media$/u);
        assert.ok([rel, native].every(item => item["@_TargetMode"] !== "External"));
        assert.equal(nvPicPr.cNvPr.hlinkClick["@_action"], "ppaction://media");
        const mediaNodes = list(timing.tnLst.par.cTn.childTnLst.video);
        const mediaTiming = mediaNodes.find(item => item.cMediaNode.tgtEl.spTgt["@_spid"] === nvPicPr.cNvPr["@_id"]);
        assert.equal(mediaTiming.cMediaNode.cTn.stCondLst.cond["@_delay"], "indefinite");
        assert.ok(Number(spPr.xfrm.off["@_y"]) + Number(spPr.xfrm.ext["@_cy"]) <= 540 * 12700);
        placements.push(rel["@_Target"]);
      }
      assert.doesNotMatch(body, /private-path|<p:cmd|<p:oleObj/u);
    }
    assert.deepEqual(placements, ["../media/design-video-1.mp4", "../media/design-video-2.mp4", "../media/design-video-1.mp4"]);
    assert.equal(deckZip.file(/vbaProject|activeX/u).length, 0);
  });
});

test("HTML, Word, and PowerPoint retain paired media emphasis, blanks, continuations and inert provenance", async () => {
  await withPicker(async ({ requests }) => {
    for (const format of ["html", "docx", "pptx"]) {
      const seen = [];
      await exportDesignCopy(mixedFile, format, async ref => { seen.push(ref); return mixedResult(ref); });
      assert.deepEqual(seen, [photoRef, videoRef], format);
    }
    const html = Buffer.from(requests[0].bytes).toString("utf8");
    const { document } = parseHTML(html);
    const cards = [...document.querySelectorAll(".copy-media-pair")];
    assert.deepEqual(cards.map(card => [...card.children].map(child => child.tagName)),
      [["FIGURE", "P"], ["P", "FIGURE"], ["P", "FIGURE"]]);
    assert.deepEqual(cards.map(card => card.querySelector("figcaption")?.textContent), [sideLeft.caption, videoPair.caption, sideRight.caption]);
    assert.deepEqual(cards.map(card => card.querySelector("p").textContent), [photoNarrative, videoNarrative, photoContinued]);
    assert.deepEqual(cards.map(card => card.querySelector("p strong")?.textContent), ["左图解释", "请观察镜头：", "图文续页终标"]);
    assert.equal(cards[1].querySelector("p em")?.textContent, "小组猜想");
    assert.equal(cards[0].querySelector("b"), null);
    assert.deepEqual([...document.querySelectorAll(".copy-source")].map(item => item.textContent),
      [`来源：${photoSource}`, `来源：${clipSource}`, `来源：${photoSource}`]);
    assert.equal(document.querySelectorAll("[href]:not([href^='#']), script, iframe, object, link").length, 0);
    for (const image of document.querySelectorAll("img")) {
      assert.equal(image.getAttribute("width"), "18");
      assert.equal(image.getAttribute("height"), "42");
      assert.equal(image.getAttribute("src"), `data:image/png;base64,${portraitPng.toString("base64")}`);
    }
    assert.doesNotMatch(html, /private-path/u);
    assert.match(html, /img-src data:/u);

    const wordZip = await JSZip.loadAsync(Uint8Array.from(requests[1].bytes));
    const wordXml = await wordZip.file("word/document.xml").async("string");
    assert.equal(XMLValidator.validate(wordXml), true);
    const word = xml.parse(wordXml).document.body;
    const layout = list(word.tbl).map(table => list(list(table.tr)[0].tc));
    const paragraphs = cell => list(cell.p).map(paragraphText).join("\n");
    const drawing = cell => list(cell.p).flatMap(p => list(p.r)).find(run => run.drawing)?.drawing;
    for (const [index, shape] of [drawing(layout[0][0]), drawing(layout[2][1])].entries()) {
      assert.ok(shape, index);
      const { extent } = shape.inline;
      assert.ok(Math.abs(Number(extent["@_cx"]) / Number(extent["@_cy"]) - 18 / 42) < .001);
    }
    assert.match(paragraphs(layout[0][0]), /肖像图注/u);
    assert.equal(paragraphs(layout[0][1]), photoNarrative);
    assert.equal(paragraphs(layout[1][0]), videoNarrative);
    const wordVideoRuns = list(list(layout[1][0].p)[0].r);
    assert.ok(wordVideoRuns.some(run => valueOfText(run.t) === "请观察镜头：" && run.rPr?.b !== undefined));
    assert.ok(wordVideoRuns.some(run => valueOfText(run.t) === "小组猜想" && run.rPr?.i !== undefined));
    assert.match(paragraphs(layout[1][1]), /原件视频图注[\s\S]*word\/media\/design-video-1\.mp4/u);
    assert.equal(paragraphs(layout[2][0]), photoContinued);
    assert.match(paragraphs(layout[2][1]), /重复图注/u);
    const sourceLines = list(word.p).map(paragraphText).filter(line => line.startsWith("来源："));
    assert.deepEqual(sourceLines, [`来源：${photoSource}`, `来源：${clipSource}`, `来源：${photoSource}`]);
    const wordImages = wordZip.file(/^word\/media\/[^/]+\.png$/u);
    assert.equal(wordImages.length, 1);
    assert.deepEqual(await wordImages[0].async("nodebuffer"), portraitPng);
    assert.deepEqual(await wordZip.file("word/media/design-video-1.mp4").async("nodebuffer"), blueMp4);
    assert.doesNotMatch(wordXml, /<w:hyperlink|<w:object|private-path/u);

    const ppt = await JSZip.loadAsync(Uint8Array.from(requests[2].bytes));
    const parts = ppt.file(/^ppt\/slides\/slide\d+\.xml$/u);
    const pics = [];
    const deckBoxes = [];
    for (const part of parts) {
      const s = xml.parse(await part.async("string")).sld.cSld.spTree;
      const boxes = list(s.sp).map(shape => {
        const lines = list(shape.txBody?.p);
        return { text: lines.map(paragraphText).join(""), lines, off: shape.spPr.xfrm.off, slide: part.name };
      });
      deckBoxes.push(...boxes);
      const relPart = part.name.replace(/(slide\d+\.xml)$/u, "_rels/$1.rels");
      const rels = list(xml.parse(await ppt.file(relPart).async("string")).Relationships.Relationship);
      assert.ok(rels.every(item => item["@_TargetMode"] !== "External"));
      for (const pic of list(s.pic)) {
        if (pic.nvPicPr.nvPr.videoFile) continue;
        const { ext, off } = pic.spPr.xfrm;
        const box = boxes.find(item => /(?:左|右)图解释/u.test(item.text));
        assert.ok(box);
        assert.equal(box.off["@_y"], off["@_y"], "Visual and text share a row");
        assert.ok(Math.abs(Number(ext["@_cx"]) / Number(ext["@_cy"]) - 18 / 42) < .001);
        const rel = rels.find(item => item["@_Id"] === pic.blipFill.blip["@_embed"]);
        assert.deepEqual(await ppt.file(`ppt/${rel["@_Target"].slice(3)}`).async("nodebuffer"), portraitPng);
        pics.push({ text: box.text, x: Number(off["@_x"]), right: Number(off["@_x"]) + Number(ext["@_cx"]), textX: Number(box.off["@_x"]) });
      }
    }
    assert.equal(pics.length, 2);
    assert.ok(pics[0].right < pics[0].textX);
    assert.ok(pics[1].x > pics[1].textX);
    const videoBox = deckBoxes.find(box => box.text.startsWith("请观察镜头"));
    assert.deepEqual(videoBox?.lines.map(line => paragraphText(line).trim()), videoNarrative.split("\n"));
    assert.ok(list(videoBox.lines[0].r).some(run => valueOfText(run.t) === "请观察镜头：" && run.rPr["@_b"] === "1"));
    assert.ok(list(videoBox.lines[0].r).some(run => valueOfText(run.t) === "小组猜想" && run.rPr["@_i"] === "1"));
    const endBox = deckBoxes.find(box => box.text.includes("图文续页终标"));
    assert.ok(endBox && endBox.slide !== deckBoxes.find(box => box.text.startsWith("右图解释"))?.slide);
    assert.ok(endBox.lines.flatMap(line => list(line.r)).some(run => valueOfText(run.t) === "图文续页终标" && run.rPr["@_b"] === "1" &&
      run.rPr.solidFill?.srgbClr?.["@_val"] === "3F6237"));
    const text = deckBoxes.map(box => box.text).join("");
    assert.doesNotMatch(text, /\*\*/u);
    assert.equal(text.split("图文续页终标").length - 1, 1);
    for (const expected of [sideLeft.caption, "比较 <b>不是标记</b>", inertLink, sideRight.caption, "图文续页终标", "另一章节尾标",
      videoPair.caption, photoSource, clipSource]) assert.ok(text.includes(expected), expected);
    assert.deepEqual(await ppt.file("ppt/media/design-video-1.mp4").async("nodebuffer"), blueMp4);
  });
});

test("fixed design text colors agree in HTML and editable Office runs without changing the Markdown source", async () => {
  const expected = {
    红光: "8C3F34", 紫光: "634B8B", 青光: "1A6259", 蓝光: "2D5C96", 琥珀光: "79501D", 绿光: "3F6237", 并排观察: "634B8B",
  };
  const source = [
    "先看 **:red[红光]**、:violet[紫光]、:teal[青光]、:blue[蓝光]、:amber[琥珀光]。",
    "| 清单 | 实物 |\n| --- | --- |\n| 自然光 | :green[绿光] |",
    "` :red[代码不着色]`、[链接 :blue[不着色]](https://probe.invalid/) 和 :pink[未知不着色]。",
    String.raw`\(\text{:red[formula]}\)`,
    yc({ type: "table", columns: ["原有数据"], rows: [[":green[图表数据原样]"]] }),
    yc({ ...videoPair, text: "**镜头一：**看 :violet[并排观察]\n\n____（填空）____" }),
  ].join("\n\n");
  const file = { ...design, page_count: 1, pages: [{ title: "固定文字颜色", body: source }] };
  const expectedNames = new Set(Object.keys(expected));
  const expectedColors = new Set(Object.values(expected));
  const assertColors = (runs) => {
    const selected = runs.filter(([value, color]) => expectedNames.has(value) || expectedColors.has(color));
    assert.equal(selected.length, Object.keys(expected).length);
    assert.deepEqual(Object.fromEntries(selected), expected);
  };
  await withPicker(async ({ requests }) => {
    assert.equal(await exportDesignCopy(file, "md", () => assert.fail("Markdown may not read the media")), "saved");
    assert.ok(Buffer.from(requests[0].bytes).toString("utf8").includes(source));
    for (const format of ["html", "docx", "pptx"]) {
      const refs = [];
      assert.equal(await exportDesignCopy(file, format, async ref => { refs.push(ref); return videoResult(ref); }), "saved");
      assert.deepEqual(refs, [videoRef]);
    }
    const { document } = parseHTML(Buffer.from(requests[1].bytes).toString("utf8"));
    assertColors([...document.querySelectorAll("span[style^='color:']")].map(node => [node.textContent, node.style.color.slice(1).toUpperCase()]));
    assert.equal(document.querySelector("a, script"), null);
    assert.ok(document.querySelector("code")?.textContent.includes(":red[代码不着色]"));
    assert.match(document.body.textContent, /:green\[图表数据原样\]/u);

    const word = await JSZip.loadAsync(Uint8Array.from(requests[2].bytes));
    const docXml = await word.file("word/document.xml").async("string");
    assert.equal(XMLValidator.validate(docXml), true);
    const { body } = xml.parse(docXml).document;
    const wordRuns = [...list(body.p), ...list(body.tbl).flatMap(table => list(table.tr)
      .flatMap(row => list(row.tc).flatMap(cell => list(cell.p))))].flatMap(paragraph => list(paragraph.r));
    assertColors(wordRuns.map(run => [valueOfText(run.t), run.rPr?.color?.["@_val"]]));
    assert.ok(wordRuns.some(run => valueOfText(run.t) === "红光" && run.rPr?.b !== undefined));
    assert.match(docXml, /:green\[图表数据原样\]/u);

    const ppt = await JSZip.loadAsync(Uint8Array.from(requests[3].bytes));
    const pptRuns = [];
    for (const part of ppt.file(/^ppt\/slides\/slide\d+\.xml$/u)) {
      const slide = await part.async("string");
      assert.equal(XMLValidator.validate(slide), true);
      const { sp, graphicFrame } = xml.parse(slide).sld.cSld.spTree;
      const tables = list(graphicFrame).flatMap(frame => list(frame.graphic.graphicData.tbl));
      const paragraphs = [...list(sp).flatMap(shape => list(shape.txBody?.p)), ...tables.flatMap(table => list(table.tr)
        .flatMap(row => list(row.tc).flatMap(cell => list(cell.txBody?.p))))];
      pptRuns.push(...paragraphs.flatMap(paragraph => list(paragraph.r)));
    }
    assertColors(pptRuns.map(run => [valueOfText(run.t), run.rPr?.solidFill?.srgbClr?.["@_val"]]));
    assert.ok(pptRuns.some(run => valueOfText(run.t) === "红光" && run.rPr?.["@_b"] === "1"));
    assert.match(pptRuns.map(run => valueOfText(run.t)).join(""), /:green\[图表数据原样\]/u);
  });
});

test("unavailable, ungranted, unsupported, or over-budget materials never reach Save As", async () => {
  await withPicker(async ({ requests }) => {
    await assert.rejects(exportDesignCopy(videoFile, "html"), /可能已过期或失去授权/u);
    await assert.rejects(exportDesignCopy(videoFile, "docx", async () => { throw new Error("private-path"); }),
      error => /可能已过期或失去授权/u.test(error.message) && !error.message.includes("private-path"));
    for (const body of [yc({ type: "media", ref: videoRef, source_url: "https://fake.invalid" }),
      yc({ type: "media", ref: photoRef, caption: "图".repeat(121) }), yc({ type: "media", ref: photoRef, side: "right" }),
      yc({ type: "media", ref: "file:///C:/fake.mp4" }), clip.slice(0, -3),
      [...Array(16).fill(chart), clip].join("\n\n")]) {
      const file = { ...videoFile, page_count: 1, pages: [{ title: "无效", body }] };
      await assert.rejects(exportDesignCopy(file, "pptx", async () => assert.fail("Invalid marker must never reach the resolver")),
        /无效或不完整的材料引用/u);
    }
    await assert.rejects(exportDesignCopy(videoFile, "html", async ref => ({ ...videoResult(ref), mime_type: "video/webm" })), /格式不受支持/u);
    await assert.rejects(exportDesignCopy(videoFile, "html", async ref => ({ ...videoResult(ref), bytes: new Uint8Array(48) })), /不是受支持的 MP4/u);
    await assert.rejects(exportDesignCopy(mixedFile, "docx", async () => ({ ...mixedResult(photoRef), bytes: portraitPng.subarray(0, 100) })), /不是受支持的 PNG/u);
    await assert.rejects(exportDesignCopy(mixedFile, "html", async () => ({ ...mixedResult(photoRef), bytes: new Uint8Array(8 * 1024 * 1024 + 1) })), /8 MiB/u);
    for (const source_url of ["javascript:alert(1)", "file:///C:/fake.png", "https://a:secret@source.example.invalid/photo",
      "http://source.example.invalid/photo", photoSource + "?private=1", photoSource + "#fragment", photoSource + "a".repeat(4096)]) {
      await assert.rejects(exportDesignCopy(mixedFile, "html", async ref => ({ ...mixedResult(ref), source_url })),
        error => /无法确认设计材料的来源记录/u.test(designCopyFailure(error)) && !designCopyFailure(error).includes(source_url));
    }
    assert.equal(designCopyFailure(new Error("secret URL and native fields")), "未能确认副本已完整保存。");
    assert.equal(designCopyFailure({ message: "unsafe message" }), "未能确认副本已完整保存。");
    const max = 16 * 1024 * 1024;
    const oversized = new Uint8Array(max + 1);
    oversized.set(blueMp4);
    await assert.rejects(exportDesignCopy(videoFile, "html", async ref => ({ ...videoResult(ref), bytes: oversized })), /16 MiB/u);
    await assert.rejects(exportDesignCopy(videoFile, "html", async ref => ({ ...videoResult(ref), bytes: oversized.subarray(0, max) })),
      /材料超过系统另存为/u);
    const nested = { ...videoFile, page_count: 1, pages: [{ title: "引用示例", body: clip.split("\n").map(line => `> ${line}`).join("\n") }] };
    await exportDesignCopy(nested, "html", async () => assert.fail("Quoted code must never invoke the resolver"));
    assert.equal(parseHTML(Buffer.from(requests[0].bytes).toString("utf8")).document.querySelector("video"), null);
    await exportDesignCopy(videoFile, "md", async () => assert.fail("Markdown source must not read video bytes"));
    assert.match(Buffer.from(requests[1].bytes).toString("utf8"), new RegExp(videoRef, "u"));
    assert.equal(requests.length, 2);
  });
});

test("DOCX bytes reopen as portrait editable text, lists, tables and page break", async t => {
  await withPicker(async ({ requests }) => {
    assert.equal(await exportDesignCopy({ ...design, format: "docx" }, "docx"), "saved");
    assert.equal(requests.length, 1);
    const archive = await JSZip.loadAsync(Uint8Array.from(requests[0].bytes));
    const document = await archive.file("word/document.xml").async("string");
    assert.equal(XMLValidator.validate(document), true);
    const word = xml.parse(document).document.body;
    const geometry = word.sectPr.pgSz;
    assert.ok(Number(geometry["@_w"]) < Number(geometry["@_h"]));
    assert.match(document, /<w:br w:type="page"/u);
    assert.match(document, /<w:numPr>/u);
    assert.equal(list(word.tbl).length, 6);
    assert.match(document, /<w:vertAlign w:val="superscript"\s*\/>/u);
    for (const phrase of ["第一页", "第二页", "核对数", "读数19", "讨论条目", "原标记", "2.125", "冷读尾标89"]) assert.ok(document.includes(phrase), phrase);
    assert.doesNotMatch(document, /PRIVATE_PROGRAM/u);
    assert.equal(archive.file(/vbaProject|embeddings|\/media\//u).length, 0);
    t.diagnostic(`DOCX copy readback: ${requests[0].bytes.length} bytes, portrait page dimensions, 6 tables, explicit page break`);
  });
});

test("Word keeps the authored numbers when only one item in a group needs text fallback", async () => {
  const body = "1. 第一步  \n   续行\n2. 第二步\n\n独立段落\n\n1. 普通甲\n2. 普通乙";
  const file = { ...design, format: "docx", page_count: 1, pages: [{ title: "清单读回", body }] };
  await withPicker(async ({ requests }) => {
    await exportDesignCopy(file, "docx");
    const archive = await JSZip.loadAsync(Uint8Array.from(requests[0].bytes));
    const document = xml.parse(await archive.file("word/document.xml").async("string")).document;
    const paragraphs = list(document.body.p);
    for (const [name, expected] of [["第一步", "1. 第一步"], ["第二步", "2. 第二步"]]) {
      const paragraph = paragraphs.find(item => paragraphText(item).includes(name));
      assert.equal(paragraphText(paragraph), expected);
      assert.equal(paragraph.pPr?.numPr, undefined);
    }
    assert.ok(paragraphs.some(item => paragraphText(item) === "续行"));
    const ordinary = paragraphs.filter(item => paragraphText(item).startsWith("普通"));
    assert.deepEqual(ordinary.map(paragraphText), ["普通甲", "普通乙"]);
    assert.ok(ordinary.every(item => item.pPr.numPr));
  });
});

test("PPTX bytes reopen as 16:9 editable objects with continuations and full tail", async t => {
  await withPicker(async ({ requests }) => {
    assert.equal(await exportDesignCopy({ ...design, format: "pptx" }, "pptx"), "saved");
    assert.equal(requests.length, 1);
    const archive = await JSZip.loadAsync(Uint8Array.from(requests[0].bytes));
    const presentation = xml.parse(await archive.file("ppt/presentation.xml").async("string")).presentation;
    assert.equal(Number(presentation.sldSz["@_cx"]) * 9, Number(presentation.sldSz["@_cy"]) * 16);
    const slides = archive.file(/^ppt\/slides\/slide\d+\.xml$/u);
    assert.ok(slides.length > 2, "long page continues without reducing the document to the current slide");
    let body = "";
    let editableBoxes = 0;
    const paragraphs = [];
    const tables = [];
    for (const file of slides) {
      const source = await file.async("string");
      assert.equal(XMLValidator.validate(source), true);
      assertDrawingParagraphProperties(orderedXml.parse(source));
      const elements = xml.parse(source).sld.cSld.spTree;
      assert.equal(elements.pic, undefined);
      const shapes = list(elements.sp);
      const frames = list(elements.graphicFrame);
      for (const transform of [...shapes.map(shape => shape.spPr.xfrm), ...frames.map(frame => frame.xfrm)]) {
        const { off, ext } = transform;
        const size = presentation.sldSz;
        assert.ok(Number(off["@_x"]) + Number(ext["@_cx"]) <= Number(size["@_cx"]));
        assert.ok(Number(off["@_y"]) + Number(ext["@_cy"]) <= Number(size["@_cy"]));
      }
      editableBoxes += shapes.filter(shape => shape.txBody).length;
      paragraphs.push(...shapes.flatMap(shape => list(shape.txBody?.p)));
      tables.push(...frames.map(frame => frame.graphic.graphicData.tbl).filter(Boolean));
      body += source;
    }
    assert.ok(editableBoxes > 30);
    assert.ok(tables.length >= 3, "Markdown, timeline, and named scatter data are native tables");
    const prose = paragraphs.find(item => paragraphText(item).startsWith("重点：文字不作"));
    const cells = tables.flatMap(table => list(table.tr).flatMap(row => list(row.tc)));
    const richCell = cells.find(cell => cellText(cell) === "表格左 强调 表格右");
    assert.ok(list(prose?.r).some(run => valueOfText(run.t) === "重点：" && run.rPr["@_b"] === "1"));
    assert.equal(list(richCell?.txBody.p).length, 1);
    assert.ok(list(richCell.txBody.p.r).some(run => valueOfText(run.t) === "强调" && run.rPr["@_b"] === "1"));
    assert.match(body, /<a:buChar\b/u);
    assert.equal(paragraphs.find(item => paragraphText(item).startsWith("编号甲")).pPr.buAutoNum["@_startAt"], "3");
    assert.equal(paragraphs.find(item => paragraphText(item).startsWith("编号乙")).pPr.buAutoNum["@_startAt"], "4");
    assert.match(body, /baseline="30000"/u);
    assert.ok(!body.includes("\\(x^2+1\\)"));
    for (const phrase of ["第一页", "第二页", "核对数", "讨论条目", "原标记", "第24节", "冷读尾标89"]) assert.ok(body.includes(phrase), phrase);
    assert.equal(body.match(/冷读尾标89/gu)?.length, 1);
    assert.doesNotMatch(body, /PRIVATE_PROGRAM/u);
    const chartParts = archive.file(/^ppt\/charts\/chart\d+\.xml$/u);
    assert.equal(chartParts.length, 4);
    const charts = (await Promise.all(chartParts.map(part => part.async("string")))).map(source => {
      assert.equal(XMLValidator.validate(source), true);
      return xml.parse(source).chartSpace.chart.plotArea;
    });
    for (const area of charts) {
      const type = ["barChart", "lineChart", "pieChart", "scatterChart"].find(key => area[key]);
      const axes = ["catAx", "dateAx", "valAx", "serAx"].flatMap(key => list(area[key]));
      const ids = new Set(axes.map(axis => axis.axId["@_val"]));
      const refs = list(area[type].axId).map(axis => axis["@_val"]);
      assert.equal(new Set(refs).size, type === "pieChart" ? 0 : 2, type);
      assert.equal(refs.length, ids.size, type);
      assert.ok(refs.every(id => ids.has(id)) && axes.every(axis => ids.has(axis.crossAx["@_val"])), type);
    }
    const bars = charts.find(item => item.barChart).barChart.ser;
    assert.deepEqual(list(bars.cat.multiLvlStrRef.multiLvlStrCache.lvl.pt).map(point => point.v), Array.from({ length: 10 }, (_, i) => `读数${i + 10}`));
    assert.deepEqual(list(bars.val.numRef.numCache.pt).map(point => Number(point.v)), Array.from({ length: 10 }, (_, i) => i - 1));
    assert.ok(charts.some(item => item.lineChart) && charts.some(item => item.pieChart) && charts.some(item => item.scatterChart));
    const sheets = archive.file(/^ppt\/embeddings\/Microsoft_Excel_Worksheet\d+\.xlsx$/u);
    assert.equal(sheets.length, 4);
    const workbooks = await Promise.all(sheets.map(async part => JSZip.loadAsync(await part.async("uint8array"))));
    const values = await Promise.all(workbooks.map(async workbook => {
      assert.equal(workbook.file(/externalLink|vbaProject/u).length, 0);
      const worksheet = await workbook.file("xl/worksheets/sheet1.xml").async("string");
      const shared = await workbook.file("xl/sharedStrings.xml").async("string");
      assert.equal(XMLValidator.validate(worksheet), true);
      assert.equal(XMLValidator.validate(shared), true);
      assert.doesNotMatch(worksheet, /<f[ >]/u);
      return shared;
    }));
    assert.ok(values.some(source => source.includes("=未执行&amp;lt;") && source.includes("二 &amp; 三")));
    t.diagnostic(`PPTX copy readback: ${requests[0].bytes.length} bytes, ${slides.length} 16:9 slides, ${tables.length} native tables, 4 editable data charts`);
  });
});

test("PPTX continues a native table without skipping cells or repeating data rows", async () => {
  const rows = Array.from({ length: 27 }, (_, index) => `| 指标${String(index).padStart(2, "0")} | ${"较长的中文内容用于测试单元格内的折行。".repeat(4)} 读回${index} |\n`);
  const file = { ...design, format: "pptx", page_count: 1,
    pages: [{ title: "分批核对", body: "| 指标列 | 说明列 |\n| --- | --- |\n" + rows.join("") }] };
  await withPicker(async ({ requests }) => {
    await exportDesignCopy(file, "pptx");
    const archive = await JSZip.loadAsync(Uint8Array.from(requests[0].bytes));
    const slides = archive.file(/^ppt\/slides\/slide\d+\.xml$/u);
    assert.ok(slides.length > 1);
    let body = "";
    for (const part of slides) {
      const source = await part.async("string");
      const frame = xml.parse(source).sld.cSld.spTree.graphicFrame;
      const table = frame.graphic.graphicData.tbl;
      assert.match(source, /指标列/u);
      const sum = list(table.tr).reduce((height, row) => height + Number(row["@_h"]), 0);
      assert.ok(Number(frame.xfrm.off["@_y"]) + sum < 540 * 12700);
      body += source;
    }
    for (let index = 0; index < rows.length; index++) {
      const id = `指标${String(index).padStart(2, "0")}`;
      assert.equal(body.split(id).length - 1, 1, id);
      assert.match(body, new RegExp(`读回${index}</a:t>`, "u"));
    }
  });
});

test("PPTX moves a normal row intact, splitting only a row taller than one slide", async () => {
  const short = Array.from({ length: 15 }, (_, index) => `| 第${index + 1}课 | 一行 |`);
  const fits = "例".repeat(35);
  const oversized = "证".repeat(900);
  const file = { ...design, format: "pptx", page_count: 1,
    pages: [{ title: "", body: ["| 课次 | 内容 |", "| --- | --- |", ...short,
      `| 第16课 | ${fits} |`, `| 第17课 | ${oversized} |`].join("\n") }] };
  await withPicker(async ({ requests }) => {
    await exportDesignCopy(file, "pptx");
    const archive = await JSZip.loadAsync(Uint8Array.from(requests[0].bytes));
    const pages = archive.file(/^ppt\/slides\/slide\d+\.xml$/u);
    const rows = await Promise.all(pages.map(async part => {
      const slide = xml.parse(await part.async("string")).sld;
      const tables = list(slide.cSld.spTree.graphicFrame).map(frame => frame.graphic.graphicData.tbl);
      return tables.flatMap(table => list(table.tr).map(row => list(row.tc).map(cellText)));
    }));
    assert.deepEqual(rows[0].slice(1).map(row => row[0]), Array.from({ length: 15 }, (_, i) => `第${i + 1}课`));
    assert.deepEqual(rows[1][1], ["第16课", fits]);
    assert.equal(rows.flat().filter(row => row[0] === "第16课").length, 1);
    const split = rows.flat().filter(row => row[0] === "第17课" || row[0] === "续");
    assert.ok(split.length > 1);
    assert.equal(split[0][0], "第17课");
    assert.ok(split.slice(1).every(row => row[0] === "续"));
    assert.equal(split.map(row => row[1]).join(""), oversized);
  });
});

test("Office formula scripts bind to an entire compound base without changing simple scripts", async () => {
  const tex = ["x^2", "{a+b}^2", "\\frac{a}{b}^2", "{x_1}^2", "(-2)^2"];
  const source = (index) => `公式${index + 1}：\\(${tex[index]}\\)`;
  const file = { ...design, page_count: 1, pages: [{ title: "脚标读回", body: tex.map((_, index) => source(index)).join("\n\n") }] };
  const expected = ["公式1：x[sup:2]", "公式2：(a+b)[sup:2]", "公式3：((a)/(b))[sup:2]", "公式4：(x[sub:1])[sup:2]", source(4)];
  const readRuns = (paragraph, script) => list(paragraph.r).map(run => {
    const value = valueOfText(run.t);
    const kind = script(run.rPr);
    return kind ? `[${kind}:${value}]` : value;
  }).join("").replace(/\s+/gu, "");
  await withPicker(async ({ requests }) => {
    await exportDesignCopy({ ...file, format: "docx" }, "docx");
    await exportDesignCopy({ ...file, format: "pptx" }, "pptx");
    const word = await JSZip.loadAsync(Uint8Array.from(requests[0].bytes));
    const slides = await JSZip.loadAsync(Uint8Array.from(requests[1].bytes));
    const document = xml.parse(await word.file("word/document.xml").async("string")).document;
    const deck = xml.parse(await slides.file("ppt/slides/slide1.xml").async("string")).sld;
    const paragraphs = list(document.body.p);
    const boxes = list(deck.cSld.spTree.sp).flatMap(shape => list(shape.txBody?.p));
    const wordScript = style => ({ superscript: "sup", subscript: "sub" })[style?.vertAlign?.["@_val"]];
    const slideScript = style => Number(style?.["@_baseline"]) > 0 ? "sup" : Number(style?.["@_baseline"]) < 0 ? "sub" : undefined;
    assert.deepEqual(paragraphs.map(item => readRuns(item, wordScript)).filter(value => value.startsWith("公式")), expected);
    assert.deepEqual(boxes.map(item => readRuns(item, slideScript)).filter(value => value.startsWith("公式")), expected);
  });
});

test("browser reads offline design charts, diagrams, paired stills, and native MP4 playback", {
  skip: !process.env.YICHEN_PLAYWRIGHT_PACKAGE || !process.env.YICHEN_BROWSER_EXECUTABLE_PATH,
  timeout: 30_000,
}, async t => {
  assert.ok(process.env.YICHEN_ARTIFACT_OUTPUT, "Use the managed workspace_artifacts.py run wrapper");
  const fixture = await build({
    stdin: { contents: `export { exportDesignCopy } from './modules/conversation/design/design-export.ts';`,
      resolveDir: source, loader: "ts" },
    globalName: "designFixture", bundle: true, write: false, target: "es2022", platform: "browser", format: "iife",
    jsx: "automatic", loader: { ".css": "empty" }, define: { "process.env.NODE_ENV": '"production"' },
  });
  const { chromium } = realRequire(process.env.YICHEN_PLAYWRIGHT_PACKAGE);
  const browser = await chromium.launch({ executablePath: process.env.YICHEN_BROWSER_EXECUTABLE_PATH, headless: true,
    args: ["--disable-background-networking", "--no-proxy-server", "--host-resolver-rules=MAP * ~NOTFOUND"] });
  try {
    const context = await browser.newContext({ serviceWorkers: "block" });
    const stage = "https://design-export-fixture.invalid";
    const unexpected = [];
    let offlineCopy;
    await context.route("**/*", route => {
      const url = new URL(route.request().url());
      if (url.origin === stage && url.pathname === "/") return route.fulfill({
        contentType: "text/html",
        headers: { "Content-Security-Policy": "default-src 'none'; script-src 'self'; img-src data:; connect-src 'none'" },
        body: '<!doctype html><title>Offline design export fixture</title><script src="/fixture.js"></script>',
      });
      if (url.origin === stage && url.pathname === "/fixture.js") {
        return route.fulfill({ contentType: "text/javascript", body: fixture.outputFiles[0].text });
      }
      if (url.origin === stage && url.pathname === "/offline-copy.html" && offlineCopy) {
        return route.fulfill({ contentType: "text/html; charset=utf-8", body: offlineCopy });
      }
      unexpected.push(url.href);
      return route.abort();
    });
    const page = await context.newPage();
    await page.goto(stage);
    await page.evaluate(() => {
      window.exportViolations = [];
      window.addEventListener("securitypolicyviolation", ({ effectiveDirective }) => window.exportViolations.push(effectiveDirective));
    });
    const exportBytes = (file, format, materials = {}) => page.evaluate(async ({ file, format, materials }) => {
      let received;
      window.__TAURI_INTERNALS__ = { async invoke(_name, { request }) {
        received = request.payload.file.bytes;
        return { ...request, outcome: { status: "succeeded", data: { status: "saved", size_bytes: received.length } } };
      } };
      await window.designFixture.exportDesignCopy({ ...file, format }, format, async ref => {
        const material = materials[ref];
        if (!material) throw new Error("Not a fixture material");
        return { ...material, bytes: Uint8Array.from(material.bytes) };
      });
      return received;
    }, { file, format, materials });
    const picturePixels = async picture => page.evaluate(async base64 => {
      const image = new Image();
      image.src = "data:image/png;base64," + base64;
      await image.decode();
      const canvas = document.createElement("canvas");
      canvas.width = image.width;
      canvas.height = image.height;
      const ctx = canvas.getContext("2d");
      ctx.drawImage(image, 0, 0);
      const { data } = ctx.getImageData(0, 0, image.width, image.height);
      let colored = 0, ink = 0, blue = 0;
      for (let offset = 0; offset < data.length; offset += 4) {
        const r = data[offset], g = data[offset + 1], b = data[offset + 2], a = data[offset + 3];
        if (a <= 180) continue;
        if (Math.max(r, g, b) - Math.min(r, g, b) > 28) colored++;
        if (r + g + b < 610) ink++;
        if (b > 160 && b > r + 60 && b > g + 45) blue++;
      }
      return { width: image.width, height: image.height, colored, ink, blue };
    }, await picture.async("base64"));
    const bytes = await exportBytes(design, "docx");
    const archive = await JSZip.loadAsync(Uint8Array.from(bytes));
    const pictures = archive.file(/^word\/media\/[^/]+\.png$/u);
    assert.equal(pictures.length, 4);
    for (const picture of pictures) {
      const pixels = await picturePixels(picture);
      assert.ok(pixels.width >= 720 && pixels.height >= 300 && pixels.colored > 100, JSON.stringify(pixels));
    }
    const document = await archive.file("word/document.xml").async("string");
    assert.equal(XMLValidator.validate(document), true);
    assert.equal(list(xml.parse(document).document.body.tbl).length, 6);
    t.diagnostic(`DOCX numeric readback: ${bytes.length} bytes, four nonblank embedded chart images, six editable tables`);

    const diagrams = [
      { type: "drawing", size: [240, 140], elements: [{ type: "circle", cx: 120, cy: 70, r: 34, fill: "blue" }] },
      { type: "function", expression: ["+", ["^", "x", 2], 1], domain: [-2, 3], range: [0, 12] },
      { type: "tree", nodes: [{ label: "根枝75", children: [{ label: "小枝76", detail: "透气孔77" }] }] },
      { type: "flow", nodes: [["a", "进料85"], ["b", "复核86"], ["c", "备用87"]], edges: [["a", "b", "检收88"]] },
      { type: "network", nodes: [["m", "同名节点91"], ["n", "同名节点91"], ["o", "出口92"]], edges: [["m", "n", "协作93"]] },
    ];
    const file = { ...design, page_count: 1, pages: [{ title: "示意图读回", body: diagrams.map(yc).join("\n\n") }] };
    for (const format of ["docx", "pptx"]) {
      const copy = await JSZip.loadAsync(Uint8Array.from(await exportBytes(file, format)));
      const pngs = copy.file(format === "docx" ? /^word\/media\/[^/]+\.png$/u : /^ppt\/media\/[^/]+\.png$/u);
      assert.equal(pngs.length, 5, format);
      const stats = [];
      for (const png of pngs) stats.push(await picturePixels(png));
      assert.ok(stats.every(item => item.width > 40 && item.height > 40 && item.ink > 80), JSON.stringify(stats));
      assert.ok(stats.some(item => item.blue > 1_000), "The authored filled blue circle is visible as real pixels");
      let tables;
      if (format === "docx") {
        const word = xml.parse(await copy.file("word/document.xml").async("string")).document;
        tables = list(word.body.tbl).flatMap(table => list(table.tr).flatMap(row => list(row.tc)
          .map(cell => list(cell.p).map(paragraphText).join(""))));
      } else {
        const slideParts = copy.file(/^ppt\/slides\/slide\d+\.xml$/u);
        const trees = await Promise.all(slideParts.map(async part => xml.parse(await part.async("string")).sld.cSld.spTree));
        const pics = trees.flatMap(tree => list(tree.pic));
        assert.equal(pics.length, 5);
        for (const pic of pics) {
          const { off, ext } = pic.spPr.xfrm;
          assert.ok(Number(off["@_x"]) + Number(ext["@_cx"]) <= 960 * 12700);
          assert.ok(Number(off["@_y"]) + Number(ext["@_cy"]) <= 540 * 12700);
        }
        tables = trees.flatMap(tree => list(tree.graphicFrame).flatMap(frame =>
          list(frame.graphic.graphicData.tbl?.tr).flatMap(row => list(row.tc).map(cellText))));
      }
      const content = tables.join(" ");
      for (const token of ["120", "70", "34", "blue", "-2", "12", "根枝75", "小枝76", "透气孔77",
        "进料85", "复核86", "备用87", "检收88", "出口92", "协作93"]) assert.ok(content.includes(token), `${format}: ${token}`);
      assert.ok(content.split("同名节点91").length >= 3);
      t.diagnostic(`${format.toUpperCase()} diagram readback: five nonblank local PNGs plus editable tables with authored semantics`);
    }

    const offlineAssets = Object.fromEntries([photoRef, videoRef].map(ref => {
      const asset = mixedResult(ref);
      return [ref, { ...asset, bytes: [...asset.bytes] }];
    }));
    offlineCopy = Buffer.from(await exportBytes(mixedFile, "html", offlineAssets));
    const copyPage = await context.newPage();
    await copyPage.goto(`${stage}/offline-copy.html`);
    await context.setOffline(true);
    const firstPair = copyPage.locator(".copy-media-pair").first();
    const portrait = await firstPair.locator("img").evaluate(async image => {
      await image.decode();
      const canvas = document.createElement("canvas");
      canvas.width = image.naturalWidth;
      canvas.height = image.naturalHeight;
      const ctx = canvas.getContext("2d");
      ctx.drawImage(image, 0, 0);
      const { width, height } = image.getBoundingClientRect();
      return { natural: [canvas.width, canvas.height], ratio: width / height,
        pixel: [...ctx.getImageData(8, 20, 1, 1).data] };
    });
    assert.deepEqual(portrait.natural, [18, 42]);
    assert.ok(Math.abs(portrait.ratio - 18 / 42) < .01);
    assert.ok(portrait.pixel[1] > 100 && portrait.pixel[1] > portrait.pixel[0] + 40 && portrait.pixel[3] === 255);
    const pairPositions = () => firstPair.evaluate(pair => {
      const picture = pair.querySelector("figure").getBoundingClientRect();
      const prose = pair.querySelector("p").getBoundingClientRect();
      return { left: picture.right <= prose.left, stacked: picture.bottom <= prose.top,
        overflow: document.documentElement.scrollWidth > window.innerWidth };
    });
    assert.deepEqual(await pairPositions(), { left: true, stacked: false, overflow: false });
    await copyPage.setViewportSize({ width: 420, height: 700 });
    assert.deepEqual(await pairPositions(), { left: false, stacked: true, overflow: false });
    const player = copyPage.locator("video").first();
    assert.deepEqual(await player.evaluate(video => [video.paused, video.currentTime]), [true, 0]);
    await player.focus();
    await copyPage.keyboard.press("Space");
    await copyPage.waitForFunction(() => document.querySelector("video")?.currentTime > .08, undefined, { timeout: 6_000 });
    const decoded = await player.evaluate(video => {
      const canvas = document.createElement("canvas");
      canvas.width = video.videoWidth;
      canvas.height = video.videoHeight;
      const ctx = canvas.getContext("2d");
      ctx.drawImage(video, 0, 0);
      return { width: canvas.width, height: canvas.height, pixel: [...ctx.getImageData(10, 8, 1, 1).data] };
    });
    assert.equal(decoded.width, 32);
    assert.equal(decoded.height, 16);
    const [r, g, b, a] = decoded.pixel;
    assert.ok(r < g && g < b && b > 160 && a === 255, JSON.stringify(decoded));
    t.diagnostic("Offline HTML: undistorted PNG pixels with side-by-side and stacked prose; native controls start actual AVC decoding after user input");
    assert.deepEqual(unexpected, []);
    assert.deepEqual(await page.evaluate(() => window.exportViolations), []);
  } finally {
    await browser.close();
  }
});
