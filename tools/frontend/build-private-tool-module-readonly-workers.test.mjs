import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import { mkdir, mkdtemp, readFile, writeFile } from "node:fs/promises";
import { resolve } from "node:path";
import test from "node:test";
import {
  buildPrivateToolWorkers,
  validateModuleReadonlyWorkerDeclaration,
} from "./build-private-tool-workers.mjs";
import { repositoryRoot } from "./generate-component-renderers.mjs";

const owner = "fixture.module";
const binding = {
  package_id: "fixture.tools",
  package_version: 1,
  handler_ref: "fixture.read",
  host_operation: "fixture.read",
  export_name: "read",
};
const declaration = () => ({
  schema_version: 1,
  module_id: owner,
  modules: [
    {
      module_ref: `${owner}.readonly`,
      entry: "frontend/input.ts",
      exports: [binding],
    },
  ],
});
const sha = (bytes) => createHash("sha256").update(bytes).digest("hex");
async function fixture() {
  const base = resolve(
    repositoryRoot,
    ".validation/module-readonly-workers-20261028-a01",
  );
  await mkdir(base, { recursive: true });
  const root = await mkdtemp(resolve(base, "build-fixture-"));
  const systemRoot = resolve(root, "components"),
    moduleRoot = resolve(root, "modules");
  const frontend = resolve(moduleRoot, owner, "frontend");
  await mkdir(systemRoot);
  await mkdir(frontend, { recursive: true });
  await writeFile(
    resolve(frontend, "tool-workers.json"),
    JSON.stringify(declaration()),
  );
  await writeFile(
    resolve(frontend, "input.ts"),
    "export const read = async context => ({ status: 'succeeded', disposition: 'read', retryable: false, retry_after_unix_ms: null, result: await context.describeInput('input'), error: null });",
  );
  return {
    root,
    systemRoot,
    moduleRoot,
    frontend,
    output: resolve(root, "dist"),
  };
}

test("Module declarations have real Module identity and reject Component aliases or loose metadata", () => {
  assert.equal(
    validateModuleReadonlyWorkerDeclaration(declaration(), owner).module_id,
    owner,
  );
  for (const mutate of [
    (value) => {
      value.component_id = value.module_id;
      delete value.module_id;
    },
    (value) => {
      value.module_id = "other.module";
    },
    (value) => {
      value.modules[0].module_ref = "other.module.tools";
    },
    (value) => {
      value.modules[0].entry = "../outside.ts";
    },
    (value) => {
      value.modules[0].exports.push({ ...binding });
    },
    (value) => {
      value.modules[0].trusted = true;
    },
  ]) {
    const value = declaration();
    mutate(value);
    assert.throws(
      () => validateModuleReadonlyWorkerDeclaration(value, owner),
      /private tool workers/u,
    );
  }
});

test("the same compiler emits a separate Module catalog and exact hashed templates without a Component manifest", async () => {
  const data = await fixture();
  const { catalog, moduleReadonlyCatalog } =
    await buildPrivateToolWorkers(data);
  assert.equal(catalog.runtime_version, "private-tool-classic-worker-v1");
  assert.equal(catalog.modules.length, 0);
  assert.equal(
    moduleReadonlyCatalog.runtime_version,
    "private-tool-module-readonly-classic-worker-v1",
  );
  assert.equal(moduleReadonlyCatalog.modules.length, 1);
  const item = moduleReadonlyCatalog.modules[0];
  assert.equal(item.module_id, owner);
  assert.ok(!Object.hasOwn(item, "component_id"));
  const bytes = await readFile(resolve(data.output, item.worker_path));
  const prefix = await readFile(
    resolve(data.output, moduleReadonlyCatalog.bootstrap_prefix.path),
  );
  const suffix = await readFile(
    resolve(data.output, moduleReadonlyCatalog.bootstrap_suffix.path),
  );
  assert.equal(item.worker_sha256, sha(bytes));
  assert.equal(item.size_bytes, bytes.length);
  assert.equal(
    item.source_graph_sha256,
    sha(JSON.stringify(item.source_files)),
  );
  assert.ok(bytes.subarray(0, prefix.length).equals(prefix));
  assert.ok(bytes.subarray(-suffix.length).equals(suffix));
  assert.equal(item.source_files.length, 1);
  await assert.rejects(
    readFile(resolve(data.moduleRoot, owner, "component.json")),
    { code: "ENOENT" },
  );
  const path = "apps/yichen-desktop-ui/src/platform/";
  const legacy = await readFile(
    resolve(
      repositoryRoot,
      path,
      "private-tool-worker-bootstrap-prefix.js.txt",
    ),
    "utf8",
  );
  const readonly = await readFile(
    resolve(
      repositoryRoot,
      path,
      "private-tool-module-readonly-bootstrap-prefix.js.txt",
    ),
    "utf8",
  );
  assert.equal(
    readonly.slice(readonly.indexOf("  function hardenAmbientGlobals()")),
    legacy.slice(legacy.indexOf("  function hardenAmbientGlobals()")),
    "Module ambient hardening is byte-for-byte the v1 algorithm",
  );
  assert.ok(
    (
      await readFile(resolve(data.output, catalog.bootstrap_prefix.path))
    ).equals(Buffer.from(legacy)),
  );
  const second = await buildPrivateToolWorkers(data);
  assert.deepEqual(
    second.moduleReadonlyCatalog,
    moduleReadonlyCatalog,
    "same inputs remain deterministic",
  );
});

test("Module source closure rejects runtime loading, Component SDKs and imports outside its native source root", async () => {
  const data = await fixture();
  for (const source of [
    'export const read = () => import("./later.js");',
    'import { invoke } from "@tauri-apps/api/core"; export const read = () => invoke("unsafe");',
    'import { userDataDocumentSha256 } from "@yichen/component-standard-tools/component-user-data"; export const read = () => userDataDocumentSha256(null);',
    'import { secret } from "../../outside.js"; export const read = () => secret;',
  ]) {
    await writeFile(resolve(data.frontend, "input.ts"), source);
    await assert.rejects(
      buildPrivateToolWorkers(data),
      /runtime module loading|relative runtime imports|SDK|imports must stay|source escapes|Could not resolve/u,
    );
  }
  await assert.rejects(
    buildPrivateToolWorkers({
      output: data.output,
      packageRoot: data.root,
      moduleRoot: data.moduleRoot,
    }),
    /mutually exclusive/u,
  );
});

test("the actual ModStore Module closes only its four input handlers and never enters Component discovery", async () => {
  const data = await fixture();
  const built = await buildPrivateToolWorkers({
    output: resolve(data.root, "modstore-dist"),
    systemRoot: data.systemRoot,
    moduleRoot: resolve(repositoryRoot, "tool_packages/modules"),
  });
  assert.equal(built.catalog.modules.length, 0);
  const item = built.moduleReadonlyCatalog.modules.find(
    (item) => item.module_id === "yichen.modstore",
  );
  assert.ok(item);
  assert.equal(item.module_ref, "yichen.modstore.review_inputs");
  assert.deepEqual(
    item.exports.map((item) => item.handler_ref),
    [
      "modstore.review.describe",
      "modstore.review.list_members",
      "modstore.review.read_member",
      "modstore.review.read_handbook",
    ],
  );
  assert.equal(item.source_files.length, 1);
  assert.equal(
    item.source_files[0].path,
    "tool_packages/modules/yichen.modstore/frontend/review-input-worker.ts",
  );
});
