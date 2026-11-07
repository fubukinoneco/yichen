import assert from "node:assert/strict";
import { mkdir, mkdtemp, readFile, realpath, rm, writeFile } from "node:fs/promises";
import { dirname, resolve } from "node:path";
import test from "node:test";
import { pathToFileURL } from "node:url";
import { build } from "esbuild";

import {
  assertComponentRealmInputs,
  authorAssetMetadata,
  buildComponentAuthorAssets,
  componentRealmDiagnosticsAlias,
  componentRealmToolAliases,
} from "./build-component-author-assets.mjs";
import { repositoryRoot } from "./generate-component-renderers.mjs";
import { load as loadEmittedTestAsset } from "./css-inline-test-loader.mjs";

const descriptor = {
  componentId: "yichen.realm_fixture",
  rendererId: "renderer.realm_fixture",
};

test("emitted PNG test assets retain the repository boundary", async () => {
  const outside = pathToFileURL(resolve(repositoryRoot, "../outside.png"));
  await assert.rejects(
    loadEmittedTestAsset(`yichen-png-data:${encodeURIComponent(outside.href)}`, {}, () => {
      throw new Error("unexpected loader fallback");
    }),
    /escaped its repository/u,
  );
});

function manifest() {
  return {
    manifest_version: 2,
    component_id: descriptor.componentId,
    component_version: "0.1.0",
    display_name: "Realm fixture",
    content: {
      style_scope: ".realm-fixture",
      render_targets: [{ render_target_id: "target.main", kind: "host_builtin", renderer_id: descriptor.rendererId }],
      surfaces: [{
        surface_id: "yichen.realm_fixture.surface.main", host_kinds: ["window", "full_page"],
        render_target_id: "target.main", tool_feature_slices: [],
      }],
      tool_requirements: [],
    },
    viewport_styles: { profiles: [{
      style_profile_id: "yichen.realm_fixture.style.main",
      target_surface_id: "yichen.realm_fixture.surface.main", host_kinds: ["window", "full_page"],
    }] },
  };
}

test("local author asset identities match compiled surface views and bounded native paths", () => {
  const result = authorAssetMetadata(descriptor, manifest());
  assert.deepEqual(result.view_ids, [
    "yichen.realm_fixture.view.main.full_page", "yichen.realm_fixture.view.main.window",
  ]);
  assert.deepEqual(result.viewport_style_ids, ["yichen.realm_fixture.style.main"]);
  assert.equal(result.component_version, "0.1.0");
  assert.match(result.script_path, /^component-author\/[A-Za-z0-9_-]{1,96}\.js$/u);
  assert.match(result.style_path, /^component-author\/[A-Za-z0-9_-]{1,96}\.css$/u);
  assert.deepEqual(authorAssetMetadata(descriptor, manifest()), result);
  const otherVersion = manifest();
  otherVersion.component_version = "0.2.0";
  assert.notEqual(authorAssetMetadata(descriptor, otherVersion).script_path, result.script_path);
});

test("local author asset metadata rejects foreign namespaces and unsupported host style pairs", () => {
  for (const change of [
    (value) => { value.component_id = "yichen.foreign"; },
    (value) => { value.component_version = "*"; },
    (value) => { value.content.surfaces[0].surface_id = "yichen.foreign.surface.main"; },
    (value) => { value.content.surfaces[0].host_kinds = ["arbitrary"]; },
    (value) => { value.viewport_styles.profiles[0].style_profile_id = "yichen.foreign.style.main"; },
    (value) => { value.viewport_styles.profiles[0].host_kinds = ["summary"]; },
  ]) {
    const value = manifest();
    change(value);
    assert.throws(() => authorAssetMetadata(descriptor, value), /component author assets/u);
  }
});

test("raw author asset graph rejects main native IPC even when unreachable at runtime", () => {
  assertComponentRealmInputs({ inputs: {
    "apps/yichen-desktop-ui/src/components/component-author-runtime-core.ts": {},
    "apps/yichen-desktop-ui/src/components/component-instance-resource-owner.ts": {},
    "apps/yichen-remote-client/frontend/src/component-author-diagnostics.ts": {},
  } });
  for (const input of [
    "node_modules/@tauri-apps/api/core.js",
    "apps/yichen-desktop-ui/src/platform/ipc.ts",
    "apps/yichen-desktop-ui/src/components/component-author-runtime.ts",
    "apps/yichen-desktop-ui/src/diagnostics/yichen-diagnostics.ts",
    "apps/yichen-remote-client/frontend/src/native.ts",
  ]) {
    assert.throws(() => assertComponentRealmInputs({ inputs: { [input]: {} } }), /main-realm dependency/u);
  }
});

