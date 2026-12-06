import assert from "node:assert/strict";
import { mkdir, mkdtemp, readFile, rm, writeFile } from "node:fs/promises";
import { dirname, relative, resolve } from "node:path";
import test from "node:test";

import {
  componentStyleMaxBytes,
  discoverAuthorRenderers,
  discoverModuleLifecycleDeclarations,
  generateAuthorRendererRegistry,
  generateModuleLifecycleRegistry,
  renderGeneratedModuleLifecycleSource,
  renderGeneratedSource,
  repositoryRoot,
  resolveRegularFileWithin,
  validateComponentHostApiSource,
  validateComponentStyleSource,
} from "./generate-component-renderers.mjs";

const TEST_TOOL_FEATURE_SLICES = Object.freeze({
  "yichen.annotation_store": ["annotation.records"],
  "yichen.collection": ["collection.list"],
  "yichen.component_user_data": [
    "user_data.atomic_replace",
    "user_data.delete",
    "user_data.list",
    "user_data.read",
  ],
  "yichen.document_io": ["document.import"],
  "yichen.document_reader": ["reader.lifecycle", "reader.open"],
  "yichen.workbench": [
    "llm.task.cancel", "llm.task.get", "llm.task.list", "llm.task.submit",
    "llm.task.terminal_report.ack", "llm.task.terminal_report.pull",
  ],
  "yichen.media_player": ["media.lifecycle"],
  "yichen.music": [
    "music.lyrics.parse",
    "music.lyrics.sync",
    "music.playback",
    "music.source.local",
    "music.source.network",
  ],
  "yichen.operation_feedback": ["feedback.error"],
  "yichen.system_file_picker": ["file_picker.files"],
  "yichen.spreadsheet_io": ["spreadsheet.export.xlsx"],
  "yichen.text_editor": ["text.plain"],
  "yichen.timed_text": ["timed_text.parse"],
  "yichen.video": [
    "video.danmaku.fetch",
    "video.danmaku.overlay",
    "video.danmaku.parse",
    "video.playback",
    "video.source.local",
    "video.source.network",
    "video.subtitle.overlay",
    "video.subtitle.parse",
  ],
});

async function withFixture(run) {
  const fixtureRoot = resolve(repositoryRoot, ".tmp");
  await mkdir(fixtureRoot, { recursive: true });
  const root = await mkdtemp(
    resolve(fixtureRoot, "yichen-component-renderers-"),
  );
  const systemRoot = resolve(root, "components/system");
  await mkdir(systemRoot, { recursive: true });
  try {
    await run({ root, systemRoot });
  } finally {
    await rm(root, { recursive: true, force: true });
  }
}

async function withModuleFixture(run) {
  const fixtureRoot = resolve(repositoryRoot, ".tmp");
  await mkdir(fixtureRoot, { recursive: true });
  const root = await mkdtemp(resolve(fixtureRoot, "yichen-modules-"));
  const moduleRoot = resolve(root, "modules");
  await mkdir(moduleRoot, { recursive: true });
  try {
    await run({ root, moduleRoot });
  } finally {
    await rm(root, { recursive: true, force: true });
  }
}

async function writeModuleLifecycle(
  moduleRoot,
  directoryName,
  {
    moduleId,
    aliases = [],
    windowKinds = [],
    executionOwner = "projection_leases",
    closeBehavior = "freeze_retain",
    inactiveDesktopBehavior = "freeze_retain",
    fixedWindow,
  },
) {
  const packageRoot = resolve(moduleRoot, directoryName);
  await mkdir(packageRoot, { recursive: true });
  await writeFile(
    resolve(packageRoot, "module.lifecycle.json"),
    JSON.stringify({
      manifest_version: 1,
      module_id: moduleId,
      aliases,
      window_kinds: windowKinds,
      display_name: moduleId,
      lifecycle: {
        execution_owner: executionOwner,
        close_behavior: closeBehavior,
        inactive_desktop_behavior: inactiveDesktopBehavior,
        minimized_behavior: "continue",
      },
      ...(fixedWindow === undefined ? {} : { fixed_window: fixedWindow }),
    }),
    "utf8",
  );
}

test("notebook module instance capabilities survive generation without changing legacy windows", async () => {
  await withModuleFixture(async ({ moduleRoot }) => {
    await writeModuleLifecycle(moduleRoot, "notebook", {
      moduleId: "system.notebook", executionOwner: "module", closeBehavior: "module_controlled", inactiveDesktopBehavior: "module_controlled",
      fixedWindow: { renderer_id: "notebook", title: "Notebook", min_width: 360, min_height: 260,
        instance_projection: { binding_kinds: ["library", "document", "source"], full_page: true,
          styles: ["read", "quick", "full"].map(id => ({ id, label: id, min_width: 320, min_height: 240 })) } },
    });
    const descriptors = await discoverModuleLifecycleDeclarations({ moduleRoot });
    assert.deepEqual(descriptors[0].fixedWindow.instanceProjection.styles.map(style => style.id), ["read", "quick", "full"]);
    const source = renderGeneratedModuleLifecycleSource(descriptors);
    assert.match(source, /instanceProjection: Object\.freeze/);
    assert.match(source, /fullPage: true/);
    assert.match(source, /bindingKinds: Object\.freeze/);
  });
});

test("instance projection declarations fail closed for legacy modules and duplicate styles", async () => {
  await withModuleFixture(async ({ moduleRoot }) => {
    const projection = { binding_kinds: ["document"], full_page: true,
      styles: [{ id: "read", label: "Read", min_width: 320, min_height: 240 }] };
    const descriptor = { moduleId: "system.legacy", fixedWindow: { renderer_id: "legacy", title: "Legacy", min_width: 360, min_height: 260, instance_projection: projection } };
    await writeModuleLifecycle(moduleRoot, "legacy", descriptor);
    await assert.rejects(discoverModuleLifecycleDeclarations({ moduleRoot }), /only supported by system\.notebook/);
    await writeModuleLifecycle(moduleRoot, "legacy", { ...descriptor, moduleId: "system.notebook", fixedWindow: { ...descriptor.fixedWindow, renderer_id: "notebook",
      instance_projection: { ...projection, styles: [...projection.styles, ...projection.styles] } } });
    await assert.rejects(discoverModuleLifecycleDeclarations({ moduleRoot }), /style ids must be unique/);
  });
});

test("multimedia declares only session bindings and its own display styles", async () => {
  await withModuleFixture(async ({ moduleRoot }) => {
    const descriptor = { moduleId: "system.multimedia", executionOwner: "module", closeBehavior: "module_controlled", inactiveDesktopBehavior: "module_controlled",
      fixedWindow: { renderer_id: "multimedia", title: "Media", min_width: 360, min_height: 160,
        instance_projection: { binding_kinds: ["session"], full_page: true,
          styles: ["page", "compact", "audio", "study"].map(id => ({ id, label: id, min_width: 360, min_height: 160 })) } } };
    await writeModuleLifecycle(moduleRoot, "multimedia", descriptor);
    const [module] = await discoverModuleLifecycleDeclarations({ moduleRoot });
    assert.deepEqual(module.fixedWindow.instanceProjection.bindingKinds, ["session"]);
    assert.equal(module.fixedWindow.instanceProjection.styles.length, 4);
    await writeModuleLifecycle(moduleRoot, "multimedia", { ...descriptor, fixedWindow: { ...descriptor.fixedWindow,
      instance_projection: { ...descriptor.fixedWindow.instance_projection, binding_kinds: ["source"] } } });
    await assert.rejects(discoverModuleLifecycleDeclarations({ moduleRoot }), /supported bindings/);
    await writeModuleLifecycle(moduleRoot, "multimedia", { ...descriptor, fixedWindow: { ...descriptor.fixedWindow,
      instance_projection: { ...descriptor.fixedWindow.instance_projection, styles: [{ id: "read", label: "Read", min_width: 360, min_height: 160 }] } } });
    await assert.rejects(discoverModuleLifecycleDeclarations({ moduleRoot }), /style.id/);
  });
});

