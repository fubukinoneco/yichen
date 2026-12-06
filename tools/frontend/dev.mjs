import { rm } from "node:fs/promises";
import { resolve } from "node:path";

import { context } from "esbuild";

import { createBuildOptions, root, writeFrontendIndex } from "./config.mjs";
import { acquireFrontendOutputLock } from "./stable-build-output.mjs";

const outputRoot = resolve(root, "build/yichen-desktop-ui");
const port = Number.parseInt(process.env.YICHEN_FRONTEND_PORT ?? "1420", 10);
const outputLock = await acquireFrontendOutputLock(outputRoot);
let buildContext;
try {
  await rm(outputRoot, { recursive: true, force: true });
  buildContext = await context(
    await createBuildOptions(outputRoot, { production: false }),
  );

  await writeFrontendIndex(outputRoot);
  await buildContext.watch();
  const server = await buildContext.serve({
    host: "127.0.0.1",
    port,
    servedir: outputRoot,
  });

  console.log(`YiChen frontend dev server: http://127.0.0.1:${server.port}`);

  process.once("SIGINT", shutdown);
  process.once("SIGTERM", shutdown);
} catch (error) {
  try {
    await buildContext?.dispose();
  } finally {
    await outputLock.release();
  }
  throw error;
}

let shuttingDown = false;
async function shutdown() {
  if (shuttingDown) return;
  shuttingDown = true;
  try {
    await buildContext.dispose();
  } finally {
    await outputLock.release();
  }
  process.exit(0);
}
