import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import {
  mkdir,
  mkdtemp,
  readFile,
  rm,
  rmdir,
  writeFile,
} from "node:fs/promises";
import { dirname, relative, resolve, sep } from "node:path";
import test from "node:test";
import {
  assertPrivateToolWorkerSource,
  buildPrivateToolWorkers,
  validatePrivateToolWorkerDeclaration,
} from "./build-private-tool-workers.mjs";
import { repositoryRoot } from "./generate-component-renderers.mjs";

const componentId = "yichen.worker_fixture";
const sha = (bytes) => createHash("sha256").update(bytes).digest("hex");
const binding = {
  package_id: "fixture.tools",
  package_version: 1,
  handler_ref: "fixture.echo",
  host_operation: "fixture.echo",
  export_name: "echo",
};
const declaration = () => ({
  schema_version: 1,
  component_id: componentId,
  modules: [
    {
      module_ref: `${componentId}.echo`,
      entry: "frontend/private-tool-worker.ts",
      exports: [{ ...binding }],
    },
  ],
});

test("private Worker declarations bind exact module and tuple identities without a trusted flag", () => {
  const valid = declaration();
  valid.modules[0].exports.push({ ...binding, handler_ref: "fixture.alias" });
  assert.equal(validatePrivateToolWorkerDeclaration(valid, componentId), valid);
  for (const mutate of [
    (value) => {
      value.component_id = "foreign.component";
    },
    (value) => {
      value.modules[0].module_ref = "foreign.module";
    },
    (value) => {
      value.modules[0].entry = "../outside.ts";
    },
    (value) => {
      value.modules[0].exports.push({ ...binding });
    },
    (value) => {
      value.modules[0].exports[0].export_name = "constructor";
    },
    (value) => {
      value.modules[0].trusted = true;
    },
    (value) => {
      value.schema_version = "1.0";
    },
  ]) {
    const value = declaration();
    mutate(value);
    assert.throws(
      () => validatePrivateToolWorkerDeclaration(value, componentId),
      /private tool workers/u,
    );
  }
});

test("private Worker source rejects all runtime loaders, including computed dynamic imports and import.meta", () => {
  assertPrivateToolWorkerSource(
    "export const echo = (ctx) => ({ value: ctx.arguments });",
    "pure.ts",
  );
  for (const source of [
    'export async function echo() { return import("./later.js"); }',
    "export async function echo(path) { return import(path); }",
    'export const echo = () => require("node:fs");',
    "export const echo = () => import.meta.url;",
    'import fs = require("fs"); export { fs };',
  ])
    assert.throws(
      () => assertPrivateToolWorkerSource(source, "unsafe.ts"),
      /runtime module loading/u,
    );
});