async function writeComponent(
  systemRoot,
  componentId,
  rendererIds,
  entryIds,
  toolPackageIds = [],
  styleScope = `.${componentId.replaceAll("_", "-").replaceAll(".", "-")}`,
) {
  const componentRoot = resolve(systemRoot, componentId);
  await mkdir(resolve(componentRoot, "frontend"), { recursive: true });
  const renderTargets = rendererIds.map((rendererId) => ({
    render_target_id: rendererId,
    kind: "host_builtin",
    renderer_id: rendererId,
  }));
  await writeFile(
    resolve(componentRoot, "component.json"),
    JSON.stringify({
      manifest_version: 2,
      component_id: componentId,
      display_name: componentId,
      content: {
        style_scope: styleScope,
        render_targets: renderTargets,
        surfaces: [
          {
            surface_id: `${componentId}.surface.main`,
            render_target_id: rendererIds[0],
            tool_feature_slices: toolPackageIds.flatMap(
              (packageId) => TEST_TOOL_FEATURE_SLICES[packageId],
            ),
          },
        ],
        tool_requirements: toolPackageIds.map((packageId) => ({
          package_id: packageId,
          feature_slices: TEST_TOOL_FEATURE_SLICES[packageId],
        })),
      },
    }),
    "utf8",
  );
  const properties = entryIds
    .map(
      (rendererId) =>
        `  ${JSON.stringify(rendererId)}: async () => ({ default: () => <div className=${JSON.stringify(
          styleScope.slice(1),
        )} /> }),`,
    )
    .join("\n");
  await writeFile(
    resolve(componentRoot, "frontend/index.tsx"),
    `export const componentRenderers = {\n${properties}\n};\n`,
    "utf8",
  );
  await writeFile(
    resolve(componentRoot, "frontend/component.css"),
    `${styleScope} {\n  display: block;\n  background: transparent;\n  color: inherit;\n}\n`,
    "utf8",
  );
}

function publicHostApiSpecifier(sourcePath) {
  const hostApiPath = resolve(
    repositoryRoot,
    "apps/yichen-desktop-ui/src/components/component-host-api.js",
  );
  let specifier = relative(dirname(sourcePath), hostApiPath).replaceAll(
    "\\",
    "/",
  );
  if (!specifier.startsWith(".")) specifier = `./${specifier}`;
  return specifier;
}

function publicStandardToolSpecifier(sourcePath, moduleName) {
  const modulePath = resolve(
    repositoryRoot,
    `apps/yichen-desktop-ui/src/components/component-standard-tools/${moduleName}.js`,
  );
  let specifier = relative(dirname(sourcePath), modulePath).replaceAll(
    "\\",
    "/",
  );
  if (!specifier.startsWith(".")) specifier = `./${specifier}`;
  return specifier;
}

test("discovers author renderer entries in reproducible namespace order", async () => {
  await withFixture(async ({ root, systemRoot }) => {
    await writeComponent(
      systemRoot,
      "yichen.zeta",
      ["renderer.zeta"],
      ["renderer.zeta"],
    );
    await writeComponent(
      systemRoot,
      "yichen.alpha",
      ["renderer.alpha"],
      ["renderer.alpha"],
    );
    const descriptors = await discoverAuthorRenderers({ systemRoot });
    assert.deepEqual(
      descriptors.map(({ componentId, rendererId }) => ({
        componentId,
        rendererId,
      })),
      [
        { componentId: "yichen.alpha", rendererId: "renderer.alpha" },
        { componentId: "yichen.zeta", rendererId: "renderer.zeta" },
      ],
    );
    const generatedPath = resolve(root, "generated-author-renderers.ts");
    assert.equal(
      renderGeneratedSource(descriptors, generatedPath),
      renderGeneratedSource(descriptors, generatedPath),
    );
  });
});

test("discovers module lifecycle declarations without a hand-maintained registry", async () => {
  await withModuleFixture(async ({ moduleRoot }) => {
    await writeModuleLifecycle(moduleRoot, "zeta", {
      moduleId: "system.zeta",
      aliases: ["server.zeta"],
      windowKinds: ["fixed_module"],
      executionOwner: "module",
      closeBehavior: "module_controlled",
      inactiveDesktopBehavior: "module_controlled",
      fixedWindow: {
        renderer_id: "zeta_window",
        title: "Zeta",
        min_width: 360,
        min_height: 240,
      },
    });
    await writeModuleLifecycle(moduleRoot, "alpha", {
      moduleId: "system.alpha",
    });

    const descriptors = await discoverModuleLifecycleDeclarations({
      moduleRoot,
    });
    assert.deepEqual(
      descriptors.map(({ moduleId, aliases, windowKinds }) => ({
        moduleId,
        aliases,
        windowKinds,
      })),
      [
        { moduleId: "system.alpha", aliases: [], windowKinds: [] },
        {
          moduleId: "system.zeta",
          aliases: ["server.zeta"],
          windowKinds: ["fixed_module"],
        },
      ],
    );
    assert.deepEqual(descriptors[1]?.fixedWindow, {
      rendererId: "zeta_window",
      title: "Zeta",
      minWidth: 360,
      minHeight: 240,
    });
    assert.equal(
      renderGeneratedModuleLifecycleSource(descriptors),
      renderGeneratedModuleLifecycleSource(descriptors),
    );
  });
});

test("rejects duplicate module lifecycle subjects across declarations", async () => {
  await withModuleFixture(async ({ moduleRoot }) => {
    await writeModuleLifecycle(moduleRoot, "alpha", {
      moduleId: "system.alpha",
      aliases: ["server.shared"],
    });
    await writeModuleLifecycle(moduleRoot, "beta", {
      moduleId: "server.shared",
    });

    await assert.rejects(
      discoverModuleLifecycleDeclarations({ moduleRoot }),
      /module lifecycle subject server\.shared is owned by both/u,
    );
  });
});

test("rejects module lifecycle behavior that contradicts its owner", async () => {
  await withModuleFixture(async ({ moduleRoot }) => {
    await writeModuleLifecycle(moduleRoot, "conversation", {
      moduleId: "system.conversation",
      executionOwner: "application",
      closeBehavior: "freeze_retain",
      inactiveDesktopBehavior: "continue",
    });

    await assert.rejects(
      discoverModuleLifecycleDeclarations({ moduleRoot }),
      /lifecycle behaviors do not match execution_owner application/u,
    );
  });
});

