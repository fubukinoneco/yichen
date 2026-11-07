import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import { mkdir, mkdtemp, readFile, readdir, writeFile } from "node:fs/promises";
import { createRequire } from "node:module";
import { dirname, resolve } from "node:path";
import test from "node:test";
import vm from "node:vm";
import { build, context as createBuildContext } from "esbuild";
import ts from "typescript";
import {
  createCanvasEditorWorkerAssetsPlugin,
  assertCanvasEditorWorkerSourceMap,
  emitCanvasEditorWorkerAssets,
  inspectCanvasEditorWorkerSource,
} from "../../tools/frontend/canvas-editor-worker-assets.mjs";

const root = resolve(import.meta.dirname, "../..");
const evidenceRoot = resolve(root, ".validation/canvas-editor-worker-assets-20261027-a01");
await mkdir(evidenceRoot, { recursive: true });
const dependencyRequire = createRequire(resolve(root, "apps/yichen-desktop-ui/package.json"));
const sourcePath = dependencyRequire.resolve("@hufe921/canvas-editor/dist/canvas-editor.js");
const source = await readFile(sourcePath, "utf8");
const digest = (value) => createHash("sha256").update(value).digest("hex");
const inspect = (text = source, options = {}) => inspectCanvasEditorWorkerSource({
  sourcePath, source: text, packageVersion: "1.0.5", ...options,
});
const plan = await inspect();
const tree = ts.createSourceFile(sourcePath, source, ts.ScriptTarget.Latest, true, ts.ScriptKind.JS);

function binding(name) {
  for (const statement of tree.statements) {
    if (!ts.isVariableStatement(statement)) continue;
    for (const declaration of statement.declarationList.declarations) {
      if (ts.isIdentifier(declaration.name) && declaration.name.text === name) return declaration;
    }
  }
  throw new Error(`Missing fixture binding ${name}`);
}

function replace(node, replacement) {
  return source.slice(0, node.getStart(tree)) + replacement + source.slice(node.end);
}

function runPayload(code, data) {
  const replies = [];
  const context = vm.createContext({ structuredClone, postMessage: (reply) => replies.push(structuredClone(reply)) });
  new vm.Script(code).runInContext(context, { timeout: 1000 });
  context.input = structuredClone(data);
  new vm.Script("onmessage({ data: input })").runInContext(context, { timeout: 1000 });
  assert.equal(replies.length, 1);
  return replies[0];
}

test("extracts exactly four pinned literal payloads and changes only their four construction groups", () => {
  assert.equal(plan.version, "1.0.5");
  assert.equal(plan.assets.length, 4);
  assert.equal(plan.edits.length, 4);
  assert.deepEqual(plan.assets.map((asset) => asset.name), ["wordCount", "catalog", "group", "value"]);
  assert.deepEqual(plan.assets.map((asset) => asset.bytes), [1418, 1403, 372, 7321]);
  const payloadNames = ["ba", "Ca", "Ea", "ka"];
  for (const [index, asset] of plan.assets.entries()) {
    assert.equal(asset.content, binding(payloadNames[index]).initializer.text);
    assert.equal(Buffer.byteLength(asset.content), asset.bytes);
    assert.equal(digest(asset.content), asset.sha256);
    assert.ok(!asset.content.startsWith("(self.URL || self.webkitURL).revokeObjectURL"));
    assert.equal(asset.path, `assets/canvas-editor-1.0.5/${asset.name}.js`);
  }
  let originalCursor = 0, transformedCursor = 0;
  for (const edit of plan.edits) {
    const unchanged = source.slice(originalCursor, edit.start);
    assert.equal(plan.contents.slice(transformedCursor, transformedCursor + unchanged.length), unchanged);
    transformedCursor += unchanged.length;
    assert.equal(plan.contents.slice(transformedCursor, transformedCursor + edit.replacement.length), edit.replacement);
    transformedCursor += edit.replacement.length;
    assert.equal(source.slice(edit.start, edit.end).split("\n").length, edit.replacement.split("\n").length);
    originalCursor = edit.end;
  }
  assert.equal(plan.contents.slice(transformedCursor), source.slice(originalCursor));
  assert.ok(plan.contents.includes("this.wordCountWorker = new Sa(), this.catalogWorker = new Ta(), this.groupWorker = new Oa(), this.valueWorker = new ja()"));
});

