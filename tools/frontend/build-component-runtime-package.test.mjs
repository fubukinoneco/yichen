import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import { mkdir, mkdtemp, readFile, writeFile } from "node:fs/promises";
import { dirname, relative, resolve, sep } from "node:path";
import test from "node:test";
import { build } from "esbuild";

import JSZip from "jszip";
import {
  authorAssetMetadata,
  assertComponentRealmInputs,
  buildComponentAuthorAssets,
  componentRealmSdkAliases,
  componentRealmToolAliases,
} from "./build-component-author-assets.mjs";
import {
  assembleComponentRuntimePackage,
  assertRuntimePackagePath,
  buildComponentRuntimePackage,
  localComponentRuntimePreset,
} from "./build-component-runtime-package.mjs";
import {
  discoverAuthorPackageRenderers,
  discoverAuthorRenderers,
  repositoryRoot,
  resolveComponentAuthorSdkImport,
} from "./generate-component-renderers.mjs";

const hash = (bytes) => createHash("sha256").update(bytes).digest("hex");
const componentId = "user.runtime_sample";
const frontend = `import type { ComponentAuthorRendererProps } from "@yichen/component-sdk";
const RuntimeView = (_props: ComponentAuthorRendererProps) => <section className="runtime-sample">Runtime sample</section>;
export const componentRenderers = { "Renderer": async () => ({ default: RuntimeView }) };
`;
const proofRoot = resolve(
  repositoryRoot,
  ".validation/component-runtime-package-tests",
);

test("normal local preset compiles the fixed entry with no privileged desktop dependency", async () => {
  const data = await fixture();
  const target = { ...data.manifest.content.render_targets[0], render_target_id: `${componentId}.target.other`, export_id: "Other" };
  data.manifest.content.render_targets.push(target);
  const surfaces = data.manifest.content.surfaces.map(surface => ({ ...surface,
    surface_id: `${surface.surface_id}_other`, render_target_id: target.render_target_id }));
  data.manifest.viewport_styles.profiles.push(...data.manifest.viewport_styles.profiles.map(profile => ({ ...profile,
    style_profile_id: `${profile.style_profile_id}_other`, target_surface_id: `${profile.target_surface_id}_other` })));
  data.manifest.content.surfaces.push(...surfaces);
  await writeFile(resolve(data.packageRoot, "component.json"), JSON.stringify(data.manifest));
  await writeFile(resolve(data.packageRoot, "frontend/index.tsx"), frontend.replace(
    '"Renderer": async () => ({ default: RuntimeView })',
    '"Renderer": async () => ({ default: RuntimeView }), "Other": async () => ({ default: RuntimeView })'));
  const preset = localComponentRuntimePreset();
  assert.ok(preset.rendererEntryPath.endsWith("component-local-bundle-entry.tsx"));
  assert.equal(preset.toolAliasOverrides.size, 3);
  const built = await buildComponentRuntimePackage({
    packageRoot: data.packageRoot, output: resolve(data.root, "local-preset.zip"),
  });
  const zip = await JSZip.loadAsync(await readFile(built.output));
  assert.equal(built.descriptor.renderers.length, 2);
  assert.equal(new Set(built.descriptor.renderers.map(renderer => renderer.script_path)).size, 1);
  assert.equal(new Set(built.descriptor.renderers.map(renderer => renderer.style_path)).size, 1);
  const script = await zip.file(built.descriptor.renderers[0].script_path).async("string");
  assert.match(script, /privatePrepare/);
  assert.match(script, /documentSaveBegin/);
  assert.match(script, /localRealmReady/);
  assert.match(script, /localAttachmentMounted/);
  assert.match(script, /component.local_bundle.resource_save_already_bound/);
  assert.doesNotMatch(script, /__TAURI_INTERNALS__|sourcePersonId|sourceWorkspaceId/);
  assert.equal(built.descriptor.renderer_runtime_version, "component-native-realm-v1");
  const facades = await build({ stdin: { contents: [
    'export { requireStandardComponentUserDataTool } from "@yichen/component-sdk/tools/component-user-data";',
    'export { requireStandardLlmWorkbenchTool } from "@yichen/component-sdk/tools/llm-workbench";',
    'export { requireStandardFilePickerTool } from "@yichen/component-sdk/tools/system-file-picker";',
  ].join("\n"), resolveDir: repositoryRoot }, bundle: true, write: false, metafile: true, format: "esm",
  plugins: [componentRealmSdkAliases(preset.toolAliasOverrides), componentRealmToolAliases(preset.toolAliasOverrides)] });
  assertComponentRealmInputs(facades.metafile);
  assert.ok(facades.outputFiles[0].text.includes("resourceSaveBegin"), "local resource saver remains wired");
  // Compilation proves dependency isolation, not installation/review or live native execution.
});

