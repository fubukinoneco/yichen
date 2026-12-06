import assert from "node:assert/strict";
import { resolve } from "node:path";
import test from "node:test";
import { build } from "esbuild";
import {
  assertComponentRealmInputs,
  componentRealmToolAliases,
} from "../../../tools/frontend/build-component-author-assets.mjs";

test("author realm keeps its original provider and never falls back to native private tools", async () => {
  const root = resolve(import.meta.dirname, "../../..");
  const source = resolve(
    root,
    "apps/yichen-desktop-ui/src/tools/standard-tools/llm-workbench.ts",
  );
  const result = await build({
    stdin: {
      contents: `export { standardLlmWorkbenchTool } from ${JSON.stringify(source)};`,
      resolveDir: root,
      loader: "ts",
    },
    bundle: true,
    write: false,
    format: "esm",
    platform: "node",
    target: "es2022",
    metafile: true,
    plugins: [componentRealmToolAliases()],
  });
  assertComponentRealmInputs(result.metafile);
  assert.ok(
    Object.keys(result.metafile.inputs).some((input) =>
      input
        .replaceAll("\\", "/")
        .endsWith("/component-tools/workbench-runtime.ts"),
    ),
  );
  const module = await import(
    `data:text/javascript;base64,${Buffer.from(result.outputFiles[0].text).toString("base64")}`
  );
  const tool = module.standardLlmWorkbenchTool.forScope({
    componentId: "component.realm",
    instanceId: "instance.realm",
  });
  assert.equal(tool.privateTools, undefined);
  assert.equal(tool.subscribeReadiness, undefined);
  assert.deepEqual(Object.keys(tool).sort(), [
    "taskCancel",
    "taskGet",
    "taskList",
    "taskSubmit",
    "terminalReportAck",
    "terminalReportPull",
  ]);
  assert.throws(
    () =>
      tool.taskSubmit({
        caller_idempotency_key: "task.realm",
        goal: "Original task only",
        acceptance_contract: {
          summary: "Original result",
          criteria: ["Original provider"],
        },
      }),
    /component.tool_port_unbound/,
  );
});