test("raw author diagnostics alias resolves only the exact original SDK module", () => {
  let resolveModule;
  const replacement = resolve(repositoryRoot, ".tmp/realm-diagnostic-shim.ts");
  componentRealmDiagnosticsAlias(replacement).setup({ onResolve(_options, handler) { resolveModule = handler; } });
  assert.deepEqual(resolveModule({
    resolveDir: resolve(repositoryRoot, "apps/yichen-desktop-ui/src/components"),
    path: "../diagnostics/yichen-diagnostics.js",
  }), { path: replacement });
  assert.equal(resolveModule({ resolveDir: resolve(repositoryRoot, ".tmp/foreign"), path: "yichen-diagnostics.ts" }), undefined);
});

test("raw author tool aliases replace only the exact native provider leaves", () => {
  let resolveModule;
  componentRealmToolAliases().setup({ onResolve(_options, handler) { resolveModule = handler; } });
  for (const [original, replacement] of [
    ["platform/component-user-data-runtime.js", "component-tools/user-data-runtime.ts"],
    ["platform/component-llm-workbench-runtime.js", "component-tools/workbench-runtime.ts"],
    ["tools/annotation-store/annotation-store.js", "component-tools/annotation-runtime.ts"],
    ["tools/system-file-picker.js", "component-tools/staged-file-runtime.ts"],
    ["tools/media-source.js", "component-tools/media-source-unbound.ts"],
    ["platform/video-danmaku-runtime.js", "component-tools/video-danmaku-unbound.ts"],
  ]) {
    assert.deepEqual(resolveModule({
      resolveDir: resolve(repositoryRoot, "apps/yichen-desktop-ui/src"), path: `./${original}`,
    }), { path: resolve(repositoryRoot, "apps/yichen-remote-client/frontend/src", replacement) });
  }
  assert.equal(resolveModule({ resolveDir: resolve(repositoryRoot, ".tmp/foreign"), path: "./platform/component-user-data-runtime.js" }), undefined);
  assert.equal(resolveModule({ resolveDir: resolve(repositoryRoot, "apps/yichen-desktop-ui/src"), path: "./platform/ipc-client.js" }), undefined);
  assert.deepEqual(resolveModule({ resolveDir: resolve(repositoryRoot, "apps/yichen-desktop-ui/src"),
    path: "./tools/document-io/pdf-page-export.js" }),
  { path: resolve(repositoryRoot, "apps/yichen-desktop-ui/src/components/component-local-bundle-pdf-export.ts") });
  assert.equal(resolveModule({ resolveDir: resolve(repositoryRoot, ".tmp/foreign"), path: "./tools/document-io/pdf-page-export.js" }), undefined);
  assert.deepEqual(resolveModule({ resolveDir: resolve(repositoryRoot, "apps/yichen-desktop-ui/src"),
    path: "./tools/office/exchange/pptx-export-client.js" }),
  { path: resolve(repositoryRoot, "apps/yichen-desktop-ui/src/components/component-local-bundle-pptx-export.ts") });
  assert.equal(resolveModule({ resolveDir: resolve(repositoryRoot, ".tmp/foreign"), path: "./tools/office/exchange/pptx-export-client.js" }), undefined);
  assert.deepEqual(resolveModule({ resolveDir: resolve(repositoryRoot, "apps/yichen-desktop-ui/src"),
    path: "./platform/component-task-image-runtime.js" }),
  { path: resolve(repositoryRoot, "apps/yichen-desktop-ui/src/components/component-local-bundle-task-image.ts") });
  assert.equal(resolveModule({ resolveDir: resolve(repositoryRoot, ".tmp/foreign"), path: "./platform/component-task-image-runtime.js" }), undefined);
});