function relocate(value) {
  if (typeof value === "string")
    return value.replaceAll("yichen.journal", componentId);
  if (Array.isArray(value)) return value.map(relocate);
  if (value && typeof value === "object")
    return Object.fromEntries(
      Object.entries(value).map(([key, child]) => [key, relocate(child)]),
    );
  return value;
}

async function fixture() {
  await mkdir(proofRoot, { recursive: true });
  const root = await mkdtemp(resolve(proofRoot, "case-"));
  const systemRoot = resolve(root, "source");
  const packageRoot = resolve(systemRoot, componentId);
  await mkdir(resolve(packageRoot, "frontend"), { recursive: true });
  await mkdir(resolve(packageRoot, "schemas"), { recursive: true });
  const fixtureRoot = resolve(
    repositoryRoot,
    "crates/yichen-components/tests/fixtures/retired-journal",
  );
  const manifest = relocate(
    JSON.parse(await readFile(resolve(fixtureRoot, "component.json"), "utf8")),
  );
  manifest.trust_level = "trusted_local";
  manifest.provider_id = "provider.runtime_sample";
  manifest.display_name = "Runtime Sample";
  manifest.summary = "Isolated runtime artifact fixture.";
  manifest.icon_ref = "icon.runtime_sample";
  manifest.content.manual_ref = "manual.component.user_runtime_sample";
  manifest.content.style_scope = ".runtime-sample";
  manifest.content.tool_requirements = [];
  manifest.content.content_tools = [];
  manifest.content.render_targets = [
    {
      kind: "trusted_local_bundle",
      render_target_id: `${componentId}.target.main`,
      bundle_id: `${componentId}.bundle`,
      export_id: "Renderer",
    },
  ];
  for (const surface of manifest.content.surfaces) {
    surface.render_target_id = `${componentId}.target.main`;
    surface.tool_feature_slices = [];
  }
  await writeFile(
    resolve(packageRoot, "component.json"),
    JSON.stringify(manifest),
  );
  await writeFile(resolve(packageRoot, "README.md"), "# Runtime sample\n");
  await writeFile(resolve(packageRoot, "COMPONENT.md"), "# Author contract\n");
  await writeFile(
    resolve(packageRoot, "schemas/instance-status.schema.json"),
    JSON.stringify(
      relocate(
        JSON.parse(
          await readFile(
            resolve(fixtureRoot, "schemas/instance-status.schema.json"),
            "utf8",
          ),
        ),
      ),
    ),
  );
  await writeFile(resolve(packageRoot, "frontend/index.tsx"), frontend);
  await writeFile(
    resolve(packageRoot, "frontend/component.css"),
    ".runtime-sample { background: transparent; color: inherit; }\n",
  );
  const rendererOutput = resolve(root, "renderer");
  await mkdir(resolve(rendererOutput, "component-author"), { recursive: true });
  await writeFile(
    resolve(rendererOutput, "component-author/source.js"),
    "(() => { void 0; })();\n",
  );
  await writeFile(
    resolve(rendererOutput, "component-author/source.css"),
    ".runtime-sample { background: transparent; color: inherit; }\n",
  );
  const rendererCatalog = {
    schema_version: 1,
    entries: [
      {
        component_id: componentId,
        component_version: manifest.component_version,
        renderer_id: "Renderer",
        script_path: "component-author/source.js",
        style_path: "component-author/source.css",
      },
    ],
  };
  return {
    root,
    systemRoot,
    packageRoot,
    manifest,
    rendererOutput,
    rendererCatalog,
  };
}

