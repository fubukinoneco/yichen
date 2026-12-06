import assert from "node:assert/strict";
import { resolve } from "node:path";
import test from "node:test";
import { build } from "esbuild";
import {
  assertComponentRealmInputs,
  componentRealmDiagnosticsAlias,
  componentRealmToolAliases,
} from "./build-component-author-assets.mjs";
import { repositoryRoot } from "./generate-component-renderers.mjs";

async function authorGraph(entry) {
  return build({
    entryPoints: [resolve(repositoryRoot, entry)],
    absWorkingDir: repositoryRoot,
    bundle: true,
    write: false,
    metafile: true,
    format: "esm",
    platform: "browser",
    target: "chrome105",
    logLevel: "silent",
    plugins: [componentRealmDiagnosticsAlias(), componentRealmToolAliases()],
  });
}

test("private document scope bridge leaves the actual raw author LLM facade graph free of main runtime authority", async () => {
  const built = await authorGraph(
    "apps/yichen-desktop-ui/src/components/component-standard-tools/llm-workbench.ts",
  );
  assertComponentRealmInputs(built.metafile);
  const inputs = Object.keys(built.metafile.inputs).map((path) =>
    path.replaceAll("\\", "/"),
  );
  assert.ok(
    inputs.some((path) =>
      path.endsWith("tools/standard-tools/private-tool-document-host.ts"),
    ),
  );
  assert.ok(
    inputs.some((path) =>
      path.endsWith("component-tools/workbench-runtime.ts"),
    ),
  );
  assert.ok(!inputs.some((path) => path.includes("/platform/private-tool-")));
});

test("raw author graph still rejects a direct private main composition dependency", async () => {
  const built = await authorGraph(
    "apps/yichen-desktop-ui/src/platform/private-tool-composition-runtime.ts",
  );
  assert.throws(
    () => assertComponentRealmInputs(built.metafile),
    /main-realm dependency/u,
  );
});