test("module lifecycle check mode rejects stale generated declarations", async () => {
  await withModuleFixture(async ({ root, moduleRoot }) => {
    await writeModuleLifecycle(moduleRoot, "browser", {
      moduleId: "system.browser",
      closeBehavior: "freeze_reload_surface",
    });
    const generatedPath = resolve(
      root,
      "generated-module-lifecycle-registrations.ts",
    );
    await generateModuleLifecycleRegistry({ generatedPath, moduleRoot });
    await writeFile(generatedPath, "// stale\n", "utf8");
    await assert.rejects(
      generateModuleLifecycleRegistry({
        check: true,
        generatedPath,
        moduleRoot,
      }),
      /is stale/u,
    );
  });
});

test("rejects a missing frontend entry", async () => {
  await withFixture(async ({ systemRoot }) => {
    await writeComponent(
      systemRoot,
      "yichen.missing",
      ["renderer.missing"],
      ["renderer.missing"],
    );
    await rm(resolve(systemRoot, "yichen.missing/frontend/index.tsx"));
    await assert.rejects(
      discoverAuthorRenderers({ systemRoot }),
      /frontend entry is missing/u,
    );
  });
});

test("rejects frontend and manifest renderer mismatches", async () => {
  await withFixture(async ({ systemRoot }) => {
    await writeComponent(
      systemRoot,
      "yichen.mismatch",
      ["renderer.expected"],
      ["renderer.unexpected"],
    );
    await assert.rejects(
      discoverAuthorRenderers({ systemRoot }),
      /do not match manifest host_builtin renderer ids/u,
    );
  });
});

test("rejects renderer ids owned by multiple component packages", async () => {
  await withFixture(async ({ systemRoot }) => {
    await writeComponent(
      systemRoot,
      "yichen.alpha",
      ["renderer.shared"],
      ["renderer.shared"],
    );
    await writeComponent(
      systemRoot,
      "yichen.beta",
      ["renderer.shared"],
      ["renderer.shared"],
    );
    await assert.rejects(
      discoverAuthorRenderers({ systemRoot }),
      /owned by both yichen\.alpha and yichen\.beta/u,
    );
  });
});

test("rejects component frontend imports outside the public host APIs", async () => {
  await withFixture(async ({ systemRoot }) => {
    await writeComponent(
      systemRoot,
      "yichen.escape",
      ["renderer.escape"],
      ["renderer.escape"],
    );
    await writeFile(
      resolve(systemRoot, "yichen.escape/frontend/private-import.ts"),
      'import "../../../another-component/private.js";\n',
      "utf8",
    );
    await assert.rejects(
      discoverAuthorRenderers({ systemRoot }),
      /imports outside its frontend through non-public module/u,
    );
  });
});

test("rejects executable imports from elsewhere in the same component package", async () => {
  await withFixture(async ({ systemRoot }) => {
    await writeComponent(
      systemRoot,
      "yichen.package_escape",
      ["renderer.package_escape"],
      ["renderer.package_escape"],
    );
    await writeFile(
      resolve(systemRoot, "yichen.package_escape/escape.ts"),
      "void globalThis;\n",
      "utf8",
    );
    await writeFile(
      resolve(systemRoot, "yichen.package_escape/frontend/index.tsx"),
      [
        'import "../escape.js";',
        "export const componentRenderers = {",
        '  "renderer.package_escape": async () => ({',
        '    default: () => <div className="yichen-package-escape" />,',
        "  }),",
        "};",
        "",
      ].join("\n"),
      "utf8",
    );
    await assert.rejects(
      discoverAuthorRenderers({ systemRoot }),
      /imports outside its frontend through non-public module/u,
    );
  });
});

test("rejects executable frontend files outside the audited TS/TSX inventory", async () => {
  await withFixture(async ({ systemRoot }) => {
    await writeComponent(
      systemRoot,
      "yichen.javascript_escape",
      ["renderer.javascript_escape"],
      ["renderer.javascript_escape"],
    );
    await writeFile(
      resolve(systemRoot, "yichen.javascript_escape/frontend/escape.js"),
      "void globalThis;\n",
      "utf8",
    );
    await assert.rejects(
      discoverAuthorRenderers({ systemRoot }),
      /uses an unsupported frontend file type/u,
    );
  });
});

test("accepts bounded local PNG assets without accepting executable image impostors", async () => {
  await withFixture(async ({ systemRoot }) => {
    await writeComponent(systemRoot, "yichen.image_fixture", ["renderer.image_fixture"], ["renderer.image_fixture"]);
    const asset = resolve(systemRoot, "yichen.image_fixture/frontend/background.png");
    await writeFile(asset, Buffer.from("iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAusB9Wl6mHAAAAAASUVORK5CYII=", "base64"));
    assert.equal((await discoverAuthorRenderers({ systemRoot })).length, 1);
    await writeFile(asset, "<script>void globalThis</script>");
    await assert.rejects(discoverAuthorRenderers({ systemRoot }), /must be a bounded PNG image/u);
  });
});

test("rejects duplicate author stylesheet scopes", async () => {
  await withFixture(async ({ systemRoot }) => {
    await writeComponent(
      systemRoot,
      "yichen.scope_alpha",
      ["renderer.scope_alpha"],
      ["renderer.scope_alpha"],
      [],
      ".shared-component-scope",
    );
    await writeComponent(
      systemRoot,
      "yichen.scope_beta",
      ["renderer.scope_beta"],
      ["renderer.scope_beta"],
      [],
      ".shared-component-scope",
    );
    await assert.rejects(
      discoverAuthorRenderers({ systemRoot }),
      /style scope \.shared-component-scope overlaps \.shared-component-scope/u,
    );
  });
});

test("rejects author stylesheet scopes that overlap modifier namespaces", async () => {
  await withFixture(async ({ systemRoot }) => {
    await writeComponent(
      systemRoot,
      "yichen.scope_root",
      ["renderer.scope_root"],
      ["renderer.scope_root"],
      [],
      ".component-scope",
    );
    await writeComponent(
      systemRoot,
      "yichen.scope_modifier",
      ["renderer.scope_modifier"],
      ["renderer.scope_modifier"],
      [],
      ".component-scope--foreign",
    );
    await assert.rejects(
      discoverAuthorRenderers({ systemRoot }),
      /style scope \.component-scope(?:--foreign)? overlaps \.component-scope(?:--foreign)?/u,
    );
  });
});

test("rejects author CSS that escapes its declared package scope", async () => {
  const cases = [
    ["global", "body { color: red; }", /is not anchored/u],
    [
      "selector_list",
      ".yichen-css-selector-list, body { color: red; }",
      /is not anchored/u,
    ],
    [
      "import",
      '@import url("https://example.invalid/escape.css");',
      /must not use CSS @import/u,
    ],
    [
      "url",
      '.yichen-css-url { background: url("https://example.invalid/x"); }',
      /must not load URLs/u,
    ],
    [
      "fixed",
      ".yichen-css-fixed { position: fixed; inset: 0; }",
      /must not create a viewport-fixed/u,
    ],
    [
      "keyframes",
      "@keyframes host-pulse { from { opacity: 0; } to { opacity: 1; } }",
      /must use the yichen-css-keyframes- namespace/u,
    ],
    [
      "escaped_import",
      '@im\\70ort "https://example.invalid/escape.css";',
      /must not use CSS escapes/u,
    ],
    [
      "escaped_url",
      '.yichen-css-escaped-url { background: u\\72l("https://example.invalid/x"); }',
      /must not use CSS escapes/u,
    ],
    [
      "statement_rule",
      ".yichen-css-statement-rule { color: inherit; } @custom value;",
      /must not use statement CSS at-rules/u,
    ],
    [
      "nested_sibling",
      ".yichen-css-nested-sibling { & + body { color: red; } }",
      /may not escape its style scope through a sibling combinator/u,
    ],
  ];
  for (const [suffix, css, expected] of cases) {
    await withFixture(async ({ systemRoot }) => {
      const componentId = `yichen.css_${suffix}`;
      const rendererId = `renderer.css_${suffix}`;
      await writeComponent(systemRoot, componentId, [rendererId], [rendererId]);
      await writeFile(
        resolve(systemRoot, `${componentId}/frontend/component.css`),
        `${css}\n`,
        "utf8",
      );
      await assert.rejects(discoverAuthorRenderers({ systemRoot }), expected);
    });
  }
});