test("explicit package discovery uses the fixed SDK and does not enter the builtin scan", async () => {
  const data = await fixture();
  const descriptors = await discoverAuthorPackageRenderers({
    packageRoot: data.packageRoot,
  });
  assert.equal(descriptors.length, 1);
  assert.equal(descriptors[0].renderTargetKind, "trusted_local_bundle");
  assert.equal(descriptors[0].rendererId, "Renderer");
  assert.equal(
    resolveComponentAuthorSdkImport("@yichen/component-sdk/host"),
    resolve(
      repositoryRoot,
      "apps/yichen-desktop-ui/src/components/component-host-api.ts",
    ),
  );
  assert.equal(
    resolveComponentAuthorSdkImport(
      "@yichen/component-sdk/platform/private-tool-runtime",
    ),
    undefined,
  );
  const metadata = authorAssetMetadata(descriptors[0], data.manifest);
  assert.equal(metadata.renderer_id, "Renderer");
  assert.ok(
    metadata.view_ids.every((id) => id.startsWith(`${componentId}.view.`)),
  );
  await assert.rejects(
    discoverAuthorRenderers({ systemRoot: data.systemRoot }),
    /must declare at least one host_builtin/,
  );
});

test("published SDK imports retain declaration checks and reject namespace, dynamic and private aliases", async () => {
  for (const source of [
    `import { requireStandardFeedbackTool } from "@yichen/component-sdk/tools/operation-feedback";\n${frontend}`,
    `import * as sdk from "@yichen/component-sdk/host";\n${frontend}`,
    `import { hidden } from "@yichen/component-sdk/private/native";\n${frontend}`,
    `void import("@yichen/component-sdk/host");\n${frontend}`,
  ]) {
    const data = await fixture();
    await writeFile(resolve(data.packageRoot, "frontend/index.tsx"), source);
    await assert.rejects(
      discoverAuthorPackageRenderers({ packageRoot: data.packageRoot }),
    );
  }
});

test("local facade aliases cover both published SDK and relative imports without widening the candidate set", () => {
  const original = resolve(
    repositoryRoot,
    "apps/yichen-desktop-ui/src/components/component-standard-tools/component-user-data.ts",
  );
  const replacement = resolve(
    repositoryRoot,
    "apps/yichen-desktop-ui/src/components/component-local-bundle-user-data.ts",
  );
  const aliases = new Map([[original, replacement]]);
  let sdkResolve;
  componentRealmSdkAliases(aliases).setup({
    onResolve(_filter, handler) {
      sdkResolve = handler;
    },
  });
  assert.deepEqual(
    sdkResolve({ path: "@yichen/component-sdk/tools/component-user-data" }),
    { path: replacement },
  );
  assert.ok(sdkResolve({ path: "@yichen/component-sdk/private/host" }).errors);
  let relativeResolve;
  componentRealmToolAliases(aliases).setup({
    onResolve(_filter, handler) {
      relativeResolve = handler;
    },
  });
  assert.deepEqual(
    relativeResolve({
      resolveDir: resolve(
        repositoryRoot,
        "apps/yichen-desktop-ui/src/components/component-standard-tools",
      ),
      path: "./component-user-data.js",
    }),
    { path: replacement },
  );
  assert.throws(
    () =>
      componentRealmToolAliases(
        new Map([[resolve(repositoryRoot, "any-author-path.ts"), replacement]]),
      ),
    /unknown framework tool alias/,
  );
});

