import { resolve } from "node:path";

import { build } from "esbuild";
import { buildPrivateToolWorkers } from "./build-private-tool-workers.mjs";
import { createBuildOptions, root, writeFrontendIndex } from "./config.mjs";
import { buildWithStableFrontendOutput } from "./stable-build-output.mjs";

const outputRoot = resolve(root, "build/yichen-desktop-ui");

await buildWithStableFrontendOutput(outputRoot, async (stagingRoot) => {
  await build(
    await createBuildOptions(stagingRoot, {
      production: true,
      entryPointNames: [
        "mobi-worker",
        "xlsx-worker",
        "html-vm-worker",
        "office-exchange-worker",
        "office-writeback-worker",
      ],
      splitting: false,
    }),
  );
  const result = await build(
    await createBuildOptions(stagingRoot, {
      production: true,
      entryPointNames: ["main"],
      entryNames: "[name]-[hash]",
      metafile: true,
    }),
  );
  await buildPrivateToolWorkers({ output: stagingRoot });
  await writeFrontendIndex(stagingRoot, result.metafile);
});