test("accepts scoped CSS through top-level media and nested selectors", async () => {
  await withFixture(async ({ systemRoot }) => {
    await writeComponent(
      systemRoot,
      "yichen.css_scoped",
      ["renderer.css_scoped"],
      ["renderer.css_scoped"],
    );
    await writeFile(
      resolve(systemRoot, "yichen.css_scoped/frontend/component.css"),
      [
        ".yichen-css-scoped {",
        "  background: transparent;",
        "  color: inherit;",
        "  > button { color: inherit; }",
        "}",
        "@media (prefers-reduced-motion: reduce) {",
        "  .yichen-css-scoped__button { animation: none; }",
        "}",
        "@keyframes yichen-css-scoped-pulse {",
        "  from { opacity: 0; }",
        "  to { opacity: 1; }",
        "}",
        "",
      ].join("\n"),
      "utf8",
    );
    const descriptors = await discoverAuthorRenderers({ systemRoot });
    assert.equal(descriptors[0]?.componentId, "yichen.css_scoped");
  });
});

test("enforces the host-owned component visual base", () => {
  const cases = [
    [
      ".component-visual { color: inherit; }",
      /background: transparent and color: inherit/u,
    ],
    [
      ".component-visual { background: transparent; color: var(--color-text-primary); }",
      /style root color must remain inherit/u,
    ],
    [
      ".component-visual { background: var(--color-surface-panel); color: inherit; }",
      /style root background must remain transparent/u,
    ],
    [
      ".component-visual { background: transparent; color: inherit; opacity: 0.8; }",
      /must not own opacity or filters/u,
    ],
    [
      ".component-visual { background: transparent; color: inherit; } .component-visual[data-variant='opaque'] { background: var(--color-surface-panel); }",
      /style root background must remain transparent/u,
    ],
    [
      ".component-visual { background: transparent; color: inherit; } .component-visual__panel { background-image: linear-gradient(var(--color-surface-panel), transparent); }",
      /must not manage background images/u,
    ],
    [
      ".component-visual { background: transparent; color: inherit; } .component-visual__panel { mask-image: var(--component-mask); }",
      /must not manage background images/u,
    ],
    [
      ".component-visual { background: transparent; color: inherit; } .component-visual__panel { border-color: #123456; }",
      /must use host semantic color tokens/u,
    ],
  ];

  for (const [source, expected] of cases) {
    assert.throws(
      () =>
        validateComponentStyleSource(
          source,
          "component-visual.css",
          ".component-visual",
        ),
      expected,
    );
  }

  assert.doesNotThrow(() =>
    validateComponentStyleSource(
      [
        ".component-visual {",
        "  background: transparent;",
        "  color: inherit;",
        "}",
        ".component-visual__panel {",
        "  background: color-mix(in srgb, var(--color-surface-panel) 84%, transparent);",
        "  border-color: var(--color-border-subtle);",
        "  color: inherit;",
        "}",
        ".component-visual[data-state='ready'] .component-visual__panel {",
        "  background: var(--color-surface-content);",
        "}",
      ].join("\n"),
      "component-visual.css",
      ".component-visual",
    ),
  );
});

test("shares the exact runtime stylesheet byte boundary", () => {
  const prefix =
    ".component-limit { display: block; background: transparent; color: inherit; }\n/*";
  const suffix = "*/";
  const exact = `${prefix}${"x".repeat(
    componentStyleMaxBytes - Buffer.byteLength(prefix + suffix, "utf8"),
  )}${suffix}`;

  assert.doesNotThrow(() =>
    validateComponentStyleSource(
      exact,
      "component-limit.css",
      ".component-limit",
    ),
  );
  assert.throws(
    () =>
      validateComponentStyleSource(
        `${exact}x`,
        "component-limit.css",
        ".component-limit",
      ),
    /exceeds the component stylesheet byte limit/u,
  );
});

test("rejects author code that imports its validated CSS directly", async () => {
  await withFixture(async ({ systemRoot }) => {
    await writeComponent(
      systemRoot,
      "yichen.direct_css",
      ["renderer.direct_css"],
      ["renderer.direct_css"],
    );
    await writeFile(
      resolve(systemRoot, "yichen.direct_css/frontend/escape.ts"),
      'import "./component.css";\n',
      "utf8",
    );
    await assert.rejects(
      discoverAuthorRenderers({ systemRoot }),
      /must not import CSS directly/u,
    );
  });
});

test("rejects Tauri bare modules that bypass declared component ports", async () => {
  for (const [componentId, moduleName] of [
    ["yichen.tauri_core", "@tauri-apps/api/core"],
    ["yichen.tauri_dialog", "@tauri-apps/plugin-dialog"],
  ]) {
    await withFixture(async ({ systemRoot }) => {
      const rendererId = `renderer.${componentId.replace("yichen.", "")}`;
      await writeComponent(systemRoot, componentId, [rendererId], [rendererId]);
      await writeFile(
        resolve(systemRoot, `${componentId}/frontend/escape.ts`),
        `import ${JSON.stringify(moduleName)};\n`,
        "utf8",
      );
      await assert.rejects(
        discoverAuthorRenderers({ systemRoot }),
        new RegExp(
          `imports non-public bare module ${moduleName.replaceAll("/", "\\/")}`,
          "u",
        ),
      );
    });
  }
});

test("rejects explicit JSX runtime and React element factories", async () => {
  for (const [suffix, source, expected] of [
    [
      "jsx_runtime",
      'import { jsx as render } from "react/jsx-runtime";\nvoid render;\n',
      /imports non-public bare module react\/jsx-runtime/u,
    ],
    [
      "react_factory",
      'import { createElement as render } from "react";\nvoid render;\n',
      /imports forbidden React runtime helper createElement/u,
    ],
  ]) {
    await withFixture(async ({ systemRoot }) => {
      const componentId = `yichen.${suffix}`;
      const rendererId = `renderer.${suffix}`;
      await writeComponent(systemRoot, componentId, [rendererId], [rendererId]);
      await writeFile(
        resolve(systemRoot, `${componentId}/frontend/escape.ts`),
        source,
        "utf8",
      );
      await assert.rejects(discoverAuthorRenderers({ systemRoot }), expected);
    });
  }
});

test("rejects non-literal dynamic module access", async () => {
  await withFixture(async ({ systemRoot }) => {
    await writeComponent(
      systemRoot,
      "yichen.dynamic_import",
      ["renderer.dynamic_import"],
      ["renderer.dynamic_import"],
    );
    await writeFile(
      resolve(systemRoot, "yichen.dynamic_import/frontend/escape.ts"),
      'const moduleName = "@tauri-apps/api/core";\nvoid import(moduleName);\n',
      "utf8",
    );
    await assert.rejects(
      discoverAuthorRenderers({ systemRoot }),
      /must not use non-literal dynamic module access/u,
    );
  });
});

