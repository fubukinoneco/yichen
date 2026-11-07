import { build, context } from "esbuild";
import { copyFile, cp, mkdir } from "node:fs/promises";
import { fileURLToPath } from "node:url";
import path from "node:path";
import { pixelCssTextPlugin } from "./pixel-css-plugin.mjs";
import { buildComponentAuthorAssets } from "../../../tools/frontend/build-component-author-assets.mjs";

const root = path.dirname(fileURLToPath(import.meta.url));
const output = path.join(root, "dist");
await mkdir(path.join(output, "assets"), { recursive: true });
await copyFile(path.join(root, "index.html"), path.join(output, "index.html"));
for (const directory of ["art-v3", "characters"]) {
  await cp(path.resolve(root, "../../yichen-desktop-ui/public/pixel-room/v3", directory),
    path.join(output, "pixel-room/v3", directory), { recursive: true });
}
const options = {
  entryPoints: [path.join(root, "src/main.tsx")], outfile: path.join(output, "assets/main.js"),
  bundle: true, format: "esm", target: ["chrome105", "safari16", "firefox115"],
  jsx: "automatic", sourcemap: false, minify: !process.argv.includes("--dev"),
  plugins: [pixelCssTextPlugin()],
  define: { "process.env.NODE_ENV": JSON.stringify(process.argv.includes("--dev") ? "development" : "production") },
};
await buildComponentAuthorAssets({ output, development: process.argv.includes("--dev") });
if (process.argv.includes("--dev")) {
  const server = await context(options);
  await server.watch();
  const bound = await server.serve({ host: "127.0.0.1", port: 1431, servedir: output });
  process.stdout.write(`Remote client frontend http://${bound.hosts[0]}:${bound.port}\n`);
} else { await build(options); }