test("named relative tool reexports reuse the real declaration map rather than an undefined binding", async () => {
  const data = await fixture();
  const source = resolve(data.packageRoot, "frontend/tools.ts");
  let specifier = relative(
    dirname(source),
    resolve(
      repositoryRoot,
      "apps/yichen-desktop-ui/src/components/component-standard-tools/operation-feedback.js",
    ),
  )
    .split(sep)
    .join("/");
  if (!specifier.startsWith(".")) specifier = `./${specifier}`;
  await writeFile(
    source,
    `export { requireStandardFeedbackTool } from ${JSON.stringify(specifier)};\n`,
  );
  data.manifest.content.tool_requirements = [
    {
      package_id: "yichen.operation_feedback",
      version_requirement: "^0.2.0",
      requirement: "required",
      feature_slices: ["feedback.error"],
    },
  ];
  for (const surface of data.manifest.content.surfaces)
    surface.tool_feature_slices = ["feedback.error"];
  await writeFile(
    resolve(data.packageRoot, "component.json"),
    JSON.stringify(data.manifest),
  );
  assert.equal(
    (await discoverAuthorPackageRenderers({ packageRoot: data.packageRoot }))
      .length,
    1,
  );
  data.manifest.content.tool_requirements = [];
  for (const surface of data.manifest.content.surfaces)
    surface.tool_feature_slices = [];
  await writeFile(
    resolve(data.packageRoot, "component.json"),
    JSON.stringify(data.manifest),
  );
  await assert.rejects(
    discoverAuthorPackageRenderers({ packageRoot: data.packageRoot }),
    /does not declare yichen\.operation_feedback/,
  );
});

test("runtime output is a deterministic closed ZIP with exact content-addressed declarations", async () => {
  const data = await fixture();
  const first = await assembleComponentRuntimePackage({
    ...data,
    output: resolve(data.root, "first.zip"),
  });
  const second = await assembleComponentRuntimePackage({
    ...data,
    output: resolve(data.root, "second.zip"),
  });
  assert.equal(first.zip_sha256, second.zip_sha256);
  assert.equal(first.version_digest, second.version_digest);
  const bytes = await readFile(first.output);
  assert.equal(hash(bytes), first.zip_sha256);
  const zip = await JSZip.loadAsync(bytes, {
    checkCRC32: true,
    createFolders: false,
  });
  assert.equal(zip.comment, null);
  assert.equal(
    Object.values(zip.files).some((entry) => entry.dir),
    false,
  );
  const descriptor = JSON.parse(
    await zip.file("component-runtime.json").async("string"),
  );
  assert.equal(descriptor.component_id, componentId);
  assert.equal(descriptor.private_tools, null);
  assert.equal(descriptor.assets.length + 1, first.member_count);
  for (const asset of descriptor.assets) {
    assertRuntimePackagePath(asset.path);
    const content = await zip.file(asset.path).async("nodebuffer");
    assert.equal(hash(content), asset.sha256);
    assert.equal(content.length, asset.size_bytes);
  }
  await assert.rejects(
    assembleComponentRuntimePackage({ ...data, output: first.output }),
    { code: "EEXIST" },
  );
  process.stdout.write(`runtime package fixture: ${first.output}\n`);
});

test("assembler refuses cross-component output, noncanonical paths, and absent framework entry", async () => {
  const data = await fixture();
  for (const path of [
    "../a.js",
    "C:/a.js",
    "a\\b.js",
    "a.js:stream",
    "NUL.txt",
    "a%2f.js",
    "a.js/",
    "a./b.js",
  ]) {
    assert.throws(() => assertRuntimePackagePath(path), undefined, path);
  }
  const invalid = structuredClone(data.rendererCatalog);
  invalid.entries[0].component_id = "another.component";
  await assert.rejects(
    assembleComponentRuntimePackage({
      ...data,
      rendererCatalog: invalid,
      output: resolve(data.root, "wrong.zip"),
    }),
    /renderer export tuple mismatch/,
  );
  await assert.rejects(
    buildComponentAuthorAssets({
      packageRoot: data.packageRoot,
      output: resolve(data.root, "actual-renderer"),
    }),
    /explicit framework realm entry/,
  );
});