test("the transformed factories retain classic Worker return values and optional names with fixed self-relative URLs", () => {
  const transformed = ts.createSourceFile(sourcePath, plan.contents, ts.ScriptTarget.Latest, true, ts.ScriptKind.JS);
  assert.equal(transformed.parseDiagnostics.length, 0);
  const factories = ["Sa", "Ta", "Oa", "ja"].map((name) => {
    const node = transformed.statements.find((item) => ts.isFunctionDeclaration(item) && item.name?.text === name);
    assert.ok(node);
    return node.getText(transformed);
  });
  const constructed = [];
  class Worker {
    constructor(url, options) { this.url = String(url); this.options = options; constructed.push(this); }
  }
  const context = vm.createContext({ Worker, URL, document: { baseURI: "https://local.example/app/" } });
  new vm.Script(factories.join("\n")).runInContext(context);
  for (const [index, name] of ["Sa", "Ta", "Oa", "ja"].entries()) {
    context.factoryName = name;
    const value = new vm.Script("new globalThis[factoryName]({ name: 'kept-name' })").runInContext(context);
    assert.equal(value, constructed[index]);
    assert.equal(value.url, `https://local.example/app/${plan.assets[index].path}`);
    assert.equal(value.options.name, "kept-name");
    assert.equal(Object.hasOwn(value.options, "type"), false);
  }
});

test("all four unchanged kernels retain real count, outline, group and async-value behavior", () => {
  const worker = (name) => plan.assets.find((asset) => asset.name === name).content;
  const count = runPayload(worker("wordCount"), [
    { value: "Hello " }, { value: "世界" },
    { type: "table", trList: [{ tdList: [{ value: [{ value: "Table" }] }] }] },
    { value: "deleted", trace: [{ type: "deleted" }] },
  ]);
  assert.equal(count, 4);
  const catalog = runPayload(worker("catalog"), {
    elementList: [{ value: "Top", titleId: "top", level: "first" }, { value: "Child", titleId: "child", level: "second" }],
    positionList: [{ pageNo: 1 }, { pageNo: 2 }],
  });
  assert.deepEqual(catalog, [{ id: "top", name: "Top", level: "first", pageNo: 1,
    subCatalog: [{ id: "child", name: "Child", level: "second", pageNo: 2, subCatalog: [] }] }]);
  const groups = runPayload(worker("group"), [
    { value: "A", groupIds: ["first", "first"] },
    { type: "table", trList: [{ tdList: [{ value: [{ value: "B", groupIds: ["nested", "nested"] }] }] }] },
  ]);
  assert.deepEqual(groups, ["first", "nested"]);
  const data = { header: [{ value: "Header" }], main: [{ value: "\u200b" }, { value: "Body", bold: true, extraField: "preserved" }], footer: [{ value: "Footer" }] };
  const original = structuredClone(data);
  const value = runPayload(worker("value"), { options: { extraPickAttrs: ["extraField"] }, data });
  assert.deepEqual(value, { header: [{ value: "Header" }], main: [{ value: "Body", bold: true, extraField: "preserved" }], footer: [{ value: "Footer" }] });
  assert.deepEqual(data, original);
});

test("version, source origin, missing/duplicate/nonliteral payloads, wrappers, extra Worker and source drift fail closed", async () => {
  await assert.rejects(inspect(source, { packageVersion: "1.0.6" }), /version mismatch/u);
  await assert.rejects(inspect(source, { sourcePath: "relative/canvas-editor.js" }), /absolute.*source/u);
  await assert.rejects(inspect(source, { sourcePath: resolve(evidenceRoot, "foreign/canvas-editor.js") }), /absolute.*source/u);
  const payload = binding("ba").initializer;
  for (const [name, changed, reason] of [
    ["nonliteral", replace(payload, "['not-a-literal']"), /non-string payload/u],
    ["duplicate", `${source}\nvar ba = 'duplicate';`, /duplicate payload/u],
    ["missing", source.replace("function Sa(e)", "function RenamedSa(e)"), /missing.*factory/u],
    ["payload", replace(payload, JSON.stringify(`${payload.text}/* drift */`)), /payload drift/u],
    ["blob", source.replace("new Blob([\"(self.URL || self.webkitURL).revokeObjectURL(self.location.href);\", ba]", "new Blob([\"other-prefix\", ba]"), /blob payload binding/u],
    ["factory", source.replace("let n = new Worker(t, { name: e?.name });", "let n = new Worker(t, { name: 'changed' });"), /factory wrapper drift/u],
    ["extra", `${source}\nnew Worker('./unregistered.js');`, /exactly four paired/u],
    ["other source", `${source}\nvoid 'unreviewed change';`, /source bytes drifted/u],
  ]) {
    await assert.rejects(inspect(changed), reason, name);
  }
});