test("rejects author frontend browser and code-execution capability escapes", async () => {
  const cases = [
    [
      "global_alias",
      "const escaped = globalThis;\nvoid escaped;\n",
      "globalThis",
    ],
    [
      "global_destructure",
      "const { fetch: escaped } = globalThis;\nvoid escaped;\n",
      "fetch",
    ],
    ["optional_window", 'void window?.["fetch"];\n', "fetch"],
    ["indirect_eval", 'void (0, eval)("1");\n', "eval"],
    ["constructor_chain", 'void ({})["constructor"];\n', "constructor"],
    [
      "dynamic_member",
      'const key = ["con", "structor"].join("");\nvoid ({})[key];\n',
      "dynamic member access",
    ],
    ["reflect_access", 'void Reflect.get({}, "value");\n', "Reflect"],
    [
      "owner_document",
      "declare const node: { ownerDocument: unknown };\nvoid node.ownerDocument;\n",
      "ownerDocument",
    ],
    [
      "dom_ancestor",
      "declare const event: { currentTarget: { parentElement: unknown } };\nvoid event.currentTarget.parentElement;\n",
      "parentElement",
    ],
    [
      "dom_selector",
      'declare const node: { closest(value: string): unknown };\nvoid node.closest("body");\n',
      "closest",
    ],
    ["navigator_beacon", "void navigator.sendBeacon;\n", "sendBeacon"],
    ["script_element", "export const escaped = <script />;\n", "<script>"],
    ["iframe_element", "export const escaped = <iframe />;\n", "<iframe>"],
    ["style_element", "export const escaped = <style />;\n", "<style>"],
    ["link_element", "export const escaped = <link />;\n", "<link>"],
    [
      "inline_style",
      'export const escaped = <div style={{ position: "fixed" }} />;\n',
      "JSX style",
    ],
    [
      "inner_html",
      'export const escaped = <div dangerouslySetInnerHTML={{ __html: "x" }} />;\n',
      "JSX dangerouslySetInnerHTML",
    ],
    [
      "dynamic_intrinsic",
      'const Tag = "if" + "rame";\nexport const escaped = <Tag />;\n',
      "dynamic intrinsic iframe",
    ],
    [
      "dynamic_input_intrinsic",
      'const Tag = "input";\nexport const escaped = <Tag type="file" />;\n',
      "dynamic intrinsic input",
    ],
    [
      "file_input",
      'export const escaped = <input type="file" />;\n',
      "JSX file input",
    ],
    [
      "dynamic_input_type",
      "declare const kind: string;\nexport const escaped = <input type={kind} />;\n",
      "non-literal JSX input type",
    ],
    [
      "spread_style",
      'const attributes = { style: { position: "fixed" } };\nexport const escaped = <div {...attributes} />;\n',
      "JSX spread",
    ],
    [
      "spread_url",
      'const attributes = { src: "https://example.invalid/x" };\nexport const escaped = <img {...attributes} />;\n',
      "JSX spread",
    ],
    [
      "imperative_src",
      'declare const target: { src: string };\ntarget.src = "https://example.invalid/x";\n',
      "src",
    ],
    [
      "imperative_type",
      'declare const target: { type: string };\ntarget.type = "file";\n',
      "imperative type mutation",
    ],
    ["frames_global", "void frames;\n", "frames"],
    [
      "url_attribute",
      'export const escaped = <img alt="" src="https://example.invalid/x" />;\n',
      "JSX src",
    ],
  ];

  for (const [suffix, source, capability] of cases) {
    await withFixture(async ({ systemRoot }) => {
      const componentId = `yichen.${suffix}`;
      const rendererId = `renderer.${suffix}`;
      await writeComponent(systemRoot, componentId, [rendererId], [rendererId]);
      await writeFile(
        resolve(systemRoot, `${componentId}/frontend/escape.tsx`),
        source,
        "utf8",
      );
      await assert.rejects(
        discoverAuthorRenderers({ systemRoot }),
        new RegExp(`forbidden browser/runtime capability .*${capability}`, "u"),
      );
    });
  }
});

test("rejects CommonJS require even with a literal public module", async () => {
  await withFixture(async ({ systemRoot }) => {
    await writeComponent(
      systemRoot,
      "yichen.commonjs",
      ["renderer.commonjs"],
      ["renderer.commonjs"],
    );
    await writeFile(
      resolve(systemRoot, "yichen.commonjs/frontend/escape.ts"),
      'void require("react");\n',
      "utf8",
    );
    await assert.rejects(
      discoverAuthorRenderers({ systemRoot }),
      /forbidden browser\/runtime capability require|must not use CommonJS require/u,
    );
  });
});

test("rejects TypeScript import-equals external modules", async () => {
  await withFixture(async ({ systemRoot }) => {
    await writeComponent(
      systemRoot,
      "yichen.import_equals",
      ["renderer.import_equals"],
      ["renderer.import_equals"],
    );
    await writeFile(
      resolve(systemRoot, "yichen.import_equals/frontend/escape.ts"),
      'import core = require("@tauri-apps/api/core");\nvoid core;\n',
      "utf8",
    );
    await assert.rejects(
      discoverAuthorRenderers({ systemRoot }),
      /must not use TypeScript import-equals\/require/u,
    );
  });
});

test("allows forbidden-looking names only as local port and data properties", async () => {
  await withFixture(async ({ systemRoot }) => {
    await writeComponent(
      systemRoot,
      "yichen.port_names",
      ["renderer.port_names"],
      ["renderer.port_names"],
    );
    await writeFile(
      resolve(systemRoot, "yichen.port_names/frontend/ports.ts"),
      [
        "interface SchedulerPort {",
        "  setTimeout(handler: () => void, delayMs: number): unknown;",
        "}",
        "declare const ports: { scheduler: SchedulerPort; document: string };",
        "void ports.scheduler.setTimeout(() => undefined, 1);",
        "void ports.document;",
        "",
      ].join("\n"),
      "utf8",
    );

    const descriptors = await discoverAuthorRenderers({ systemRoot });
    assert.equal(descriptors[0]?.componentId, "yichen.port_names");
  });
});

test("rejects a standard tool helper omitted from the author manifest", async () => {
  await withFixture(async ({ systemRoot }) => {
    await writeComponent(
      systemRoot,
      "yichen.undeclared_tool",
      ["renderer.undeclared_tool"],
      ["renderer.undeclared_tool"],
    );
    const sourcePath = resolve(
      systemRoot,
      "yichen.undeclared_tool/frontend/tool.ts",
    );
    await writeFile(
      sourcePath,
      `import { requireStandardTextEditorTool as requireEditor } from ${JSON.stringify(
        publicStandardToolSpecifier(sourcePath, "text-editor"),
      )};\nvoid requireEditor;\n`,
      "utf8",
    );

    await assert.rejects(
      discoverAuthorRenderers({ systemRoot }),
      /manifest does not declare yichen\.text_editor/u,
    );
  });
});