test("prebuilt Worker assembly preserves exact bootstrap, provenance and caller ownership declarations", async () => {
  const data = await fixture();
  const workerOutput = resolve(data.root, "workers");
  await mkdir(resolve(workerOutput, "assets/private-tool-workers"), {
    recursive: true,
  });
  const prefix = await readFile(
    resolve(
      repositoryRoot,
      "apps/yichen-desktop-ui/src/platform/private-tool-worker-bootstrap-prefix.js.txt",
    ),
  );
  const suffix = await readFile(
    resolve(
      repositoryRoot,
      "apps/yichen-desktop-ui/src/platform/private-tool-worker-bootstrap-suffix.js.txt",
    ),
  );
  const prefixPath = "assets/private-tool-workers/bootstrap-prefix.js.txt";
  const suffixPath = "assets/private-tool-workers/bootstrap-suffix.js.txt";
  const source = "export function handler() { return null; }\n";
  await writeFile(resolve(data.packageRoot, "frontend/handler.ts"), source);
  const bytes = Buffer.concat([
    prefix,
    Buffer.from("exports.handler = function handler() { return null; };\n"),
    suffix,
  ]);
  const workerPath = `assets/private-tool-workers/${hash(bytes)}.js`;
  await writeFile(resolve(workerOutput, prefixPath), prefix);
  await writeFile(resolve(workerOutput, suffixPath), suffix);
  await writeFile(resolve(workerOutput, workerPath), bytes);
  const sourceFiles = [
    { path: "package/frontend/handler.ts", sha256: hash(Buffer.from(source)) },
  ];
  const catalog = {
    schema_version: 1,
    runtime_version: "private-tool-classic-worker-v1",
    csp_profile: "private-tool-no-ambient-v1",
    bootstrap_prefix: {
      path: prefixPath,
      sha256: hash(prefix),
      size_bytes: prefix.length,
    },
    bootstrap_suffix: {
      path: suffixPath,
      sha256: hash(suffix),
      size_bytes: suffix.length,
    },
    modules: [
      {
        component_id: componentId,
        module_ref: `${componentId}.handlers`,
        worker_path: workerPath,
        worker_sha256: hash(bytes),
        size_bytes: bytes.length,
        source_graph_sha256: hash(Buffer.from(JSON.stringify(sourceFiles))),
        source_files: sourceFiles,
        exports: [
          {
            package_id: `${componentId}.private`,
            package_version: 1,
            handler_ref: "sample.read",
            host_operation: "sample.read",
            export_name: "handler",
          },
        ],
      },
    ],
  };
  const built = await assembleComponentRuntimePackage({
    ...data,
    workerOutput,
    workerCatalog: catalog,
    output: resolve(data.root, "worker.zip"),
  });
  assert.equal(
    built.descriptor.private_tools.modules[0].module_ref,
    `${componentId}.handlers`,
  );
  assert.equal(
    built.descriptor.assets.filter(
      (asset) => asset.role === "private_tool_worker",
    ).length,
    1,
  );
  const invalid = structuredClone(catalog);
  invalid.modules[0].component_id = "another.component";
  await assert.rejects(
    assembleComponentRuntimePackage({
      ...data,
      workerOutput,
      workerCatalog: invalid,
      output: resolve(data.root, "foreign-worker.zip"),
    }),
    /cross-component Worker/,
  );
  process.stdout.write(`runtime Worker assembly fixture: ${built.output}\n`);
  // The source/payload are a prebuilt fixture, not evidence that the external
  // package compiler, native worker port, parent scheduler or AI has run.
});

