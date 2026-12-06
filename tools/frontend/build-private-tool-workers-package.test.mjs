import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import {
  mkdir,
  mkdtemp,
  readFile,
  realpath,
  rm,
  writeFile,
} from "node:fs/promises";
import { tmpdir } from "node:os";
import { dirname, relative, resolve, sep } from "node:path";
import test from "node:test";
import { buildPrivateToolWorkers } from "./build-private-tool-workers.mjs";
import { repositoryRoot } from "./generate-component-renderers.mjs";

const componentId = "user.worker_fixture";
const hash = (bytes) => createHash("sha256").update(bytes).digest("hex");
const entrySource = [
  'import { userDataDocumentSha256 } from "@yichen/component-sdk/tools/component-user-data";',
  'import { value } from "./part.js";',
  'throw new Error("A compiler must never execute the author module");',
  "export const echo = () => ({ value, digest: userDataDocumentSha256(new Uint8Array([65])) });",
].join("\n");

async function fixture() {
  const temporary = await mkdtemp(resolve(tmpdir(), "yichen-worker-package-"));
  const owned = resolve(repositoryRoot, ".tmp");
  await mkdir(owned, { recursive: true });
  const outputRoot = await mkdtemp(
    resolve(owned, "private-tool-worker-package-"),
  );
  const packageRoot = resolve(temporary, componentId);
  const frontend = resolve(packageRoot, "frontend");
  const output = resolve(outputRoot, "dist");
  await mkdir(frontend, { recursive: true });
  const features = [
    "user_data.atomic_replace",
    "user_data.delete",
    "user_data.list",
    "user_data.read",
  ];
  const manifest = {
    manifest_version: 2,
    component_id: componentId,
    component_version: "0.1.0",
    display_name: "Worker package fixture",
    trust_level: "trusted_local",
    content: {
      style_scope: ".worker-fixture",
      render_targets: [
        {
          render_target_id: "target.main",
          kind: "trusted_local_bundle",
          bundle_id: `${componentId}.bundle`,
          export_id: "Renderer",
        },
      ],
      surfaces: [
        {
          surface_id: `${componentId}.surface.main`,
          host_kinds: ["window"],
          render_target_id: "target.main",
          tool_feature_slices: features,
        },
      ],
      tool_requirements: [
        { package_id: "yichen.component_user_data", feature_slices: features },
      ],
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
  };
  await writeFile(
    resolve(packageRoot, "component.json"),
    JSON.stringify(manifest),
  );
  await writeFile(
    resolve(frontend, "index.tsx"),
    'export const componentRenderers = { "Renderer": async () => ({ default: () => <div className="worker-fixture" /> }) };',
  );
  await writeFile(
    resolve(frontend, "component.css"),
    ".worker-fixture { background: transparent; color: inherit; }",
  );
  await writeFile(
    resolve(frontend, "part.ts"),
    'export const value = "from-this-package";',
  );
  await writeFile(resolve(frontend, "private-tool-worker.ts"), entrySource);
  await writeFile(
    resolve(frontend, "tool-workers.json"),
    JSON.stringify({
      schema_version: 1,
      component_id: componentId,
      modules: [
        {
          module_ref: `${componentId}.tools`,
          entry: "frontend/private-tool-worker.ts",
          exports: [
            {
              package_id: "fixture.tools",
              package_version: 1,
              handler_ref: "fixture.echo",
              host_operation: "fixture.echo",
              export_name: "echo",
            },
          ],
        },
      ],
    }),
  );
  return {
    temporary,
    owned,
    outputRoot,
    packageRoot,
    frontend,
    output,
    manifest,
    cleanup: async () => {
      assert.equal(dirname(temporary), resolve(tmpdir()));
      assert.equal(dirname(outputRoot), owned);
      await rm(temporary, { recursive: true, force: true });
      await rm(outputRoot, { recursive: true, force: true });
    },
  };
}

test("author package private Worker emits a measured root acknowledgement and only package/fixed pure SDK provenance", async () => {
  const data = await fixture();
  try {
    const sourcePackageRoot = await realpath(data.packageRoot);
    assert.ok(!sourcePackageRoot.startsWith(`${repositoryRoot}${sep}`));
    const built = await buildPrivateToolWorkers({
      output: data.output,
      packageRoot: resolve(data.packageRoot, "."),
    });
    assert.equal(
      built.moduleReadonlyCatalog,
      null,
      "author builds must never bundle native Module Workers",
    );
    assert.equal(built.sourcePackageRoot, sourcePackageRoot);
    assert.equal(built.catalog.modules.length, 1);
    const module = built.catalog.modules[0];
    assert.equal(module.component_id, componentId);
    assert.equal(module.module_ref, `${componentId}.tools`);
    const expected = new Map([
      ["package/frontend/part.ts", resolve(data.frontend, "part.ts")],
      [
        "package/frontend/private-tool-worker.ts",
        resolve(data.frontend, "private-tool-worker.ts"),
      ],
      [
        "sdk/component-user-data-document-store.ts",
        resolve(
          repositoryRoot,
          "apps/yichen-desktop-ui/src/tools/component-user-data/document-store.ts",
        ),
      ],
      [
        "sdk/private-tool-worker-pure-tools.ts",
        resolve(
          repositoryRoot,
          "apps/yichen-desktop-ui/src/platform/private-tool-worker-pure-tools.ts",
        ),
      ],
    ]);
    assert.deepEqual(
      module.source_files.map((file) => file.path),
      [...expected.keys()].toSorted(),
    );
    for (const file of module.source_files)
      assert.equal(file.sha256, hash(await readFile(expected.get(file.path))));
    assert.equal(
      module.source_graph_sha256,
      hash(JSON.stringify(module.source_files)),
    );
    const worker = await readFile(resolve(data.output, module.worker_path));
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
    assert.ok(worker.subarray(0, prefix.length).equals(prefix));
    assert.ok(worker.subarray(-suffix.length).equals(suffix));
    assert.equal(hash(worker), module.worker_sha256);
    assert.equal(worker.length, module.size_bytes);
    for (const path of [data.packageRoot, repositoryRoot]) {
      assert.ok(!worker.toString("utf8").includes(path));
      assert.ok(!worker.toString("utf8").includes(path.split(sep).join("/")));
    }
    assert.equal(Object.hasOwn(module, "trusted"), false);
    assert.equal(Object.hasOwn(module, "sourcePackageRoot"), false);
    assert.deepEqual(
      JSON.parse(
        await readFile(
          resolve(data.output, "assets/private-tool-workers/catalog.json"),
          "utf8",
        ),
      ),
      built.catalog,
    );
  } finally {
    await data.cleanup();
  }
});

test("author package Worker rejects mixed roots, non-pure SDK, runtime dependencies and package escapes", async () => {
  const data = await fixture();
  try {
    await assert.rejects(
      buildPrivateToolWorkers({
        output: data.output,
        packageRoot: data.packageRoot,
        systemRoot: resolve(repositoryRoot, "components/system"),
      }),
      /mutually exclusive/u,
    );
    await assert.rejects(
      buildPrivateToolWorkers({ output: data.output, packageRoot: null }),
      /invalid explicit author package root/u,
    );
    for (const [source, pattern] of [
      [
        'import { createComponentRequestId } from "@yichen/component-sdk/host"; export const echo = () => createComponentRequestId("fixture");',
        /only the published pure component-user-data SDK/u,
      ],
      [
        'import { createComponentUserDataDocumentStore } from "@yichen/component-sdk/tools/component-user-data"; export const echo = () => createComponentUserDataDocumentStore(null, "bad");',
        /No matching export/u,
      ],
      [
        'import { useMemo } from "react"; export const echo = () => useMemo;',
        /closed component-relative runtime imports/u,
      ],
      [
        'import { value } from "../../outside.js"; export const echo = () => value;',
        /outside|escapes|public API/u,
      ],
      [
        'export const echo = () => import("./part.js");',
        /runtime module loading/u,
      ],
    ]) {
      await writeFile(
        resolve(data.temporary, "outside.ts"),
        'export const value = "foreign";',
      );
      await writeFile(resolve(data.frontend, "private-tool-worker.ts"), source);
      await assert.rejects(
        buildPrivateToolWorkers({
          output: data.output,
          packageRoot: data.packageRoot,
        }),
        pattern,
      );
    }
    const framework = relative(
      data.frontend,
      resolve(
        repositoryRoot,
        "apps/yichen-desktop-ui/src/platform/private-tool-composition-runtime.js",
      ),
    )
      .split(sep)
      .join("/");
    await writeFile(
      resolve(data.frontend, "private-tool-worker.ts"),
      `import { createPrivateToolCompositionRuntime } from ${JSON.stringify(framework)}; export const echo = () => createPrivateToolCompositionRuntime(null);`,
    );
    await assert.rejects(
      buildPrivateToolWorkers({
        output: data.output,
        packageRoot: data.packageRoot,
      }),
      /absolute|public|main|outside|escapes/iu,
    );
    await writeFile(
      resolve(data.frontend, "private-tool-worker.ts"),
      entrySource,
    );
    await writeFile(
      resolve(data.packageRoot, "component.json"),
      JSON.stringify({
        ...data.manifest,
        content: {
          ...data.manifest.content,
          render_targets: [
            {
              render_target_id: "target.main",
              kind: "host_builtin",
              renderer_id: "Renderer",
            },
          ],
        },
      }),
    );
    await assert.rejects(
      buildPrivateToolWorkers({
        output: data.output,
        packageRoot: data.packageRoot,
      }),
      /trusted_local_bundle|renderer ids|render targets/iu,
    );
  } finally {
    await data.cleanup();
  }
});
