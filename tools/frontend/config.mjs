import { access, cp, mkdir, readFile, writeFile } from "node:fs/promises";
import { createRequire } from "node:module";
import { dirname, isAbsolute, relative, resolve, sep } from "node:path";
import { build as esbuild } from "esbuild";
import { createCanvasEditorWorkerAssetsPlugin } from "./canvas-editor-worker-assets.mjs";

export const root = resolve(import.meta.dirname, "../..");
export const appRoot = resolve(root, "apps/yichen-desktop-ui");
const dependencyRequire = createRequire(resolve(appRoot, "package.json"));
const publicRoot = resolve(appRoot, "public");
const componentSystemRoot = resolve(root, "components/system");
const standardToolRoot = resolve(appRoot, "src/tools");
const officeVendorCssSpecifiers = new Set([
  "@univerjs/preset-sheets-core/lib/index.css",
  "@univerjs/preset-sheets-filter/lib/index.css",
  "@univerjs/preset-sheets-sort/lib/index.css",
]);
const fixedModuleStyleRoots = [
  resolve(appRoot, "src/modules/planning"),
  resolve(appRoot, "src/components/profile"),
  resolve(appRoot, "src/modules/pixel-room"),
];
const inlineShellStyleFiles = new Set(
  [
    "src/design/tokens.css",
    "src/design/desktop-v2.css",
    "src/styles.css",
    "src/components/browser/browser-window-view.css",
    "src/components/browser/chat-browser-workspace.css",
    "src/components/forum/remote-forum-view.css",
    "src/components/resources/resource-manager-view.css",
    "src/components/resources/resource-pipeline-view.css",
    "src/components/server/server-control-view.css",
    "src/components/server/server-network-firewall-view.css",
    "src/components/server/server-network-view.css",
    "src/components/settings/capability-registry-view.css",
    "src/components/settings/visual-customization-settings.css",
    "src/components/workspaces/workspace-management-view.css",
    "src/speech/beichen-extension.css",
    "src/modules/conversation/conversation-surface.css",
    "src/modules/conversation/design/design-window.css",
    "src/modules/conversation/design/design-canvas.css",
    "src/modules/conversation/design/design-chat.css",
    "src/modules/conversation/design/design-settings.css",
    "src/modules/conversation/design/design-video.css",
    "src/modules/conversation/interactive-schedules.css",
    "src/modules/pixel-room/pixel-room-workspace-surface.css",
  ].map((path) => resolve(appRoot, path)),
);
inlineShellStyleFiles.add(resolve(root, "core/beichen_hub/native_ui/avatar-crop.css"));
inlineShellStyleFiles.add(resolve(root, "core/beichen_hub/native_ui/settings-foundation.css"));

function isWithinRoot(path, allowedRoot) {
  const child = relative(allowedRoot, path);
  return (
    child !== "" &&
    child !== ".." &&
    !child.startsWith(`..${sep}`) &&
    !isAbsolute(child)
  );
}