test("explicit compiler closes a real author graph without bundling main native code", async () => {
  const data = await fixture();
  const entry = resolve(data.root, "framework-test-entry.ts");
  await writeFile(
    entry,
    `export async function mountComponentAuthorRenderer(identity, load) {
    const renderer = await load();
    return [identity.componentId, renderer.default];
  }\n`,
  );
  const built = await buildComponentAuthorAssets({
    packageRoot: data.packageRoot,
    output: resolve(data.root, "compiled"),
    entryPath: entry,
    development: true,
  });
  const file = built.catalog.entries[0].script_path;
  const bytes = await readFile(resolve(data.root, "compiled", file));
  assert.ok(bytes.length > 1000);
  assert.match(bytes.toString("utf8"), /runtime-sample/);
  assert.doesNotMatch(bytes.toString("utf8"), /__TAURI_INTERNALS__/);
  // This proves compilation only; the tiny test entry is not a native runtime,
  // an installation, a live component port, or an AI execution result.
});

test("full author pipeline uses the actual single-package Worker compiler and never omits a declared module", async () => {
  const data = await fixture();
  const entry = resolve(data.root, "framework-test-entry.ts");
  await writeFile(
    entry,
    `export async function mountComponentAuthorRenderer(identity, load) {
    const renderer = await load();
    return [identity.componentId, renderer.default];
  }\n`,
  );
  await writeFile(
    resolve(data.packageRoot, "frontend/handler.ts"),
    "export function handler(input) { return { text: input.text }; }\n",
  );
  const declaration = {
    schema_version: 1,
    component_id: componentId,
    modules: [
      {
        module_ref: `${componentId}.handlers`,
        entry: "frontend/handler.ts",
        exports: [
          {
            package_id: `${componentId}.private`,
            package_version: 1,
            handler_ref: "sample.read",
            host_operation: "sample.read",
            export_name: "handler",
          },
        ],
      },
    ],
  };
  await writeFile(
    resolve(data.packageRoot, "frontend/tool-workers.json"),
    JSON.stringify(declaration),
  );
  const built = await buildComponentRuntimePackage({
    packageRoot: data.packageRoot,
    output: resolve(data.root, "actual-compiled-worker.zip"),
    rendererEntryPath: entry,
  });
  assert.equal(built.descriptor.private_tools.modules.length, 1);
  const module = built.descriptor.private_tools.modules[0];
  assert.equal(module.module_ref, `${componentId}.handlers`);
  assert.deepEqual(
    module.source_files.map((file) => file.path),
    ["package/frontend/handler.ts"],
  );
  assert.equal(
    module.source_graph_sha256,
    hash(Buffer.from(JSON.stringify(module.source_files))),
  );
  assert.ok(
    built.build_evidence_root.startsWith(
      resolve(repositoryRoot, ".validation/component-runtime-author-builds"),
    ),
  );
  declaration.modules[0].exports[0].export_name = "missingHandler";
  await writeFile(
    resolve(data.packageRoot, "frontend/tool-workers.json"),
    JSON.stringify(declaration),
  );
  await assert.rejects(
    buildComponentRuntimePackage({
      packageRoot: data.packageRoot,
      output: resolve(data.root, "missing-handler.zip"),
      rendererEntryPath: entry,
    }),
    /declared export is absent/,
  );
  await assert.rejects(readFile(resolve(data.root, "missing-handler.zip")), {
    code: "ENOENT",
  });
  declaration.modules[0].exports[0].export_name = "handler";
  await writeFile(
    resolve(data.packageRoot, "frontend/tool-workers.json"),
    JSON.stringify(declaration),
  );
  process.stdout.write(`runtime actual compiler fixture: ${built.output}\n`);
  // Both existing compilers ran. The explicit test entry is still not a local
  // native SDK, permission confirmation, live Worker, Task or model execution.
});