test("emit writes only four exact local files, is idempotent and rejects conflicting output", async () => {
  const outputRoot = await mkdtemp(resolve(evidenceRoot, "emit-"));
  const manifest = await emitCanvasEditorWorkerAssets({ outputRoot });
  assert.deepEqual(manifest.sourceMaps, []);
  const assetsRoot = resolve(outputRoot, "assets/canvas-editor-1.0.5");
  assert.deepEqual((await readdir(assetsRoot)).sort(), ["catalog.js", "group.js", "value.js", "wordCount.js"]);
  for (const asset of manifest.assets) assert.equal(await readFile(resolve(outputRoot, asset.path), "utf8"), plan.assets.find((item) => item.name === asset.name).content);
  assert.deepEqual(await emitCanvasEditorWorkerAssets({ outputRoot }), manifest);
  await writeFile(resolve(assetsRoot, "group.js"), "conflict");
  await assert.rejects(emitCanvasEditorWorkerAssets({ outputRoot }), /existing worker asset does not match/u);
  assert.equal(await readFile(resolve(assetsRoot, "group.js"), "utf8"), "conflict");
  await assert.rejects(emitCanvasEditorWorkerAssets({ outputRoot: "relative-output" }), /outputRoot must be absolute/u);
  const invalidRoot = await mkdtemp(resolve(evidenceRoot, "invalid-directory-"));
  await writeFile(resolve(invalidRoot, "assets"), "not a directory");
  await assert.rejects(emitCanvasEditorWorkerAssets({ outputRoot: invalidRoot }), /not a regular directory/u);
});

test("optional maps are exact-name, bounded embedded same-package sources, never external dependencies", () => {
  const packageRoot = dirname(dirname(sourcePath));
  const name = "wordCount-BWZRHbSB.js.map";
  const map = { version: 3, file: "wordCount-BWZRHbSB.js", names: [], sources: ["../src/editor/core/worker/works/wordCount.ts"], sourcesContent: ["self.onmessage = () => {};"], mappings: "AAAA" };
  const check = (value, overrides = {}) => assertCanvasEditorWorkerSourceMap({ name, source: JSON.stringify(value), packageRoot, ...overrides });
  check(map);
  assert.throws(() => check(map, { name: "unregistered.map" }), /unregistered/u);
  assert.throws(() => check({ ...map, sourceRoot: "https://external.invalid/" }), /no external source root/u);
  for (const path of ["https://external.invalid/x.ts", "../../../outside.ts", "/outside.ts", "..\\outside.ts", "%2e%2e/outside.ts", "../src/x.ts?url=outside"]) {
    assert.throws(() => check({ ...map, sources: [path] }), /escapes its package/u);
  }
  assert.throws(() => check({ ...map, sourcesContent: undefined }), /embedded sources/u);
  assert.throws(() => check({ ...map, sections: [{ url: "external.map" }] }), /embedded sources/u);
});