export function componentCssTextPlugin() {
  return {
    name: "yichen-component-css-text",
    setup(build) {
      build.onResolve({ filter: /\.css\?inline$/ }, (args) => {
        const sourcePath = args.path.slice(0, -"?inline".length);
        const officeVendor = officeVendorCssSpecifiers.has(sourcePath);
        const resolvedPath = officeVendor
          ? dependencyRequire.resolve(sourcePath)
          : resolve(args.resolveDir, sourcePath);
        const componentOwned =
          isWithinRoot(resolvedPath, componentSystemRoot) ||
          isWithinRoot(resolvedPath, standardToolRoot);
        if (
          !componentOwned &&
          !officeVendor &&
          !inlineShellStyleFiles.has(resolvedPath) &&
          !fixedModuleStyleRoots.some((allowedRoot) =>
            isWithinRoot(resolvedPath, allowedRoot),
          )
        ) {
          return {
            errors: [
              {
                text: `Inline lazy CSS escapes component, standard-tool, and fixed-module roots: ${resolvedPath}`,
              },
            ],
          };
        }
        return {
          namespace: officeVendor
            ? "yichen-office-vendor-css-text"
            : componentOwned
              ? "yichen-component-css-text"
              : "yichen-shell-css-text",
          path: resolvedPath,
        };
      });
      for (const namespace of [
        "yichen-component-css-text",
        "yichen-shell-css-text",
        "yichen-office-vendor-css-text",
      ]) {
        build.onLoad({ filter: /.*/, namespace }, async (args) => {
          let cssText = await readFile(args.path, "utf8");
          if (namespace === "yichen-office-vendor-css-text") {
            const parsed = await esbuild({
              stdin: {
                contents: cssText,
                loader: "css",
                resolveDir: dirname(args.path),
              },
              bundle: true,
              write: false,
              logLevel: "silent",
              plugins: [
                {
                  name: "offline-office-vendor-resources",
                  setup(cssBuild) {
                    cssBuild.onResolve({ filter: /.*/ }, (resource) => {
                      // Univer 1.2.0 ships this unused Tailwind example utility.
                      if (
                        resource.kind === "url-token" &&
                        resource.path === "https://example.com/a-b.svg"
                      )
                        return { path: "data:,", external: true };
                      return {
                        errors: [
                          {
                            text: `Unregistered Office stylesheet resource is not allowed: ${resource.path}`,
                          },
                        ],
                      };
                    });
                  },
                },
              ],
            });
            cssText = parsed.outputFiles[0].text;
          }
          return {
            contents: `export default ${JSON.stringify(cssText)};`,
            loader: "js",
            resolveDir: dirname(args.path),
          };
        });
      }
    },
  };
}

