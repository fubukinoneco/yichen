import assert from "node:assert/strict";
import { mkdtemp, readFile, rm } from "node:fs/promises";
import { tmpdir } from "node:os";
import { dirname, join, resolve, sep } from "node:path";
import { createRequire } from "node:module";
import test from "node:test";

import { build } from "esbuild";

import {
  componentCssTextPlugin,
  createBuildOptions,
  resolveFrontendEntryAssets,
  root,
} from "./config.mjs";

test("desktop v2 uses the production stylesheet entry without opening sibling paths", async () => {
  const sourceRoot = resolve(root, "apps/yichen-desktop-ui/src/design");
  const options = {
    bundle: true, write: false, format: "esm", platform: "browser",
    plugins: [componentCssTextPlugin()], logLevel: "silent",
  };
  const result = await build({
    ...options,
    stdin: {
      contents: 'export { default } from "./desktop-v2.css?inline";',
      resolveDir: sourceRoot, loader: "ts",
    },
  });
  const loaded = await import(`data:text/javascript,${encodeURIComponent(result.outputFiles[0].text)}`);
  assert.equal(loaded.default, await readFile(resolve(sourceRoot, "desktop-v2.css"), "utf8"));
  await build({
    ...options,
    entryPoints: [resolve(sourceRoot, "application-style.ts")],
    external: ["react"],
  });
  for (const specifier of ["./unregistered.css?inline", "../design-other/desktop-v2.css?inline"]) {
    await assert.rejects(build({
      ...options,
      stdin: { contents: `export { default } from ${JSON.stringify(specifier)};`, resolveDir: sourceRoot, loader: "ts" },
    }), /Inline lazy CSS escapes component, standard-tool, and fixed-module roots/u);
  }
});

test("Beichen extension shell CSS is exact-registered without admitting other paths", async () => {
  const sourceRoot = resolve(root, "apps/yichen-desktop-ui/src/speech");
  const cssPath = resolve(sourceRoot, "beichen-extension.css");
  const options = {
    stdin: {
      contents: 'export { default } from "./beichen-extension.css?inline";',
      resolveDir: sourceRoot,
      sourcefile: "beichen-extension-inline.ts",
      loader: "ts",
    },
    bundle: true,
    write: false,
    format: "esm",
    platform: "browser",
    metafile: true,
    plugins: [componentCssTextPlugin()],
    logLevel: "silent",
  };
  const result = await build(options);
  assert.ok(
    Object.keys(result.metafile.inputs).some(
      (path) => path.replaceAll("\\", "/") ===
        `yichen-shell-css-text:${cssPath.replaceAll("\\", "/")}`,
    ),
  );
  const loaded = await import(
    `data:text/javascript,${encodeURIComponent(result.outputFiles[0].text)}`
  );
  assert.equal(loaded.default, await readFile(cssPath, "utf8"));

  for (const specifier of [
    "./beichen-extension-unregistered.css?inline",
    "../speech-other/beichen-extension.css?inline",
    "../speech/../../unregistered.css?inline",
  ]) {
    await assert.rejects(
      build({
        ...options,
        stdin: {
          ...options.stdin,
          contents: `export { default } from ${JSON.stringify(specifier)};`,
        },
      }),
      /Inline lazy CSS escapes component, standard-tool, and fixed-module roots/u,
    );
  }
});

test("chat browser CSS is registered for the real authenticated entry without admitting neighbors", async () => {
  const sourceRoot = resolve(root, "apps/yichen-desktop-ui/src/components/browser");
  const options = {
    bundle: true,
    write: false,
    format: "esm",
    platform: "browser",
    plugins: [componentCssTextPlugin()],
    logLevel: "silent",
  };
  const cssPath = resolve(sourceRoot, "chat-browser-workspace.css");
  const result = await build({
    ...options,
    stdin: {
      contents: 'export { default } from "./chat-browser-workspace.css?inline";',
      resolveDir: sourceRoot,
      loader: "ts",
    },
  });
  const loaded = await import(`data:text/javascript,${encodeURIComponent(result.outputFiles[0].text)}`);
  assert.equal(loaded.default, await readFile(cssPath, "utf8"));
  await build({
    ...options,
    entryPoints: [resolve(root, "apps/yichen-desktop-ui/src/ui/authenticated-desktop-style.ts")],
    external: ["react"],
  });
  for (const specifier of ["./unregistered.css?inline", "../browser-other/chat-browser-workspace.css?inline"]) {
    await assert.rejects(build({
      ...options,
      stdin: {
        contents: `export { default } from ${JSON.stringify(specifier)};`,
        resolveDir: sourceRoot,
        loader: "ts",
      },
    }), /Inline lazy CSS escapes component, standard-tool, and fixed-module roots/u);
  }
});

