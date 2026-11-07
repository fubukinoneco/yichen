import assert from "node:assert/strict";
import fs from "node:fs/promises";
import path from "node:path";
import vm from "node:vm";
import { createRequire } from "node:module";
import { fileURLToPath } from "node:url";
import test from "node:test";

const root = fileURLToPath(new URL("../../", import.meta.url));
const uiRoot = path.join(root, "core/beichen_hub/native_ui");
const source = await fs.readFile(path.join(uiRoot, "memes.js"), "utf8");
const helpers = vm.createContext({ escapeHtml: value => String(value) });
vm.runInContext(source, helpers);
const profile = { prefix: "/表情", category: "分类", tags: "标签", id: "编号", separator: "；" };
const meta = { mime_type: "image/png", width: 240, height: 240, size_bytes: 2048, frames: 1 };
const fixture = () => ({
  revision: 1,
  categories: [{ id: "c_1", name: "开心", enabled: true }, { id: "c_2", name: "思考", enabled: true }, { id: "c_3", name: "长名称分类测试", enabled: false }],
  tags: Array.from({ length: 12 }, (_, index) => ({ id: `t_${index}`, name: index === 0 ? "温和" : `标签${index}`, enabled: true })),
  items: Array.from({ length: 54 }, (_, index) => ({ id: `m_${index}`, name: `合成测试图片 ${index}`, category_id: index === 53 ? "c_3" : index % 2 ? "c_2" : "c_1", tag_ids: index === 53 ? ["t_11"] : index % 2 ? ["t_0", "t_1"] : ["t_0"], ...(index === 53 ? { category: "长名称分类测试", tags: ["标签11"] } : {}), enabled: index !== 4, deleted: index === 53, original: meta, small: index === 0 ? null : meta, small_error: index === 0 ? "合成小版本失败" : null })),
  command_profile: { ...profile },
});

test("affected JavaScript parses without a runtime or full Host", async () => {
  const native = await fs.readFile(path.join(root, "core/beichen_hub/native_frontend.py"), "utf8");
  const loader = native.split("def _load_page_template")[1].split("XINGSHI_MODULE2_NATIVE_READ_VIEW_VERSION")[0];
  const scripts = [...loader.matchAll(/"([a-z0-9-]+\.js)"/g)].map(match => match[1]);
  let bundle = (await Promise.all(scripts.map(name => fs.readFile(path.join(uiRoot, name), "utf8")))).join("\n");
  for (const [key, value] of Object.entries({ PATH: "/hub", EMBEDDED: "true", ASSISTANT_NAME_JSON: '"北辰"', ASSISTANT_AVATAR_ATTR_JSON: '""' }))
    bundle = bundle.replaceAll("{{" + key + "}}", value);
  new vm.Script(bundle, { filename: "native-ui-production-bundle.js" });
});

test("management search is AND, includes disabled items, and isolates the recycle bin", () => {
  const catalog = fixture();
  assert.equal(helpers.memeFilteredItems(catalog).length, 53);
  assert.equal(helpers.memeFilteredItems(catalog, { trash: true }).length, 1);
  assert.equal(helpers.memeFilteredItems(catalog, { trash: true, category: "missing", tagIds: ["missing"] }).length, 1, "trash has no taxonomy filters");
  assert.equal(helpers.memeFilteredItems(catalog, { category: "c_2", tagIds: ["t_0", "t_1"] }).length, 26);
  assert.equal(helpers.memeFilteredItems(catalog, { tagIds: ["t_0", "t_11"] }).length, 0);
  assert.equal(helpers.memeFilteredItems(catalog, { query: "m_52" })[0].id, "m_52");
  assert(helpers.memeFilteredItems(catalog).some(item => !item.enabled));
});

test("generated controls use the same namespace as their event bindings", () => {
  const button = vm.runInContext('memeButton("Export", "download", "Export")', helpers);
  assert.match(button, /id="memeExport"/);
});