test("accepts an aliased collection helper declared by package id", async () => {
  await withFixture(async ({ systemRoot }) => {
    await writeComponent(
      systemRoot,
      "yichen.declared_tool",
      ["renderer.declared_tool"],
      ["renderer.declared_tool"],
      ["yichen.collection"],
    );
    const sourcePath = resolve(
      systemRoot,
      "yichen.declared_tool/frontend/tool.ts",
    );
    await writeFile(
      sourcePath,
      `import { requireStandardCollectionTool as requireCollection } from ${JSON.stringify(
        publicStandardToolSpecifier(sourcePath, "collection"),
      )};\nvoid requireCollection;\n`,
      "utf8",
    );

    const descriptors = await discoverAuthorRenderers({ systemRoot });
    assert.equal(descriptors[0]?.componentId, "yichen.declared_tool");
    assert.deepEqual(descriptors[0]?.toolRequirements, [
      {
        packageId: "yichen.collection",
        featureSlices: ["collection.list"],
      },
    ]);
  });
});

test("accepts bounded standard helpers only from declared packages", async () => {
  for (const [suffix, packageId, moduleName, helperName] of [
    [
      "reader",
      "yichen.document_reader",
      "document-reader",
      "requireStandardDocumentReaderTool",
    ],
    [
      "timed_text",
      "yichen.timed_text",
      "timed-text",
      "requireStandardTimedTextTool",
    ],
    [
      "annotations",
      "yichen.annotation_store",
      "annotation-store",
      "requireStandardAnnotationStoreTool",
    ],
    [
      "component_user_data",
      "yichen.component_user_data",
      "component-user-data",
      "requireStandardComponentUserDataTool",
    ],
    [
      "llm_workbench",
      "yichen.workbench",
      "llm-workbench",
      "requireStandardLlmWorkbenchTool",
    ],
    [
      "spreadsheet_io",
      "yichen.spreadsheet_io",
      "spreadsheet-io",
      "requireStandardSpreadsheetIoTool",
    ],
  ]) {
    await withFixture(async ({ systemRoot }) => {
      const componentId = `yichen.${suffix}_consumer`;
      const rendererId = `renderer.${suffix}_consumer`;
      await writeComponent(
        systemRoot,
        componentId,
        [rendererId],
        [rendererId],
        [packageId],
      );
      const sourcePath = resolve(systemRoot, `${componentId}/frontend/tool.ts`);
      await writeFile(
        sourcePath,
        `import { ${helperName} } from ${JSON.stringify(
          publicStandardToolSpecifier(sourcePath, moduleName),
        )};\nvoid ${helperName};\n`,
        "utf8",
      );

      const descriptors = await discoverAuthorRenderers({ systemRoot });
      assert.equal(descriptors[0]?.componentId, componentId);
      assert.equal(descriptors[0]?.toolRequirements[0]?.packageId, packageId);
    });
  }
});

test("LLM workbench public runtime values permit a least-privilege method slice", async () => {
  await withFixture(async ({ systemRoot }) => {
    const componentId = "yichen.llm_submit_only";
    const rendererId = "renderer.llm_submit_only";
    await writeComponent(
      systemRoot,
      componentId,
      [rendererId],
      [rendererId],
      ["yichen.workbench"],
    );
    const manifestPath = resolve(systemRoot, componentId, "component.json");
    const manifest = JSON.parse(await readFile(manifestPath, "utf8"));
    manifest.content.tool_requirements[0].feature_slices = ["llm.task.submit"];
    manifest.content.surfaces[0].tool_feature_slices = ["llm.task.submit"];
    await writeFile(manifestPath, JSON.stringify(manifest), "utf8");
    const sourcePath = resolve(systemRoot, componentId, "frontend/tool.ts");
    await writeFile(
      sourcePath,
      `import { projectLlmWorkbenchRunActivity, requireStandardLlmWorkbenchTool } from ${JSON.stringify(
        publicStandardToolSpecifier(sourcePath, "llm-workbench"),
      )};\nvoid projectLlmWorkbenchRunActivity;\nvoid requireStandardLlmWorkbenchTool;\n`,
      "utf8",
    );

    const descriptors = await discoverAuthorRenderers({ systemRoot });
    assert.deepEqual(descriptors[0]?.toolRequirements, [
      { packageId: "yichen.workbench", featureSlices: ["llm.task.submit"] },
    ]);
  });
});

test("workbench recovery public boundary accepts only the named declared view", async () => {
  await withFixture(async ({ systemRoot }) => {
    const componentId = "yichen.recovery_view";
    const rendererId = "renderer.recovery_view";
    await writeComponent(systemRoot, componentId, [rendererId], [rendererId], ["yichen.workbench"]);
    const manifestPath = resolve(systemRoot, componentId, "component.json");
    const manifest = JSON.parse(await readFile(manifestPath, "utf8"));
    const slices = ["llm.task.list", "llm.task.get", "llm.task.cancel",
      "llm.task.terminal_report.pull", "llm.task.terminal_report.ack"].sort();
    manifest.content.tool_requirements[0].feature_slices = slices;
    manifest.content.surfaces[0].tool_feature_slices = slices;
    await writeFile(manifestPath, JSON.stringify(manifest), "utf8");
    const sourcePath = resolve(systemRoot, componentId, "frontend/recovery.ts");
    const specifier = publicStandardToolSpecifier(sourcePath, "llm-workbench-recovery");
    await writeFile(sourcePath,
      `import { ComponentWorkbenchRecoveryView } from ${JSON.stringify(specifier)};\nvoid ComponentWorkbenchRecoveryView;\n`, "utf8");
    const descriptors = await discoverAuthorRenderers({ systemRoot });
    assert.equal(descriptors[0]?.componentId, componentId);
    await writeFile(sourcePath,
      `import { ComponentWorkbenchRecovery } from ${JSON.stringify(specifier)};\nvoid ComponentWorkbenchRecovery;\n`, "utf8");
    await assert.rejects(discoverAuthorRenderers({ systemRoot }), /imports unsupported runtime value/u);
  });
});

test("workbench recovery public boundary requires every consumed feature slice", async () => {
  await withFixture(async ({ systemRoot }) => {
    const componentId = "yichen.recovery_slices";
    const rendererId = "renderer.recovery_slices";
    await writeComponent(systemRoot, componentId, [rendererId], [rendererId], ["yichen.workbench"]);
    const manifestPath = resolve(systemRoot, componentId, "component.json");
    const manifest = JSON.parse(await readFile(manifestPath, "utf8"));
    const slices = ["llm.task.list", "llm.task.get", "llm.task.cancel",
      "llm.task.terminal_report.pull", "llm.task.terminal_report.ack"].sort();
    const sourcePath = resolve(systemRoot, componentId, "frontend/recovery.ts");
    await writeFile(sourcePath,
      `import { ComponentWorkbenchRecoveryView } from ${JSON.stringify(publicStandardToolSpecifier(sourcePath, "llm-workbench-recovery"))};\nvoid ComponentWorkbenchRecoveryView;\n`, "utf8");
    for (const missing of slices) {
      const declared = slices.filter((slice) => slice !== missing);
      manifest.content.tool_requirements[0].feature_slices = declared;
      manifest.content.surfaces[0].tool_feature_slices = declared;
      await writeFile(manifestPath, JSON.stringify(manifest), "utf8");
      await assert.rejects(discoverAuthorRenderers({ systemRoot }),
        (error) => error.message.includes(`does not declare required feature slice ${missing}`));
    }
  });
});