test("shared native CSS is exact-registered without admitting native UI neighbors", async () => {
  const sourceRoot = resolve(root, "core/beichen_hub/native_ui");
  const options = {
    stdin: {
      contents: 'export { default } from "./avatar-crop.css?inline";',
      resolveDir: sourceRoot,
      sourcefile: "avatar-crop-inline.ts",
      loader: "ts",
    },
    bundle: true,
    write: false,
    format: "esm",
    platform: "browser",
    plugins: [componentCssTextPlugin()],
    logLevel: "silent",
  };
  for (const name of ["avatar-crop.css", "settings-foundation.css"]) {
    const result = await build({ ...options, stdin: { ...options.stdin, contents: `export { default } from "./${name}?inline";` } });
    const loaded = await import(`data:text/javascript,${encodeURIComponent(result.outputFiles[0].text)}`);
    assert.equal(loaded.default, await readFile(resolve(sourceRoot, name), "utf8"));
  }
  for (const specifier of ["./components.css?inline", "../native_ui-other/avatar-crop.css?inline"]) {
    await assert.rejects(build({
      ...options,
      stdin: { ...options.stdin, contents: `export { default } from ${JSON.stringify(specifier)};` },
    }), /Inline lazy CSS escapes component, standard-tool, and fixed-module roots/u);
  }
});

test("release main entry is content addressed and emits a metafile", async () => {
  const outputRoot = await mkdtemp(join(tmpdir(), "yichen-frontend-config-"));
  try {
    const options = await createBuildOptions(outputRoot, {
      production: true,
      entryPointNames: ["main"],
      entryNames: "[name]-[hash]",
      metafile: true,
    });

    assert.deepEqual(Object.keys(options.entryPoints), ["main"]);
    assert.equal(options.entryNames, "[name]-[hash]");
    assert.equal(options.metafile, true);
  } finally {
    await rm(outputRoot, { recursive: true, force: true });
  }
});

test("frontend index assets are selected from the main entry metafile", () => {
  const outputRoot = resolve(root, "build/yichen-desktop-ui");
  const assets = resolveFrontendEntryAssets(outputRoot, {
    outputs: {
      "build/yichen-desktop-ui/assets/main-ABC123.js": {
        entryPoint: "apps/yichen-desktop-ui/src/main.tsx",
        cssBundle: "build/yichen-desktop-ui/assets/main-XYZ789.css",
      },
      "build/yichen-desktop-ui/assets/mobi-worker.js": {
        entryPoint:
          "apps/yichen-desktop-ui/src/tools/document-reader/mobi-reader-worker.ts",
      },
    },
  });

  assert.deepEqual(assets, {
    script: "./assets/main-ABC123.js",
    style: "./assets/main-XYZ789.css",
  });
});

test("frontend index rejects a main entry outside the build root", () => {
  const outputRoot = resolve(root, "build/yichen-desktop-ui");
  assert.throws(
    () =>
      resolveFrontendEntryAssets(outputRoot, {
        outputs: {
          "build/escaped-main.js": {
            entryPoint: "apps/yichen-desktop-ui/src/main.tsx",
            cssBundle: "build/escaped-main.css",
          },
        },
      }),
    /escaped its build root/u,
  );
});

test("production build uses one resolved workspace copy of each React package", async () => {
  const outputRoot = await mkdtemp(
    join(tmpdir(), "yichen-frontend-react-resolution-"),
  );
  try {
    const result = await build(
      await createBuildOptions(outputRoot, {
        production: true,
        entryPointNames: ["main"],
        entryNames: "[name]-[hash]",
        metafile: true,
      }),
    );
    const reactInputs = Object.keys(result.metafile.inputs)
      .map((path) => path.replaceAll("\\", "/"))
      .filter((path) =>
        /(^|\/)node_modules\/(?:\.pnpm\/[^/]+\/node_modules\/)?react(?:-dom)?\//u.test(
          path,
        ),
      );

    const requireDependency = createRequire(resolve(root, "apps/yichen-desktop-ui/package.json"));
    const reactRoot = dirname(requireDependency.resolve("react/package.json"));
    const domRoot = dirname(requireDependency.resolve("react-dom/package.json"));
    const absoluteInputs = reactInputs.map((path) => resolve(root, path));
    assert.ok(absoluteInputs.includes(resolve(reactRoot, "index.js")));
    assert.ok(absoluteInputs.includes(resolve(reactRoot, "jsx-runtime.js")));
    assert.ok(absoluteInputs.includes(resolve(domRoot, "client.js")));
    assert.deepEqual(
      absoluteInputs.filter(
        (path) => !path.startsWith(`${reactRoot}${sep}`) && !path.startsWith(`${domRoot}${sep}`),
      ),
      [],
    );
  } finally {
    await rm(outputRoot, { recursive: true, force: true });
  }
});