test("plugin resolves both real SDK entry forms and emits assets only after a successful writing build", async () => {
  const outputRoot = await mkdtemp(resolve(evidenceRoot, "plugin-"));
  const result = await build({
    absWorkingDir: root,
    stdin: { contents: 'export { default } from "@hufe921/canvas-editor/dist/canvas-editor.js"; export { getElementListByHTML } from "@hufe921/canvas-editor";', resolveDir: root, loader: "js" },
    outfile: resolve(outputRoot, "assets/test.js"), bundle: true, format: "esm", platform: "browser", sourcemap: true,
    metafile: true, logLevel: "silent", plugins: [createCanvasEditorWorkerAssetsPlugin({ outputRoot })],
  });
  const sdkInputs = Object.keys(result.metafile.inputs).filter((path) => path.replaceAll("\\", "/").includes("@hufe921/canvas-editor/dist/"));
  assert.equal(sdkInputs.length, 1);
  assert.ok(sdkInputs[0].endsWith("canvas-editor.js"));
  for (const asset of plan.assets) assert.equal(await readFile(resolve(outputRoot, asset.path), "utf8"), asset.content);
  const bundled = await readFile(resolve(outputRoot, "assets/test.js"), "utf8");
  assert.equal((bundled.match(/new Worker\(/gu) ?? []).length, 4);
  assert.doesNotMatch(bundled, /data:text\/javascript;charset=utf-8,/u);
  const noWrite = await mkdtemp(resolve(evidenceRoot, "no-write-"));
  await build({ stdin: { contents: 'export { default } from "@hufe921/canvas-editor";', resolveDir: root },
    bundle: true, write: false, format: "esm", platform: "browser", logLevel: "silent",
    plugins: [createCanvasEditorWorkerAssetsPlugin({ outputRoot: noWrite })] });
  assert.deepEqual(await readdir(noWrite), []);
  assert.equal(await readFile(sourcePath, "utf8"), source);
  await writeFile(resolve(outputRoot, "asset-manifest.json"), JSON.stringify({ ...plan, contents: undefined, edits: undefined, assets: plan.assets.map(({ content: _content, ...asset }) => asset) }, null, 2));
});

test("plugin refuses UMD, unknown subpaths and byte-identical alternate dependency sources", async () => {
  const outputRoot = await mkdtemp(resolve(evidenceRoot, "rejected-"));
  const options = { bundle: true, write: false, format: "esm", platform: "browser", logLevel: "silent",
    plugins: [createCanvasEditorWorkerAssetsPlugin({ outputRoot })] };
  for (const path of ["@hufe921/canvas-editor/dist/canvas-editor.umd.cjs", "@hufe921/canvas-editor/dist/unknown.js"]) {
    await assert.rejects(build({ ...options, stdin: { contents: `import ${JSON.stringify(path)};`, resolveDir: root } }), /unregistered SDK entry/u);
  }
  const alternate = await mkdtemp(resolve(evidenceRoot, "alternate-"));
  const packageRoot = resolve(alternate, "node_modules/@hufe921/canvas-editor");
  await mkdir(resolve(packageRoot, "dist"), { recursive: true });
  await writeFile(resolve(packageRoot, "package.json"), JSON.stringify({ name: "@hufe921/canvas-editor", version: "1.0.5", type: "module", module: "./dist/canvas-editor.js" }));
  await writeFile(resolve(packageRoot, "dist/canvas-editor.js"), source);
  await assert.rejects(build({ ...options, stdin: { contents: 'import "@hufe921/canvas-editor";', resolveDir: alternate } }), /another dependency source/u);
  await assert.rejects(build({ ...options, entryPoints: [resolve(packageRoot, "dist/canvas-editor.js")] }), /resolved absolute.*source/u);
});

test("failed builds emit no successful assets and a rebuild does not reuse stale prepared state", async () => {
  const outputRoot = await mkdtemp(resolve(evidenceRoot, "rebuild-"));
  const inputRoot = await mkdtemp(resolve(evidenceRoot, "rebuild-input-"));
  const entry = resolve(inputRoot, "entry.js");
  const valid = 'export { default } from "@hufe921/canvas-editor";';
  await writeFile(entry, `${valid}\nimport './missing.js';`);
  const builder = await createBuildContext({ entryPoints: [entry], bundle: true, format: "esm", platform: "browser",
    outfile: resolve(outputRoot, "assets/rebuild.js"), logLevel: "silent",
    plugins: [createCanvasEditorWorkerAssetsPlugin({ outputRoot })] });
  try {
    await assert.rejects(builder.rebuild(), /Could not resolve/u);
    assert.deepEqual(await readdir(outputRoot), []);
    await writeFile(entry, valid);
    await builder.rebuild();
    const saved = await readFile(resolve(outputRoot, "assets/canvas-editor-1.0.5/value.js"), "utf8");
    assert.equal(saved, plan.assets.find((asset) => asset.name === "value").content);
    await writeFile(entry, `${valid}\nimport './still-missing.js';`);
    await assert.rejects(builder.rebuild(), /Could not resolve/u);
    assert.equal(await readFile(resolve(outputRoot, "assets/canvas-editor-1.0.5/value.js"), "utf8"), saved);
    await writeFile(entry, valid);
    await builder.rebuild();
    for (const asset of plan.assets) assert.equal(await readFile(resolve(outputRoot, asset.path), "utf8"), asset.content);
  } finally { await builder.dispose(); }
});
