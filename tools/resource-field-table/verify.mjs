import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import { existsSync } from "node:fs";
import { mkdir, writeFile, readFile, realpath } from "node:fs/promises";
import { createRequire } from "node:module";
import { homedir } from "node:os";
import { join, resolve } from "node:path";

const [name] = process.argv.slice(2);
assert.match(name ?? "", /^resource-fields-[0-9a-f]{32}$/);
const repo = resolve(import.meta.dirname, "../..");
const slot = join(repo, ".work", name);
assert.equal((await realpath(slot)).toLowerCase(), slot.toLowerCase());
const marker = JSON.parse(await readFile(join(slot, ".disposable-slot.json"), "utf8"));
assert.deepEqual([marker.slot, marker.owner], [name, "resource-field-table"]);
const scratch = join(slot, "browser-check");
await mkdir(scratch);
for (const key of ["TEMP", "TMP", "TMPDIR"]) process.env[key] = scratch;
const require = createRequire(import.meta.url);
const bundled = join(homedir(), ".cache/codex-runtimes/codex-primary-runtime/dependencies/node/node_modules/playwright");
const { chromium } = require(process.env.YICHEN_PLAYWRIGHT_PACKAGE ?? (existsSync(bundled) ? bundled : "playwright"));
const executablePath = process.env.YICHEN_CHROMIUM_PATH ?? [
  "C:/Program Files (x86)/Microsoft/Edge/Application/msedge.exe", "C:/Program Files/Google/Chrome/Application/chrome.exe",
].find(existsSync);
assert.ok(executablePath && existsSync(executablePath), "Prepared Chromium executable required");
const source = await readFile(new URL("../../crates/yichen-resource/content/字段表.json", import.meta.url), "utf8");
const document = JSON.parse(source.replace(/^\uFEFF/, ""));
document.unknownForTest = { note: "保留" };
const initial = JSON.stringify(document);
const workingCopy = join(scratch, "字段表-工作副本.json");
await writeFile(workingCopy, initial);

const home = join(scratch, "home");
const local = join(home, "AppData", "Local");
const roaming = join(home, "AppData", "Roaming");
await mkdir(local, { recursive: true });
await mkdir(roaming, { recursive: true });
const env = Object.fromEntries(Object.entries(process.env).filter(([key]) =>
  ["SYSTEMROOT", "WINDIR", "COMSPEC", "SYSTEMDRIVE", "NUMBER_OF_PROCESSORS", "PROCESSOR_ARCHITECTURE",
    "PROGRAMFILES", "PROGRAMFILES(X86)", "PROGRAMW6432", "PROGRAMDATA", "OS"].includes(key.toUpperCase())));
Object.assign(env, { HOME: home, USERPROFILE: home, LOCALAPPDATA: local, APPDATA: roaming, TEMP: scratch, TMP: scratch });
if (process.platform === "win32") {
  const python = process.env.YICHEN_TEST_PYTHON ?? join(repo, "var/build-tools/llm-workbench-sidecar/venv/Scripts/python.exe");
  execFileSync(python, ["-I", "-B", join(import.meta.dirname, "browser-home.py"), home],
    { cwd: scratch, env, stdio: ["ignore", "ignore", "inherit"], windowsHide: true });
}
const context = await chromium.launchPersistentContext(join(scratch, "profile"), {
  executablePath, env, headless: true, chromiumSandbox: true, serviceWorkers: "block", timeout: 15000,
  viewport: { width: 1280, height: 820 },
  args: ["--disable-background-networking", "--disable-component-update", "--disable-sync", "--no-first-run",
    "--no-proxy-server", "--host-resolver-rules=MAP * ~NOTFOUND"],
});
const failedRequests = [];
await context.route(/^https?:/, (route) => {
  failedRequests.push(route.request().url());
  return route.abort();
});
const url = new URL("./index.html", import.meta.url).href;
const errors = [];
const desktop = context.pages()[0];
desktop.on("pageerror", (error) => errors.push(error.message));
const changeTerm = async (page, term, text, more) => {
  await page.getByRole("button", { name: "词条", exact: true }).click();
  await page.getByRole("searchbox").fill(term);
  await page.getByRole("button", { name: `编辑 ${term}`, exact: true }).click();
  await page.getByRole("textbox", { name: "含义" }).fill(text);
  if (more) {
    await page.getByRole("textbox", { name: /^别名/ }).fill(more.aliases.join("\n"));
    await page.getByRole("textbox", { name: /^检索站 ID/ }).fill(more.sites.join("\n"));
  }
  await page.getByRole("button", { name: "应用改动" }).click();
};