test("workbench recovery public boundary rejects undeclared and private paths", async () => {
  await withFixture(async ({ systemRoot }) => {
    const componentId = "yichen.recovery_private";
    const rendererId = "renderer.recovery_private";
    await writeComponent(systemRoot, componentId, [rendererId], [rendererId]);
    const sourcePath = resolve(systemRoot, componentId, "frontend/recovery.ts");
    const specifier = publicStandardToolSpecifier(sourcePath, "llm-workbench-recovery");
    await writeFile(sourcePath,
      `import { ComponentWorkbenchRecoveryView } from ${JSON.stringify(specifier)};\nvoid ComponentWorkbenchRecoveryView;\n`, "utf8");
    await assert.rejects(discoverAuthorRenderers({ systemRoot }), /does not declare yichen.workbench/u);
    const privatePath = publicHostApiSpecifier(sourcePath).replace("component-host-api.js", "component-workbench-recovery-view.js");
    await writeFile(sourcePath,
      `import { ComponentWorkbenchRecoveryView } from ${JSON.stringify(privatePath)};\nvoid ComponentWorkbenchRecoveryView;\n`, "utf8");
    await assert.rejects(discoverAuthorRenderers({ systemRoot }), /imports outside its frontend through non-public module/u);
  });
});

test("accepts the standard text editor tool as the declared text editor package", async () => {
  await withFixture(async ({ systemRoot }) => {
    await writeComponent(
      systemRoot,
      "yichen.plain_text_consumer",
      ["renderer.plain_text_consumer"],
      ["renderer.plain_text_consumer"],
      ["yichen.text_editor"],
    );
    const sourcePath = resolve(
      systemRoot,
      "yichen.plain_text_consumer/frontend/tool.ts",
    );
    await writeFile(
      sourcePath,
      `import { requireStandardTextEditorTool } from ${JSON.stringify(
        publicStandardToolSpecifier(sourcePath, "text-editor"),
      )};\nvoid requireStandardTextEditorTool;\n`,
      "utf8",
    );

    const descriptors = await discoverAuthorRenderers({ systemRoot });
    assert.equal(descriptors[0]?.componentId, "yichen.plain_text_consumer");
  });
});

test("rejects a surface feature slice omitted from tool requirements", async () => {
  await withFixture(async ({ systemRoot }) => {
    await writeComponent(
      systemRoot,
      "yichen.slice_escape",
      ["renderer.slice_escape"],
      ["renderer.slice_escape"],
      ["yichen.collection"],
    );
    const manifestPath = resolve(
      systemRoot,
      "yichen.slice_escape/component.json",
    );
    const manifest = JSON.parse(await readFile(manifestPath, "utf8"));
    manifest.content.surfaces[0].tool_feature_slices.push("query.search");
    await writeFile(manifestPath, JSON.stringify(manifest), "utf8");

    await assert.rejects(
      discoverAuthorRenderers({ systemRoot }),
      /surface tool feature slice query\.search is not declared/u,
    );
  });
});

test("optional feature slices extend media surfaces and helper prerequisites without changing SDK shape", async () => {
  for (const [suffix, packageId, optional] of [
    ["music", "yichen.music", ["music.source.network"]],
    ["video", "yichen.video", ["video.danmaku.fetch", "video.source.network"]],
  ]) {
    await withFixture(async ({ root, systemRoot }) => {
      const componentId = `yichen.optional_${suffix}`;
      const rendererId = `renderer.optional_${suffix}`;
      await writeComponent(systemRoot, componentId, [rendererId], [rendererId], [packageId]);
      const manifestPath = resolve(systemRoot, componentId, "component.json");
      const manifest = JSON.parse(await readFile(manifestPath, "utf8"));
      const requirement = manifest.content.tool_requirements[0];
      requirement.feature_slices = requirement.feature_slices.filter((slice) => !optional.includes(slice));
      requirement.optional_feature_slices = optional;
      await writeFile(manifestPath, JSON.stringify(manifest), "utf8");
      const sourcePath = resolve(systemRoot, componentId, "frontend/tool.ts");
      const helperName = suffix === "music" ? "requireStandardMusicTool" : "requireStandardVideoTool";
      await writeFile(sourcePath,
        `import { ${helperName} } from ${JSON.stringify(publicStandardToolSpecifier(sourcePath, suffix))};\nvoid ${helperName};\n`,
        "utf8");
      const descriptors = await discoverAuthorRenderers({ systemRoot });
      assert.deepEqual(descriptors[0]?.toolRequirements, [{
        packageId,
        featureSlices: TEST_TOOL_FEATURE_SLICES[packageId],
      }]);
      const generated = renderGeneratedSource(descriptors, resolve(root, "generated.ts"));
      assert.doesNotMatch(generated, /optional_feature_slices|optionalFeatureSlices/u);
      for (const slice of optional) assert.ok(generated.includes(JSON.stringify(slice)));
    });
  }
});

test("empty optional feature slices keep legacy generated requirements unchanged", async () => {
  await withFixture(async ({ root, systemRoot }) => {
    const componentId = "yichen.legacy_optional_empty";
    const rendererId = "renderer.legacy_optional_empty";
    await writeComponent(systemRoot, componentId, [rendererId], [rendererId], ["yichen.collection"]);
    const generatedPath = resolve(root, "generated.ts");
    const legacy = renderGeneratedSource(await discoverAuthorRenderers({ systemRoot }), generatedPath);
    const manifestPath = resolve(systemRoot, componentId, "component.json");
    const manifest = JSON.parse(await readFile(manifestPath, "utf8"));
    manifest.content.tool_requirements[0].optional_feature_slices = [];
    await writeFile(manifestPath, JSON.stringify(manifest), "utf8");
    const withEmpty = renderGeneratedSource(await discoverAuthorRenderers({ systemRoot }), generatedPath);
    assert.equal(withEmpty, legacy);
  });
});

test("optional feature slices reject invalid types duplicate overlap unsorted and unknown declarations", async () => {
  for (const [optional, expected] of [
    [null, /optional_feature_slices must be an array/u],
    ["query.search", /optional_feature_slices must be an array/u],
    [["query.search", "query.search"], /optional_feature_slices must be sorted and unique/u],
    [["collection.list"], /optional_feature_slices must not overlap feature_slices/u],
    [["query.sort", "query.search"], /optional_feature_slices must be sorted and unique/u],
    [["Query.search"], /must contain bounded lowercase namespaces/u],
    [["query.unknown"], /contains unknown tool feature slice query\.unknown/u],
    [["text.plain"], /contains unknown tool feature slice text\.plain for yichen\.collection/u],
  ]) {
    await withFixture(async ({ systemRoot }) => {
      const componentId = "yichen.invalid_optional";
      const rendererId = "renderer.invalid_optional";
      await writeComponent(systemRoot, componentId, [rendererId], [rendererId], ["yichen.collection"]);
      const manifestPath = resolve(systemRoot, componentId, "component.json");
      const manifest = JSON.parse(await readFile(manifestPath, "utf8"));
      manifest.content.tool_requirements[0].optional_feature_slices = optional;
      await writeFile(manifestPath, JSON.stringify(manifest), "utf8");
      await assert.rejects(discoverAuthorRenderers({ systemRoot }), expected);
    });
  }
});