test("successful HTTP alone cannot certify a mutation or discard a draft", () => {
  const catalog = fixture();
  assert.throws(() => helpers.memeValidateSnapshot({ revision: 1 }), /回读不完整/);
  assert.throws(() => helpers.memeVerifyMutation(catalog, "item.trash", { ids: ["m_1"] }, { revision: 1 }), /回读与本次修改不一致/);
  assert.throws(() => helpers.memeVerifyMutation(catalog, "item.update", { id: "m_1", name: "new" }, { revision: 2 }), /目录在保存后发生变化/);
  assert.doesNotThrow(() => helpers.memeVerifyMutation(catalog, "command.update", { profile }, { revision: 1 }));
  const tags = Array.from({ length: 12 }, (_, index) => `t_${index}`);
  catalog.items[1].tag_ids = [...tags].reverse();
  assert.doesNotThrow(() => helpers.memeVerifyMutation(catalog, "item.update", { id: "m_1", tag_ids: tags }, { revision: 1 }));
});

if (process.argv[2]) test("mock browser: catalogue CRUD, controlled tags, guarded media, drafts, import and channel switches", { timeout: 120000 }, async () => {
  const require = createRequire(import.meta.url);
  const { chromium } = require(process.argv[2]);
  const output = process.argv[3] || path.join(root, "tmp-beichen-meme-library-20261023/review/native-ui");
  await fs.mkdir(output, { recursive: true });
  const nativeSource = await fs.readFile(path.join(root, "core/beichen_hub/native_frontend.py"), "utf8");
  const loader = nativeSource.split("def _load_page_template")[1].split("XINGSHI_MODULE2_NATIVE_READ_VIEW_VERSION")[0];
  const cssNames = [...loader.matchAll(/"([a-z0-9-]+\.css)"/g)].map(match => match[1]);
  const jsNames = [...loader.matchAll(/"([a-z0-9-]+\.js)"/g)].map(match => match[1]);
  const styles = (await Promise.all(cssNames.map(name => fs.readFile(path.join(uiRoot, name), "utf8")))).join("\n");
  const scripts = (await Promise.all(jsNames.map(name => fs.readFile(path.join(uiRoot, name), "utf8")))).join("\n");
  const template = await fs.readFile(path.join(uiRoot, "index.html"), "utf8");
  const makePage = pathname => {
    const values = { NATIVE_UI_STYLES: styles, NATIVE_UI_SCRIPTS: scripts, TITLE: "北辰设置（合成测试）", EMBEDDED: "true", ASSISTANT_AVATAR_TAG: "", BRAND: "北辰", SURFACE_LABEL: "", NAV_LABEL: "北辰设置", NAVIGATION: '<a href="/hub">星核熔炉</a>', FLOATING_CHAT: "", PATH: pathname, ASSISTANT_NAME_JSON: '"北辰"', ASSISTANT_AVATAR_ATTR_JSON: '""' };
    let html = template;
    for (const [key, value] of Object.entries(values)) html = html.replaceAll("{{" + key + "}}", value);
    // Template scripts introduce their own tokens during the first replacement.
    for (const [key, value] of Object.entries(values)) if (!["NATIVE_UI_STYLES", "NATIVE_UI_SCRIPTS"].includes(key)) html = html.replaceAll("{{" + key + "}}", value);
    return html;
  };
  const browser = await chromium.launch({ ...(process.env.YICHEN_TEST_BROWSER_EXECUTABLE ? { executablePath: process.env.YICHEN_TEST_BROWSER_EXECUTABLE } : { channel: "msedge" }), headless: true });
  let observedPage;
  try {
    const context = await browser.newContext({ viewport: { width: 1440, height: 1000 }, deviceScaleFactor: 1 });
    await context.addInitScript(() => {
      window.revokedObjectUrls = [];
      const revoke = URL.revokeObjectURL.bind(URL);
      URL.revokeObjectURL = url => { window.revokedObjectUrls.push(url); revoke(url); };
    });
    const scratch = await context.newPage();
    const png = Buffer.from((await scratch.evaluate(() => {
      const canvas = document.createElement("canvas"); canvas.width = canvas.height = 240;
      const ctx = canvas.getContext("2d"); ctx.fillStyle = "#e1ede8"; ctx.fillRect(0, 0, 240, 240);
      ctx.fillStyle = "#22705a"; ctx.fillRect(52, 36, 136, 136); ctx.fillStyle = "#fff"; ctx.font = "28px sans-serif"; ctx.textAlign = "center"; ctx.fillText("TEST", 120, 115);
      ctx.fillStyle = "#263a34"; ctx.font = "18px sans-serif"; ctx.fillText("合成图片", 120, 210);
      return canvas.toDataURL("image/png");
    })).split(",")[1], "base64");
    await scratch.close();
    const page = await context.newPage(), errors = [], requests = [], mutations = [];
    observedPage=page;
    observedPage.on("pageerror",error => {void fs.appendFile(path.join(output,"page-errors.log"),`${error.message}\n`);});
    page.on("pageerror", error => errors.push(error.message));
    let catalog = fixture(), forceConflict = false, failImportReadback = false, failNextReadback = false, holdNextImport = null;
    let framework = { revision: 1, join_connected_servers: false, group_require_trigger: true, group_regex_triggers: [], tts_reply_policy: "always_text" };
    let napcat = { revision: "1", settings: { work_mode_id: 1, reply: {}, media: {}, speech: {}, segmentation: {} }, routes: [], selected_route_valid: true };
    const deepMerge = (target, patch) => { for (const [key, value] of Object.entries(patch)) target[key] = value && typeof value === "object" && !Array.isArray(value) ? deepMerge({ ...(target[key] || {}) }, value) : value; return target; };
    await context.route("http://meme-ui.test/**", async route => {
      const request = route.request(), url = new URL(request.url()), body = request.postDataJSON(), headers = request.headers();
      if (!url.pathname.startsWith("/api/")) return route.fulfill({ status: 200, contentType: "text/html", body: makePage(url.pathname) });
      requests.push({ url: url.pathname + url.search, method: request.method(), token: headers["x-yichen-embed-token"], body });
      const respond = (data, status = 200) => route.fulfill({ status, contentType: "application/json", body: JSON.stringify(data) });
      if (headers["x-yichen-embed-token"] !== "fixture-token") return respond({ error: "authentication_required" }, 401);
      if (url.pathname === "/api/memes") {
        if (failNextReadback) { failNextReadback = false; return respond({ error: "fixture_readback_failed" }, 503); }
        return respond(catalog);
      }
      if (url.pathname === "/api/memes/image") return route.fulfill({ status: 200, contentType: "image/png", body: png });
      if (url.pathname === "/api/memes/mutate") {
        if (forceConflict || body.expected_revision !== catalog.revision) { forceConflict = false; return respond({ error: "revision_conflict", message: "图库已更改，请刷新后重试" }, 409); }
        mutations.push(structuredClone(body));
        const [kind, action] = body.operation.split("."), rows = kind === "category" ? catalog.categories : kind === "tag" ? catalog.tags : catalog.items;
        const ids = body.ids || (body.id ? [body.id] : []); let id = body.id;
        if (kind === "command") catalog.command_profile = { ...body.profile };
        else if (action === "create") { id = `${kind}_created_${catalog.revision}`; rows.push({ id, name: body.name, enabled: body.enabled !== false }); }
        else if (action === "delete" || action === "merge") {
          if (action === "merge") catalog.items.forEach(item => { if (item.tag_ids.includes(id)) item.tag_ids = [...new Set(item.tag_ids.map(tag => tag === id ? body.target_id : tag))]; });
          const next = rows.filter(row => !ids.includes(row.id));
          if (kind === "tag") catalog.tags = next; else if (kind === "category") catalog.categories = next; else catalog.items = next;
        } else rows.filter(row => ids.includes(row.id)).forEach(row => {
          if (action === "trash") {
            row.category = catalog.categories.find(category => category.id === row.category_id)?.name;
            row.tags = row.tag_ids.map(id => catalog.tags.find(tag => tag.id === id)?.name);
            row.deleted = true;
          } else if (action === "restore") {
            if (!catalog.categories.some(category => category.id === row.category_id)) catalog.categories.push({ id: row.category_id, name: row.category, enabled: true });
            row.tag_ids.forEach((id, index) => { if (!catalog.tags.some(tag => tag.id === id)) catalog.tags.push({ id, name: row.tags[index], enabled: true }); });
            row.deleted = false;
          }
          else for (const key of ["name", "category_id", "tag_ids", "enabled"]) if (key in body) row[key] = body[key];
        });
        catalog.revision++; return respond({ revision: catalog.revision, id, ids });
      }
      if (url.pathname === "/api/memes/import") {
        if (holdNextImport) { const hold = holdNextImport; holdNextImport = null; await hold(); }
        if (Buffer.from(body.data_base64, "base64").toString() === "bad") return respond({ error: "invalid_image", message: "合成坏图" }, 400);
        if (body.expected_revision !== catalog.revision) return respond({ error: "revision_conflict" }, 409);
        const item = { id: `m_import_${catalog.revision}`, name: body.name, category_id: body.category_id, tag_ids: body.tag_ids, enabled: true, deleted: false, original: meta, small: meta, small_error: null };
        catalog.items.unshift(item); catalog.revision++; if (failImportReadback) { failImportReadback = false; failNextReadback = true; } return respond({ revision: catalog.revision, item, deduplicated: false });
      }
      if (url.pathname === "/api/framework/profile") return respond({ display_name: "合成北辰" });
      if (url.pathname === "/api/framework/settings") { if (body) framework = { ...framework, ...body, revision: framework.revision + 1 }; return respond(framework); }
      if (url.pathname === "/api/napcat/settings" || url.pathname === "/api/onebot/settings") {
        if (body) napcat = { ...napcat, revision: String(Number(napcat.revision) + 1), settings: deepMerge(napcat.settings, body) };
        return respond({ ...napcat, onebot_server: { status: "stopped", connected_clients: 0 } });
      }
      return respond({ error: "unexpected_fixture_request", message: url.pathname }, 404);
    });
    const notice = text => page.waitForFunction(value => document.querySelector("#memeNotice")?.textContent.includes(value), text);
    const tab = name => page.getByRole("tab", { name, exact: true }).click();
    const confirm = async (name, permanent = false) => {
      const dialog = page.getByRole("dialog"); await dialog.waitFor();
      if (permanent) await dialog.locator('input[type="checkbox"]').check();
      await dialog.getByRole("button", { name, exact: true }).click();
    };
    const importTaxonomyDialog = () => page.locator("dialog").filter({ has: page.locator("#memeImportTaxonomyName") });
    const writeImportTaxonomy = async (name, noticeText) => {
      await page.locator("#memeImportTaxonomyName").fill(name);
      await importTaxonomyDialog().locator('button[type="submit"]').click();
      await notice(noticeText);
      await importTaxonomyDialog().waitFor({ state: "detached" });
    };
    await page.goto("http://meme-ui.test/hub?v3=persona-memes#access_token=fixture-token");
    await page.locator("#memeGrid .memeCard").first().waitFor();
    assert.equal(await page.locator("#memeGrid .memeCard").count(), 24);
    const importContrast = await page.locator("#memeImportToggle").evaluate(button => {
      const control = getComputedStyle(button), text = getComputedStyle(button.querySelector("span"));
      const luminance = color => color.match(/[\d.]+/g).slice(0, 3).map(Number).map(value => {
        const channel = value / 255; return channel <= .04045 ? channel / 12.92 : ((channel + .055) / 1.055) ** 2.4;
      }).reduce((sum, value, index) => sum + value * [.2126, .7152, .0722][index], 0);
      const a = luminance(text.color), b = luminance(control.backgroundColor);
      return { text: text.color, control: control.color, ratio: (Math.max(a, b) + .05) / (Math.min(a, b) + .05) };
    });
    assert.equal(importContrast.text, importContrast.control, "title count color cannot override primary button text");
    assert(importContrast.ratio >= 4.5, "import button text has at least 4.5:1 contrast");
    assert.equal(await page.locator(".v3RefreshToolbar").count(), 1, "the shared bootstrap must not add a second refresh controller");
    assert.equal(requests.filter(row => row.url.includes("variant=original")).length, 0);
    await page.locator('[data-meme-focus="m_0"]').click();
    assert.match(await page.locator("#memeInspector").innerText(), /默认不可发/);
    await page.locator("#memeOriginal").click();
    await page.waitForFunction(() => document.querySelector("#memePreviewVariant")?.textContent === "原图预览");
    assert.equal(requests.filter(row => row.url.includes("variant=original")).length, 1);
    await page.locator('[data-meme-focus="m_1"]').click();
    assert.equal(await page.locator("[data-item-tag]").count(), 12);
    await page.locator('[data-meme-tag-picker="item"] > details > summary').click();
    for (const input of await page.locator("[data-item-tag]").all()) await input.check();
    await page.locator("#memeItemSave").click(); await notice("图片资料已保存");
    assert.equal(mutations.at(-1).tag_ids.length, 12);
    await page.locator("#memeItemName").fill("尚未保存的草稿");
    page.once("dialog", dialog => dialog.dismiss());
    await page.locator('[data-meme-focus="m_2"]').click();
    assert.equal(await page.locator("#memeItemName").inputValue(), "尚未保存的草稿");
    await page.locator("[data-refresh-now]").click();
    assert.equal(await page.locator("#memeItemName").inputValue(), "尚未保存的草稿");
    await page.locator("#memeItemRevert").click();
    await page.locator('[data-meme-select="m_1"]').check(); await page.locator('[data-meme-select="m_2"]').check();
    await page.locator("#memeBatchAction").selectOption("tags");
    await page.locator('[data-meme-tag-picker="batch"] > details > summary').click();
    for (const input of await page.locator("[data-batch-tag]").all()) await input.check();
    await page.locator("#memeBatchApply").click(); const beforeCancel = mutations.length;
    await page.getByRole("dialog").getByRole("button", { name: "取消", exact: true }).first().click();
    assert.equal(mutations.length, beforeCancel);
    await page.locator("#memeBatchApply").click();
    await confirm("替换标签为“" + catalog.tags.map(row => row.name).join("、") + "”"); await notice("已回读确认");
    assert.equal(mutations.at(-1).ids.length, 2); assert.equal(mutations.at(-1).tag_ids.length, 12);
    await page.locator('[data-meme-focus="m_1"]').click(); await page.locator("#memeTrashItem").click();
    await confirm("放入回收站"); await notice("已放入回收站");
    await tab("回收站（2）"); await page.locator('[data-meme-focus="m_1"]').click();
    assert.equal(await page.locator(".memeFolders").count(), 0);
    assert.equal(await page.locator(".memeFilterTags").count(), 0);
    assert.equal(await page.locator("#memeItemCategory,[data-item-tag]").count(), 0, "trash attributes are read-only text");
    await page.locator("#memeDeleteItem").click();
    const deleteCount = mutations.length;
    await page.getByRole("dialog").getByRole("button", { name: "永久删除", exact: true }).click();
    assert.equal(mutations.length, deleteCount, "permanent delete requires its separate human checkbox");
    await confirm("永久删除", true); await notice("永久删除并回读确认");
    assert(!catalog.items.some(item => item.id === "m_1"));
    await tab("分类管理");
    assert.equal(await page.locator("#memeTaxonomyCancel").count(), 0);
    assert.equal(await page.locator('[data-meme-tax-delete="c_3"]').isDisabled(), false, "trash-only references do not prevent taxonomy deletion");
    await page.locator('[data-meme-tax-edit="c_3"]').click();
    assert(await page.locator("#memeTaxonomyCancel").isVisible());
    assert(await page.locator('#memeTaxonomyForm button[type="submit"]').isDisabled());
    await page.locator("#memeTaxonomyCancel").click();
    assert.equal(await page.locator("#memeTaxonomyCancel").count(), 0);
    await page.locator('[data-meme-tax-delete="c_3"]').click(); await confirm("删除"); await notice("分类已删除");
    await tab("回收站（1）"); await page.locator('[data-meme-focus="m_53"]').click();
    assert.match(await page.locator(".memeTrashAttributes").innerText(), /长名称分类测试/);
    await page.locator("#memeRestoreItem").click(); await notice("图片已恢复");
    assert(catalog.categories.some(category => category.name === "长名称分类测试"));
    await tab("标签库"); await page.locator("#memeTaxonomyName").fill("新增合成标签"); await page.locator("#memeTaxonomyEnabled").uncheck();
    await page.locator("#memeTaxonomyForm button[type=submit]").click(); await notice("标签已保存");
    const createdTag = catalog.tags.find(row => row.name === "新增合成标签"); assert.equal(createdTag.enabled, false);
    await page.locator(`[data-meme-merge-target="${createdTag.id}"]`).selectOption("t_0");
    await page.locator(`[data-meme-tax-merge="${createdTag.id}"]`).click(); await confirm("确认合并"); await notice("标签已合并");
    assert(!catalog.tags.some(row => row.id === createdTag.id));
    assert.equal(await page.locator('[data-meme-tax-delete="t_0"]').isDisabled(), true);
    await tab("指令设置");
    assert(await page.locator('#memeCommandForm button[type="submit"]').isDisabled());
    assert(await page.locator("#memeCommandRevert").isDisabled());
    await page.locator('[data-meme-command="prefix"]').fill("/贴图");
    await page.locator("#memeCommandForm button[type=submit]").click(); await notice("指令设置已保存");
    assert.equal(mutations.at(-1).profile.prefix, "/贴图");
    await page.locator('[data-meme-command="prefix"]').fill("/草稿"); forceConflict = true;
    await page.locator("#memeCommandForm button[type=submit]").click(); await notice("revision_conflict");
    assert.equal(await page.locator('[data-meme-command="prefix"]').inputValue(), "/草稿");
    page.once("dialog", dialog => dialog.accept()); await tab("图片库");
    await page.locator("#memeImportToggle").click(); await page.locator("#memeImportCategory").selectOption("c_1");
    assert.equal(await page.locator('#memeCollection .memeImport').count(), 0, "import settings are not embedded in the collection");
    assert(await page.locator('dialog.memeImportDialog').isVisible());
    await page.locator("#memeImportFiles").setInputFiles([{ name: "good.png", mimeType: "image/png", buffer: png }, { name: "bad.png", mimeType: "image/png", buffer: Buffer.from("bad") }, { name: "unsubmitted.png", mimeType: "image/png", buffer: Buffer.concat([png, Buffer.from("unsubmitted bytes")]) }]);
    await page.locator('[data-import-file="1"] summary').click();
    await page.locator('[data-import-1-tag="t_0"]').check();
    await page.locator('[data-import-file="3"] summary').click();
    await page.locator('[data-import-3-tag="t_1"]').check();
    const importCount = requests.filter(row => row.url === "/api/memes/import").length;
    await page.locator("#memeImportSubmit").click(); await notice("invalid_image");
    assert.equal(requests.filter(row => row.url === "/api/memes/import").length - importCount, 2);
    assert(catalog.items.some(item => item.name === "good.png"));
    assert.equal(await page.locator(".memeImportFiles > li:not(.isConfirmed)").count(), 2);
    assert.equal(await page.locator(".memeImportFiles > li.isConfirmed").count(), 1);
    assert.match(await page.locator(".memeImportFiles").innerText(), /bad.png/);
    assert.deepEqual(catalog.items.find(item => item.name === "good.png").tag_ids, ["t_0"]);
    await page.locator('[data-import-remove="2"]').click();
    await page.locator("#memeImportSubmit").click(); await notice("已回读确认 1 张图片。");
    await page.waitForFunction(() => document.querySelectorAll('.memeImportFiles > li.isConfirmed').length === 2);
    assert.deepEqual(catalog.items.find(item => item.name === "unsubmitted.png").tag_ids, ["t_1"]);
    assert.equal(requests.filter(row => row.url === "/api/memes/import" && row.body.name === "good.png").length, 1, "confirmed imports are never replayed on retry");
    assert.equal(requests.filter(row => row.url === "/api/memes/import").every(row => row.body.category_id === "c_1"), true);
    await page.locator("#memeImportClear").click();
    await page.locator("#memeImportCancel").click();
    await page.locator('dialog.memeImportDialog').waitFor({ state: "detached" });
    await page.locator('[data-meme-focus="m_2"]').click();
    await page.waitForFunction(() => [...document.querySelectorAll("#memeGrid img")].every(image => image.complete && image.naturalWidth > 0));
    for (const [name, viewport] of [["desktop", { width: 1440, height: 1000 }], ["mobile", { width: 390, height: 844 }]]) {
      await page.setViewportSize(viewport);
      await page.screenshot({ path: path.join(output, name + ".png"), fullPage: true });
      assert(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth), `${name} must not have document-wide overflow`);
      const overlap = await page.evaluate(() => [...document.querySelectorAll(".memePage button,.memePage input,.memePage select")].filter(node => node.getClientRects().length).filter(node => {
        const rect = node.getBoundingClientRect();
        const scroller = node.closest("#memeFolders");
        if (scroller && getComputedStyle(scroller).overflowX === "auto") {
          const clip = scroller.getBoundingClientRect();
          return rect.width < 12 || clip.left < -1 || clip.right > innerWidth + 1;
        }
        return rect.width < 12 || rect.right > innerWidth + 1 || rect.left < -1;
      }).map(node => ({ id: node.id, class: node.className, text: node.textContent, width: node.getBoundingClientRect().width })));
      assert.deepEqual(overlap, [], `${name} controls must remain within the viewport`);
    }
    assert(requests.filter(row => row.url.startsWith("/api/memes/image")).every(row => row.token === "fixture-token" && !row.url.includes("access_token")));
    await page.goto("http://meme-ui.test/onebot?v3=external-framework#access_token=fixture-token");
    await page.locator("#frameworkMemeEnabled").waitFor(); assert(await page.locator("#frameworkMemeEnabled").isChecked());
    await page.locator("#frameworkMemeEnabled").uncheck(); await page.locator("#frameworkSave").click();
    await page.waitForFunction(() => document.querySelector("#externalFrameworkState")?.textContent === "已保存");
    assert.equal(framework.meme_enabled, false);
    await page.goto("http://meme-ui.test/napcat?v3=qq-reply#access_token=fixture-token");
    await page.locator("#qqMemeEnabled").waitFor(); assert(await page.locator("#qqMemeEnabled").isChecked());
    await page.locator("#qqMemeEnabled").uncheck(); await page.locator("#saveQQReply").click();
    await page.waitForFunction(() => document.querySelector("#qqReplyState")?.textContent.includes("消息回复规则已保存并回读"));
    assert.equal(napcat.settings.reply.meme_enabled, false); assert.equal(await page.locator("#qqMemeEnabled").isChecked(), false);
    // Taxonomy mutations can rerender the page without losing modal file drafts.
    catalog = { revision: 1, categories: [], tags: [], items: [], command_profile: { ...profile } };
    await page.goto("http://meme-ui.test/hub?v3=persona-memes#access_token=fixture-token");
    await page.locator("#memeImportToggle").click();
    await page.locator("#memeImportFiles").setInputFiles([{ name: "same.png", mimeType: "image/png", buffer: png }, { name: "same.png", mimeType: "image/png", buffer: Buffer.concat([png, Buffer.from("different bytes")]) }]);
    assert(await page.locator("#memeImportSubmit").isDisabled());
    await page.locator("#memeImportCategoryCreate").click();
    await writeImportTaxonomy("新分类", "分类已创建并回读确认");
    assert.equal(await page.locator("#memeImportCategory").inputValue(), catalog.categories[0].id);
    assert.equal(await page.locator(".memeImportFiles > li").count(), 2);
    await page.locator("#memeImportCategoryEdit").click();
    await writeImportTaxonomy("改名后的分类", "分类已修改并回读确认");
    assert.equal(catalog.categories[0].name, "改名后的分类");
    await page.locator('[data-import-file="1"] summary').click();
    await page.locator('[data-import-file="1"] [data-tag-create]').click();
    await page.locator("#memeImportTaxonomyName").fill("新标签"); forceConflict = true;
    await importTaxonomyDialog().locator('button[type="submit"]').click(); await notice("revision_conflict");
    assert.equal(await page.locator("#memeImportTaxonomyName").inputValue(), "新标签");
    assert.equal(await page.locator(".memeImportFiles > li").count(), 2);
    await importTaxonomyDialog().locator('button[type="submit"]').click(); await notice("标签已创建并回读确认");
    await importTaxonomyDialog().waitFor({ state: "detached" });
    assert(await page.locator(`[data-import-1-tag="${catalog.tags[0].id}"]`).isChecked());
    assert.equal(await page.locator(`[data-import-2-tag="${catalog.tags[0].id}"]`).isChecked(), false);
    await page.locator('[data-import-file="1"] summary').click();
    await page.locator('[data-import-file="1"] [data-tag-edit]').click();
    await writeImportTaxonomy("改名后的标签", "标签已修改并回读确认");
    assert.match(await page.locator('[data-import-file="1"] .memeTagSelected').innerText(), /改名后的标签/);
    await page.locator('[data-import-file="2"] summary').click();
    const tagSearch = page.locator('[data-import-file="2"] input[type="search"]');
    await tagSearch.fill("不存在的标签");
    assert(await page.locator('[data-import-file="2"] .memeTagNoMatch').isVisible());
    await tagSearch.fill("改名");
    assert(await page.locator('[data-import-file="2"] .memeTagOption').isVisible());
    await page.waitForFunction(() => [...document.querySelectorAll('[data-import-preview]')].every(image => image.src && image.complete));
    const previewUrls = await page.locator('[data-import-preview]').evaluateAll(images => images.map(image => image.src));
    assert.equal(previewUrls.length, 2);
    assert(previewUrls.every(url => url.startsWith("blob:")));
    await page.locator("#memeImportCancel").click();
    await page.locator('dialog.memeImportDialog').waitFor({ state: "detached" });
    assert(await page.evaluate(urls => urls.every(url => window.revokedObjectUrls.includes(url)), previewUrls), "closing revokes preview object URLs");
    await page.locator("#memeImportToggle").click();
    assert.equal(await page.locator(".memeImportFiles > li").count(), 2, "closing preserves file and per-file label drafts");
    await page.keyboard.press("Escape");
    await page.locator('dialog.memeImportDialog').waitFor({ state: "detached" });
    assert.equal(await page.evaluate(() => document.activeElement.id), "memeImportToggle");
    await page.locator("#memeImportToggle").click();
    for (const [name, viewport] of [["desktop", { width: 1440, height: 1000 }], ["mobile", { width: 390, height: 844 }]]) {
      await page.setViewportSize(viewport);
      await page.screenshot({ path: path.join(output, `import-${name}.png`), fullPage: true });
      assert(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth));
      assert(await page.locator('dialog.memeImportDialog').evaluate(node => node.scrollWidth <= node.clientWidth));
    }
    failImportReadback = true;
    const freshImports = requests.filter(row => row.url === "/api/memes/import").length;
    let releaseImport, started;
    const importStarted = new Promise(resolve => { started = resolve; });
    holdNextImport = () => { started(); return new Promise(resolve => { releaseImport = resolve; }); };
    await page.locator("#memeImportSubmit").click(); await importStarted;
    try {
      assert(await page.locator("#memeImportCancel").isDisabled());
      await page.keyboard.press("Escape");
      assert(await page.locator('dialog.memeImportDialog').isVisible(), "busy import cannot be closed mid-write");
    } finally { releaseImport(); }
    await notice("fixture_readback_failed");
    assert.equal(requests.filter(row => row.url === "/api/memes/import").length - freshImports, 2);
    await page.locator("#memeImportSubmit").click();
    await page.waitForFunction(() => document.querySelectorAll('.memeImportFiles > li.isConfirmed').length === 2);
    assert.equal(requests.filter(row => row.url === "/api/memes/import").length - freshImports, 2, "readback retries do not replay successful writes");
    const sameName = catalog.items.filter(item => item.name === "same.png");
    assert.equal(sameName.length, 2);
    assert.deepEqual(sameName.map(item => item.tag_ids).sort((a, b) => a.length - b.length), [[], [catalog.tags[0].id]]);
    assert(sameName.every(item => item.category_id === catalog.categories[0].id));
    await page.screenshot({ path: path.join(output, "fresh-import.png"), fullPage: true });
    assert.deepEqual(errors, []);
    await fs.writeFile(path.join(output, "mock-browser-evidence.json"), JSON.stringify({ source: "production native bundle with synthetic HTTP service; not a live Host or QQ", viewports: [1440, 390], mutationCount: mutations.length, imageRequests: requests.filter(row => row.url.startsWith("/api/memes/image")).length, pageErrors: errors }, null, 2));
  } catch (error) {
    if (observedPage && !observedPage.isClosed()) {
      await observedPage.screenshot({path:path.join(output,"failure.png"),fullPage:true}).catch(() => {});
      await fs.writeFile(path.join(output,"failure-body.txt"),await observedPage.locator("body").innerText()).catch(() => {});
    }
    throw error;
  } finally { await browser.close(); }
});