export function publicAssetUrlPlugin() {
  return {
    name: "yichen-public-asset-url",
    setup(buildContext) {
      buildContext.onResolve({ filter: /^\// }, async (args) => {
        if (args.kind !== "url-token") return undefined;
        const assetUrl = args.path.replace(/[?#].*$/u, "");
        const assetPath = resolve(publicRoot, `.${assetUrl}`);
        if (!isWithinRoot(assetPath, publicRoot)) {
          return {
            errors: [
              { text: `Public asset URL escapes public root: ${args.path}` },
            ],
          };
        }
        try {
          await access(assetPath);
        } catch {
          return {
            errors: [{ text: `Public asset URL does not exist: ${args.path}` }],
          };
        }
        return { path: args.path, external: true };
      });
    },
  };
}

export async function createBuildOptions(
  outputRoot,
  {
    production,
    entryPointNames = [
      "main",
      "mobi-worker",
      "xlsx-worker",
      "html-vm-worker",
      "office-exchange-worker",
      "office-writeback-worker",
    ],
    entryNames = "[name]",
    splitting = true,
    metafile = false,
  },
) {
  const packageJson = JSON.parse(
    await readFile(resolve(appRoot, "package.json"), "utf8"),
  );
  const availableEntryPoints = {
    main: resolve(appRoot, "src/main.tsx"),
    "html-vm-worker": resolve(appRoot, "src/ai/expression/html-vm-worker.ts"),
    "mobi-worker": resolve(
      appRoot,
      "src/tools/document-reader/mobi-reader-worker.ts",
    ),
    "xlsx-worker": resolve(
      appRoot,
      "src/tools/document-reader/xlsx-reader-worker.ts",
    ),
    "office-exchange-worker": resolve(
      appRoot,
      "src/tools/office/exchange/worker.ts",
    ),
    "office-writeback-worker": resolve(
      appRoot,
      "src/tools/office/writeback/worker.ts",
    ),
  };
  const entryPoints = Object.fromEntries(
    entryPointNames.map((name) => {
      const entryPoint = availableEntryPoints[name];
      if (entryPoint === undefined) {
        throw new Error(`Unknown frontend entry point: ${name}`);
      }
      return [name, entryPoint];
    }),
  );
  await mkdir(resolve(outputRoot, "assets"), { recursive: true });
  return {
    entryPoints,
    bundle: true,
    splitting,
    outdir: resolve(outputRoot, "assets"),
    entryNames,
    chunkNames: "chunks/[name]-[hash]",
    format: "esm",
    platform: "browser",
    target: ["chrome105"],
    jsx: "automatic",
    loader: { ".png": "dataurl" },
    alias: {
      react: dirname(dependencyRequire.resolve("react/package.json")),
      "react-dom": dirname(dependencyRequire.resolve("react-dom/package.json")),
    },
    sourcemap: true,
    minify: production,
    define: {
      __YICHEN_UI_VERSION__: JSON.stringify(packageJson.version),
      "process.env.NODE_ENV": production ? '"production"' : '"development"',
    },
    plugins: [
      htmlGuestPlugin(),
      componentCssTextPlugin(),
      publicAssetUrlPlugin(),
      createCanvasEditorWorkerAssetsPlugin({ outputRoot }),
    ],
    logLevel: "info",
    metafile,
  };
}

export async function writeFrontendIndex(outputRoot, metafile = null) {
  const sourceHtml = await readFile(resolve(appRoot, "index.html"), "utf8");
  const entryAssets =
    metafile === null
      ? {
          script: "./assets/main.js",
          style: "./assets/main.css",
        }
      : resolveFrontendEntryAssets(outputRoot, metafile);
  const builtHtml = sourceHtml
    .replace("/src/main.tsx", entryAssets.script)
    .replace(
      "</head>",
      `    <link rel="stylesheet" href="${entryAssets.style}" />\n  </head>`,
    );
  await writeFile(resolve(outputRoot, "index.html"), builtHtml, "utf8");
  await cp(resolve(appRoot, "public"), outputRoot, {
    recursive: true,
    force: true,
  });
  await cp(
    dependencyRequire.resolve("pdfjs-dist/legacy/build/pdf.worker.mjs"),
    resolve(outputRoot, "assets/pdf.worker.mjs"),
    { force: true },
  );
}

// Guest code is data for QuickJS, never an executable entry in the WebView.
function htmlGuestPlugin() {
  const guest = resolve(appRoot, "src/ai/expression/html-vm-guest.js");
  return { name: "html-guest", setup(builder) {
    // The single-file distribution also contains a Node-only branch.
    // Never resolve its filesystem dependency to a browser or Tauri shim.
    builder.onResolve({ filter: /^fs$/ }, ({ importer }) =>
      importer === dependencyRequire.resolve("@jitl/quickjs-singlefile-cjs-release-sync")
        ? { path: "fs", namespace: "html-no-node" } : undefined);
    builder.onLoad({ filter: /^fs$/, namespace: "html-no-node" }, () => ({
      contents: 'throw new Error("Node is unavailable in the HTML interpreter")',
    }));
    builder.onLoad({ filter: /html-vm-worker\.ts$/ }, async ({ path }) => {
      const result = await esbuild({
        entryPoints: [guest], write: false, bundle: true, platform: "browser",
        target: "es2022", format: "iife", minify: true, legalComments: "eof",
      });
      const code = JSON.stringify(result.outputFiles[0].text);
      return { loader: "ts", watchFiles: [guest, resolve(dirname(guest), "html-vm-guest-builtins.js")],
        contents: `const __YICHEN_GUEST_SOURCE__=${code};\n${await readFile(path, "utf8")}` };
    });
  } };
}

export function resolveFrontendEntryAssets(outputRoot, metafile) {
  const mainEntry = resolve(appRoot, "src/main.tsx");
  const output = Object.entries(metafile.outputs).find(
    ([outputPath, metadata]) =>
      metadata.entryPoint !== undefined &&
      resolve(metadata.entryPoint) === mainEntry &&
      outputPath.endsWith(".js"),
  );
  if (output === undefined) {
    throw new Error("Frontend build did not produce the main JavaScript entry");
  }
  const [scriptPath, metadata] = output;
  if (metadata.cssBundle === undefined) {
    throw new Error("Frontend build did not produce the main stylesheet");
  }
  return {
    script: frontendAssetReference(outputRoot, scriptPath),
    style: frontendAssetReference(outputRoot, metadata.cssBundle),
  };
}

function frontendAssetReference(outputRoot, outputPath) {
  const absoluteOutput = isAbsolute(outputPath)
    ? resolve(outputPath)
    : resolve(root, outputPath);
  const child = relative(outputRoot, absoluteOutput);
  if (
    child === "" ||
    child === ".." ||
    child.startsWith(`..${sep}`) ||
    isAbsolute(child)
  ) {
    throw new Error(`Frontend output escaped its build root: ${outputPath}`);
  }
  return `./${child.split(sep).join("/")}`;
}
