import { readFile } from "node:fs/promises";
import { dirname, isAbsolute, relative, resolve, sep } from "node:path";
import { fileURLToPath } from "node:url";

const ownedRoot = fileURLToPath(new URL("../../yichen-desktop-ui/src/modules/pixel-room/", import.meta.url));

/** Reuse the original pixel styles, with the same fixed-module path boundary. */
export function pixelCssTextPlugin() {
  return { name: "remote-client-pixel-css", setup(build) {
    build.onResolve({ filter: /\.css\?inline$/ }, (args) => {
      const file = resolve(args.resolveDir, args.path.slice(0, -"?inline".length));
      const child = relative(ownedRoot, file);
      if (!child || child === ".." || child.startsWith(`..${sep}`) || isAbsolute(child))
        return { errors: [{ text: "Inline pixel stylesheet is outside its owned module." }] };
      return { path: file, namespace: "remote-client-pixel-css" };
    });
    build.onLoad({ filter: /.*/, namespace: "remote-client-pixel-css" }, async (args) => ({
      contents: `export default ${JSON.stringify(await readFile(args.path, "utf8"))};`,
      loader: "js", resolveDir: dirname(args.path),
    }));
  } };
}