test("raw author media alias preserves local-file exports without native access and closes the current candidate bundles", async () => {
  const source = resolve(repositoryRoot, "apps/yichen-desktop-ui/src/tools/media-source.js");
  const result = await build({
    stdin: {
      contents: `export { openMediaSourceReference, openLocalFileMediaSourceReference, releaseMediaSourceReference, openNetworkMediaSourceReference } from ${JSON.stringify(source)};`,
      resolveDir: repositoryRoot, sourcefile: "component-media-alias.ts", loader: "ts",
    },
    bundle: true, write: false, format: "esm", platform: "node", target: "es2022", metafile: true,
    plugins: [componentRealmToolAliases()],
  });
  assertComponentRealmInputs(result.metafile);
  assert.ok(Object.keys(result.metafile.inputs).some(input =>
    input.replaceAll("\\", "/").endsWith("/component-tools/media-source-unbound.ts")));
  const media = await import(`data:text/javascript;base64,${Buffer.from(result.outputFiles[0].text).toString("base64")}`);
  const scope = { component_id: "fixture.media", instance_id: "media-fixture" };
  for (const [method, request] of [
    ["openMediaSourceReference", { ...scope, reference_id: "selected-1", kind: "audio", display_name: "owned.mp3", mime_type: "audio/mpeg" }],
    ["openLocalFileMediaSourceReference", { ...scope, view: { view_ref: "a".repeat(64), page_generation: 1 }, entry_ref: "b".repeat(64), expected_revision: "c".repeat(64), kind: "audio" }],
    ["releaseMediaSourceReference", { ...scope, source_id: "source-fixture" }],
    ["openNetworkMediaSourceReference", { ...scope, provider_id: "provider-fixture", provider_ref: "stream-fixture", kind: "audio", display_name: "owned.mp3", mime_type: "audio/mpeg" }],
  ]) {
    assert.equal(typeof media[method], "function", method);
    await assert.rejects(media[method](Object.freeze(request)), error =>
      error.code === "component.media_provider_unbound", method);
  }

  const approved = resolve(repositoryRoot, ".tmp");
  await mkdir(approved, { recursive: true });
  const approvedReal = await realpath(approved);
  assert.equal(dirname(approvedReal), await realpath(repositoryRoot));
  const root = await realpath(await mkdtemp(resolve(approvedReal, "component-media-alias-")));
  assert.equal(dirname(root), approvedReal);
  try {
    const built = await buildComponentAuthorAssets({ output: resolve(root, "dist") });
    assert.deepEqual(built.catalog.entries.map(entry => entry.component_id).sort(), [
      "yichen.inspiration_generator", "yichen.research_reader",
    ]);
    assert.equal(built.unsupportedRendererCount, 0);
    assert.ok(built.catalog.entries.every(entry => !("ready" in entry)));
  } finally {
    assert.equal(await realpath(root), root);
    assert.equal(dirname(root), approvedReal);
    await rm(root, { recursive: true, force: true });
  }
});

test("raw author build closes candidate graphs while retaining requirements without granting readiness", async () => {
  const approved = resolve(repositoryRoot, ".tmp");
  await mkdir(approved, { recursive: true });
  const root = await mkdtemp(resolve(approved, "component-realm-assets-"));
  assert.equal(dirname(root), approved);
  try {
    const systemRoot = resolve(root, "components/system");
    const frontend = resolve(systemRoot, descriptor.componentId, "frontend");
    await mkdir(frontend, { recursive: true });
    const metadata = manifest();
    const manifestPath = resolve(frontend, "../component.json");
    await writeFile(manifestPath, JSON.stringify(metadata));
    await writeFile(resolve(frontend, "index.tsx"),
      'export const componentRenderers = { "renderer.realm_fixture": async () => ({ default: () => <div className="realm-fixture" /> }) };');
    await writeFile(resolve(frontend, "component.css"), ".realm-fixture { background: transparent; color: inherit; }");
    const output = resolve(root, "dist");
    const result = await buildComponentAuthorAssets({ output, systemRoot });
    assert.equal(result.catalog.entries.length, 1);
    assert.equal(result.unsupportedRendererCount, 0);
    const asset = result.catalog.entries[0];
    assert.ok((await readFile(resolve(output, asset.script_path))).length > 0);
    assert.equal(await readFile(resolve(output, asset.style_path), "utf8"), ".realm-fixture { background: transparent; color: inherit; }");
    metadata.content.tool_requirements = [{ package_id: "yichen.operation_feedback", feature_slices: ["feedback.error"] }];
    metadata.content.surfaces[0].tool_feature_slices = ["feedback.error"];
    await writeFile(manifestPath, JSON.stringify(metadata));
    const candidate = await buildComponentAuthorAssets({ output, systemRoot, development: true });
    assert.equal(candidate.catalog.entries.length, 1);
    assert.equal(candidate.unsupportedRendererCount, 0);
    const script = await readFile(resolve(output, candidate.catalog.entries[0].script_path), "utf8");
    assert.match(script, /toolRequirements/u);
    assert.match(script, /feedback\.error/u);
    assert.equal("ready" in candidate.catalog.entries[0], false);
    assert.deepEqual(JSON.parse(await readFile(resolve(output, "component-author/catalog.json"), "utf8")), candidate.catalog);
  } finally {
    await rm(root, { recursive: true, force: true });
  }
});