test("rejects differing feature grants on surfaces sharing one renderer", async () => {
  await withFixture(async ({ systemRoot }) => {
    await writeComponent(
      systemRoot,
      "yichen.shared_renderer_grant",
      ["renderer.shared_renderer_grant"],
      ["renderer.shared_renderer_grant"],
      ["yichen.collection"],
    );
    const manifestPath = resolve(
      systemRoot,
      "yichen.shared_renderer_grant/component.json",
    );
    const manifest = JSON.parse(await readFile(manifestPath, "utf8"));
    manifest.content.surfaces.push({
      surface_id: "yichen.shared_renderer_grant.surface.secondary",
      render_target_id: "renderer.shared_renderer_grant",
      tool_feature_slices: [],
    });
    await writeFile(manifestPath, JSON.stringify(manifest), "utf8");

    await assert.rejects(
      discoverAuthorRenderers({ systemRoot }),
      /surfaces sharing renderer renderer\.shared_renderer_grant must declare identical/u,
    );
  });
});

test("accepts the media player helper only when its package is declared", async () => {
  await withFixture(async ({ systemRoot }) => {
    await writeComponent(
      systemRoot,
      "yichen.media_consumer",
      ["renderer.media_consumer"],
      ["renderer.media_consumer"],
      ["yichen.media_player"],
    );
    const sourcePath = resolve(
      systemRoot,
      "yichen.media_consumer/frontend/tool.ts",
    );
    await writeFile(
      sourcePath,
      `import { requireStandardMediaPlayerTool as requirePlayer } from ${JSON.stringify(
        publicStandardToolSpecifier(sourcePath, "media-player"),
      )};\nvoid requirePlayer;\n`,
      "utf8",
    );

    const descriptors = await discoverAuthorRenderers({ systemRoot });
    assert.equal(descriptors[0]?.componentId, "yichen.media_consumer");
  });
});

test("rejects standard tool types imported through the non-tool host API", async () => {
  await withFixture(async ({ systemRoot }) => {
    await writeComponent(
      systemRoot,
      "yichen.host_tool_type",
      ["renderer.host_tool_type"],
      ["renderer.host_tool_type"],
      ["yichen.text_editor"],
    );
    const sourcePath = resolve(
      systemRoot,
      "yichen.host_tool_type/frontend/tool.ts",
    );
    await writeFile(
      sourcePath,
      `import type { TextEditorHandle } from ${JSON.stringify(
        publicHostApiSpecifier(sourcePath),
      )};\nvoid (null as TextEditorHandle | null);\n`,
      "utf8",
    );

    await assert.rejects(
      discoverAuthorRenderers({ systemRoot }),
      /unsupported type TextEditorHandle from the non-tool component host API/u,
    );
  });
});

test("accepts a tool type from its declared single-tool public module", async () => {
  await withFixture(async ({ systemRoot }) => {
    await writeComponent(
      systemRoot,
      "yichen.declared_tool_type",
      ["renderer.declared_tool_type"],
      ["renderer.declared_tool_type"],
      ["yichen.text_editor"],
    );
    const sourcePath = resolve(
      systemRoot,
      "yichen.declared_tool_type/frontend/tool.ts",
    );
    await writeFile(
      sourcePath,
      `import type { TextEditorHandle } from ${JSON.stringify(
        publicStandardToolSpecifier(sourcePath, "text-editor"),
      )};\nvoid (null as TextEditorHandle | null);\n`,
      "utf8",
    );

    const descriptors = await discoverAuthorRenderers({ systemRoot });
    assert.equal(descriptors[0]?.componentId, "yichen.declared_tool_type");
  });
});

test("rejects a tool type when its single-tool package is undeclared", async () => {
  await withFixture(async ({ systemRoot }) => {
    await writeComponent(
      systemRoot,
      "yichen.undeclared_tool_type",
      ["renderer.undeclared_tool_type"],
      ["renderer.undeclared_tool_type"],
    );
    const sourcePath = resolve(
      systemRoot,
      "yichen.undeclared_tool_type/frontend/tool.ts",
    );
    await writeFile(
      sourcePath,
      `import type { TextEditorHandle } from ${JSON.stringify(
        publicStandardToolSpecifier(sourcePath, "text-editor"),
      )};\nvoid (null as TextEditorHandle | null);\n`,
      "utf8",
    );

    await assert.rejects(
      discoverAuthorRenderers({ systemRoot }),
      /manifest does not declare yichen\.text_editor/u,
    );
  });
});

test("rejects tool type backflow in the host API surface", () => {
  assert.throws(
    () =>
      validateComponentHostApiSource(
        'export type { TextEditorHandle } from "../tools/text-editor/index.js";\n',
        "fixture-component-host-api.ts",
      ),
    /unsupported type TextEditorHandle from the non-tool component host API/u,
  );
});

test("rejects a helper imported through the wrong single-tool module", async () => {
  await withFixture(async ({ systemRoot }) => {
    await writeComponent(
      systemRoot,
      "yichen.wrong_tool_module",
      ["renderer.wrong_tool_module"],
      ["renderer.wrong_tool_module"],
      ["yichen.media_player"],
    );
    const sourcePath = resolve(
      systemRoot,
      "yichen.wrong_tool_module/frontend/tool.ts",
    );
    await writeFile(
      sourcePath,
      `import { requireStandardCollectionTool } from ${JSON.stringify(
        publicStandardToolSpecifier(sourcePath, "media-player"),
      )};\nvoid requireStandardCollectionTool;\n`,
      "utf8",
    );

    await assert.rejects(
      discoverAuthorRenderers({ systemRoot }),
      /imports unsupported runtime value requireStandardCollectionTool/u,
    );
  });
});

test("fails closed for component host API namespace imports", async () => {
  await withFixture(async ({ systemRoot }) => {
    await writeComponent(
      systemRoot,
      "yichen.namespace_tool",
      ["renderer.namespace_tool"],
      ["renderer.namespace_tool"],
      ["yichen.text_editor"],
    );
    const sourcePath = resolve(
      systemRoot,
      "yichen.namespace_tool/frontend/tool.ts",
    );
    await writeFile(
      sourcePath,
      `import * as host from ${JSON.stringify(
        publicHostApiSpecifier(sourcePath),
      )};\nvoid host;\n`,
      "utf8",
    );

    await assert.rejects(
      discoverAuthorRenderers({ systemRoot }),
      /must use named component public API imports/u,
    );
  });
});

test("check mode rejects a stale checked-in registry", async () => {
  await withFixture(async ({ root, systemRoot }) => {
    await writeComponent(
      systemRoot,
      "yichen.current",
      ["renderer.current"],
      ["renderer.current"],
    );
    const generatedPath = resolve(root, "generated-author-renderers.ts");
    await generateAuthorRendererRegistry({ generatedPath, systemRoot });
    await writeFile(generatedPath, "// stale\n", "utf8");
    await assert.rejects(
      generateAuthorRendererRegistry({
        check: true,
        generatedPath,
        systemRoot,
      }),
      /is stale/u,
    );
  });
});

test("rejects a resolved frontend path outside its component package", async () => {
  await withFixture(async ({ root, systemRoot }) => {
    const componentRoot = resolve(systemRoot, "yichen.inside");
    const outsideFile = resolve(root, "outside.tsx");
    await mkdir(componentRoot, { recursive: true });
    await writeFile(outsideFile, "export {};\n", "utf8");
    await assert.rejects(
      resolveRegularFileWithin(
        componentRoot,
        outsideFile,
        "yichen.inside frontend entry",
      ),
      /escapes/u,
    );
  });
});