try {
  // File input and browser download are real. Only the native writable chooser below is replaced.
  await desktop.addInitScript(() => { window.showOpenFilePicker = undefined; });
  await desktop.goto(url);
  const chooserPromise = desktop.waitForEvent("filechooser");
  await desktop.getByRole("button", { name: "打开 JSON" }).click();
  await (await chooserPromise).setFiles(workingCopy);
  const originalTerm = document.terms.find(({ label }) => label === "Galgame");
  const extraSite = document.sites.find(({ id }) => !originalTerm.sites.includes(id)).id;
  const more = { aliases: [...originalTerm.aliases, "工作副本别名"], sites: [...originalTerm.sites, extraSite] };
  await changeTerm(desktop, "Galgame", "工作副本测试：通过表格编辑定义。", more);
  assert.ok(await desktop.getByRole("button", { name: "保存原文件" }).isDisabled());
  const downloadPromise = desktop.waitForEvent("download");
  await desktop.getByRole("button", { name: "下载副本" }).click();
  const download = await downloadPromise;
  const downloadPath = join(scratch, download.suggestedFilename());
  await download.saveAs(downloadPath);
  const exported = JSON.parse(await readFile(downloadPath, "utf8"));
  const exportedTerm = exported.terms.find(({ label }) => label === "Galgame");
  assert.equal(exportedTerm.meaning, "工作副本测试：通过表格编辑定义。");
  assert.deepEqual(exportedTerm.aliases, more.aliases);
  assert.deepEqual(exportedTerm.sites, more.sites);
  assert.deepEqual(exported.unknownForTest, document.unknownForTest);
  assert.equal(await readFile(workingCopy, "utf8"), initial);
  assert.match(await desktop.locator("#state").textContent(), /未保存.*下载副本/);
  await desktop.screenshot({ path: join(scratch, "desktop.png") });

  const mobile = await context.newPage();
  mobile.on("pageerror", (error) => errors.push(error.message));
  await mobile.setViewportSize({ width: 390, height: 820 });
  await mobile.exposeFunction("readFixture", () => readFile(workingCopy, "utf8"));
  await mobile.exposeFunction("commitFixture", (text) => writeFile(workingCopy, text));
  await mobile.addInitScript(() => {
    window.showOpenFilePicker = async () => [{
      getFile: async () => new File([await window.readFixture()], "字段表-工作副本.json"),
      requestPermission: async () => "granted",
      createWritable: async () => {
        let staged;
        return { write: async (value) => { staged = value; }, close: async () => window.commitFixture(staged) };
      },
    }];
  });
  await mobile.goto(url);
  await mobile.getByRole("button", { name: "打开 JSON" }).click();
  await mobile.getByRole("button", { name: "填写流程", exact: true }).click();
  await mobile.getByRole("textbox", { name: "返回说明" }).fill("工作副本测试：修改返回说明。");
  await changeTerm(mobile, "Galgame", "工作副本测试：原文件提交路径。");
  await mobile.getByRole("button", { name: "保存原文件" }).click();
  await mobile.getByRole("status").filter({ hasText: "已写入原文件" }).waitFor();
  const saved = JSON.parse(await readFile(workingCopy, "utf8"));
  assert.deepEqual(saved.unknownForTest, document.unknownForTest);
  assert.equal(saved.delivery, "工作副本测试：修改返回说明。");
  assert.equal(saved.terms.find(({ label }) => label === "Galgame").meaning, "工作副本测试：原文件提交路径。");
  await mobile.getByRole("button", { name: "编辑 Galgame", exact: true }).click();
  assert.equal(await mobile.getByRole("textbox", { name: "含义" }).inputValue(), "工作副本测试：原文件提交路径。");
  assert.equal(await mobile.evaluate(() => document.documentElement.scrollWidth <= innerWidth), true);
  await mobile.screenshot({ path: join(scratch, "mobile.png") });
  assert.deepEqual(failedRequests, []);
  assert.deepEqual(errors, []);
  console.log(`LOCAL FIELD TABLE PASS: real file input and download; same-file write flow via test handle; screenshots in ${scratch}`);
} finally {
  await context.close();
}