test("private Worker build emits exact program templates and an ordinal closed-source catalog without running caller code", async () => {
  const owned = resolve(repositoryRoot, ".tmp");
  await mkdir(owned, { recursive: true });
  const root = await mkdtemp(resolve(owned, "private-tool-worker-build-"));
  assert.equal(dirname(root), owned);
  try {
    const systemRoot = resolve(root, "components/system");
    const component = resolve(systemRoot, componentId);
    const frontend = resolve(component, "frontend");
    const output = resolve(root, "dist");
    await mkdir(frontend, { recursive: true });
    await writeFile(
      resolve(component, "component.json"),
      JSON.stringify({
        manifest_version: 2,
        component_id: componentId,
        component_version: "0.1.0",
        display_name: "Worker fixture",
        content: {
          style_scope: ".worker-fixture",
          render_targets: [
            {
              render_target_id: "target.main",
              kind: "host_builtin",
              renderer_id: "renderer.worker_fixture",
            },
          ],
          surfaces: [
            {
              surface_id: `${componentId}.surface.main`,
              host_kinds: ["window"],
              render_target_id: "target.main",
              tool_feature_slices: [],
            },
          ],
          tool_requirements: [],
        },
        viewport_styles: {
          profiles: [
            {
              style_profile_id: `${componentId}.style.main`,
              target_surface_id: `${componentId}.surface.main`,
              host_kinds: ["window"],
            },
          ],
        },
      }),
    );
    await writeFile(
      resolve(frontend, "index.tsx"),
      'export const componentRenderers = { "renderer.worker_fixture": async () => ({ default: () => <div className="worker-fixture" /> }) };',
    );
    await writeFile(
      resolve(frontend, "component.css"),
      ".worker-fixture { background: transparent; color: inherit; }",
    );
    await writeFile(
      resolve(frontend, "_part.ts"),
      'export const prefix = "worker";',
    );
    await writeFile(
      resolve(frontend, "a-part.ts"),
      'export const suffix = "result";',
    );
    await writeFile(
      resolve(frontend, "private-tool-worker.ts"),
      [
        'import { prefix } from "./_part.js";',
        'import { suffix } from "./a-part.js";',
        'throw new Error("Build must never execute caller code");',
        "export const echo = (ctx: unknown) => ({ prefix, suffix, ctx });",
      ].join("\n"),
    );
    const oldRootDeclaration = resolve(component, "tool-workers.json");
    await writeFile(oldRootDeclaration, JSON.stringify(declaration()));
    assert.equal(
      (await buildPrivateToolWorkers({ output, systemRoot })).catalog.modules
        .length,
      0,
      "unapproved root JSON must never become a compatibility fallback",
    );
    await rm(oldRootDeclaration);
    await writeFile(
      resolve(frontend, "tool-workers.json"),
      JSON.stringify(declaration()),
    );
    const { catalog, sourcePackageRoot } = await buildPrivateToolWorkers({
      output,
      systemRoot,
    });
    assert.equal(
      sourcePackageRoot,
      null,
      "builtin discovery must not acknowledge an external package",
    );
    assert.equal(catalog.modules.length, 1);
    const module = catalog.modules[0];
    const worker = await readFile(resolve(output, module.worker_path));
    const prefix = await readFile(
      resolve(output, catalog.bootstrap_prefix.path),
    );
    const suffix = await readFile(
      resolve(output, catalog.bootstrap_suffix.path),
    );
    assert.ok(worker.subarray(0, prefix.length).equals(prefix));
    assert.ok(worker.subarray(-suffix.length).equals(suffix));
    assert.equal(sha(worker), module.worker_sha256);
    assert.equal(
      module.worker_path,
      `assets/private-tool-workers/${sha(worker)}.js`,
    );
    assert.equal(worker.length, module.size_bytes);
    const paths = module.source_files.map((item) => item.path);
    assert.deepEqual(paths, paths.toSorted());
    assert.equal(
      module.source_graph_sha256,
      sha(JSON.stringify(module.source_files)),
    );
    assert.ok(paths[0].endsWith("/_part.ts"));
    assert.deepEqual(
      JSON.parse(
        await readFile(
          resolve(output, "assets/private-tool-workers/catalog.json"),
          "utf8",
        ),
      ),
      catalog,
    );
    assert.ok(!Object.hasOwn(module, "trusted"));
    const arbitrary = resolve(frontend, "arbitrary.json");
    await writeFile(arbitrary, "{}");
    await assert.rejects(
      buildPrivateToolWorkers({ output, systemRoot }),
      /unsupported frontend file type/u,
    );
    await rm(arbitrary);
    const nested = resolve(frontend, "nested");
    await mkdir(nested);
    const nestedCompanion = resolve(nested, "tool-workers.json");
    await writeFile(nestedCompanion, JSON.stringify(declaration()));
    await assert.rejects(
      buildPrivateToolWorkers({ output, systemRoot }),
      /unsupported frontend file type/u,
    );
    await rm(nestedCompanion);
    await rmdir(nested);
    const manifestPath = resolve(component, "component.json");
    const metadata = JSON.parse(await readFile(manifestPath, "utf8"));
    const features = [
      "user_data.atomic_replace",
      "user_data.delete",
      "user_data.list",
      "user_data.read",
    ];
    metadata.content.tool_requirements = [
      { package_id: "yichen.component_user_data", feature_slices: features },
    ];
    metadata.content.surfaces[0].tool_feature_slices = features;
    await writeFile(manifestPath, JSON.stringify(metadata));
    const facade = relative(
      frontend,
      resolve(
        repositoryRoot,
        "apps/yichen-desktop-ui/src/components/component-standard-tools/component-user-data.js",
      ),
    )
      .split(sep)
      .join("/");
    await writeFile(
      resolve(frontend, "private-tool-worker.ts"),
      `import { userDataDocumentSha256 } from ${JSON.stringify(facade)}; export const echo = () => userDataDocumentSha256(new Uint8Array([65]));`,
    );
    const projected = await buildPrivateToolWorkers({ output, systemRoot });
    const projectedInputs = projected.catalog.modules[0].source_files.map(
      (item) => item.path,
    );
    assert.ok(
      projectedInputs.includes(
        "apps/yichen-desktop-ui/src/platform/private-tool-worker-pure-tools.ts",
      ),
    );
    assert.ok(
      projectedInputs.includes(
        "apps/yichen-desktop-ui/src/tools/component-user-data/document-store.ts",
      ),
    );
    assert.ok(
      !projectedInputs.some((path) =>
        path.endsWith("component-standard-tools/component-user-data.ts"),
      ),
    );
    for (const name of [
      "createComponentUserDataDocumentStore",
      "collectUserDataDocumentOperationGarbage",
    ]) {
      await writeFile(
        resolve(frontend, "private-tool-worker.ts"),
        `import { ${name} } from ${JSON.stringify(facade)}; export const echo = () => ${name}(null, "bad");`,
      );
      await assert.rejects(
        buildPrivateToolWorkers({ output, systemRoot }),
        /No matching export/u,
      );
    }
    // A static runtime import outside the caller's pure source graph is refused.
    await writeFile(
      resolve(frontend, "private-tool-worker.ts"),
      'import { invoke } from "@tauri-apps/api/core"; export const echo = () => invoke("unsafe");',
    );
    await assert.rejects(
      buildPrivateToolWorkers({ output, systemRoot }),
      /relative runtime imports|unapproved|tool|native|imports/iu,
    );
  } finally {
    assert.equal(dirname(root), owned);
    await rm(root, { recursive: true, force: true });
  }
});
