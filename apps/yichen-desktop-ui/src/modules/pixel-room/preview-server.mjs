import { context } from "esbuild";
import { cp, mkdir, readFile } from "node:fs/promises";
import { resolve } from "node:path";

const moduleRoot = import.meta.dirname;
const root = resolve(moduleRoot, "../../../../..");
const output = resolve(root, ".tmp/pixel-room-preview");
await mkdir(output, { recursive: true });
await cp(resolve(moduleRoot, "preview.html"), resolve(output, "index.html"));
await cp(
  resolve(root, "apps/yichen-desktop-ui/public/pixel-room"),
  resolve(output, "pixel-room"),
  { recursive: true },
);
const builder = await context({
  entryPoints: [resolve(moduleRoot, "preview.tsx")],
  outfile: resolve(output, "preview.js"),
  bundle: true,
  format: "esm",
  platform: "browser",
  target: "chrome105",
  jsx: "automatic",
  plugins: [
    {
      name: "room-owned-css",
      setup(build) {
        build.onResolve({ filter: /\.css\?inline$/ }, (args) => ({
          path: resolve(args.resolveDir, args.path.slice(0, -7)),
          namespace: "room-css",
        }));
        build.onLoad({ filter: /.*/, namespace: "room-css" }, async (args) => ({
          contents: `export default ${JSON.stringify(await readFile(args.path, "utf8"))}`,
          loader: "js",
        }));
      },
    },
  ],
});
await builder.watch();
const server = await builder.serve({
  host: "127.0.0.1",
  port: Number(process.env.PIXEL_ROOM_PREVIEW_PORT ?? 1438),
  servedir: output,
});
console.log(`Pixel room preview: http://127.0.0.1:${server.port}`);
process.once("SIGINT", async () => {
  await builder.dispose();
  process.exit(0);
});
process.once("SIGTERM", async () => {
  await builder.dispose();
  process.exit(0);
});
