import { createHash } from "node:crypto";
import { mkdir, readFile, writeFile } from "node:fs/promises";
import { resolve } from "node:path";

import { build } from "esbuild";
import { componentCssTextPlugin } from "./config.mjs";
import {
  discoverAuthorPackageRenderers,
  discoverAuthorRenderers,
  repositoryRoot,
  resolveComponentAuthorSdkImport,
  resolveRegularFileWithin,
} from "./generate-component-renderers.mjs";

const HOST_KINDS = new Set(["window", "full_page", "summary"]);
const DESKTOP_ROOT = resolve(repositoryRoot, "apps/yichen-desktop-ui/src");
const DIAGNOSTICS_SOURCE = resolve(DESKTOP_ROOT, "diagnostics/yichen-diagnostics.ts");
const THIN_ROOT = resolve(repositoryRoot, "apps/yichen-remote-client/frontend");
const DEFAULT_ENTRY = resolve(THIN_ROOT, "src/component-author-entry.tsx");
const DEFAULT_DIAGNOSTICS = resolve(THIN_ROOT, "src/component-author-diagnostics.ts");
const TOOL_ALIASES = new Map([
  ["platform/component-user-data-runtime.ts", "component-tools/user-data-runtime.ts"],
  ["platform/component-llm-workbench-runtime.ts", "component-tools/workbench-runtime.ts"],
  ["tools/annotation-store/annotation-store.ts", "component-tools/annotation-runtime.ts"],
  ["tools/system-file-picker.ts", "component-tools/staged-file-runtime.ts"],
  ["tools/media-source.ts", "component-tools/media-source-unbound.ts"],
  ["platform/video-danmaku-runtime.ts", "component-tools/video-danmaku-unbound.ts"],
].map(([original, replacement]) => [
  resolve(DESKTOP_ROOT, original), resolve(THIN_ROOT, "src", replacement),
]));
TOOL_ALIASES.set(resolve(DESKTOP_ROOT, "tools/document-io/pdf-page-export.ts"),
  resolve(DESKTOP_ROOT, "components/component-local-bundle-pdf-export.ts"));
TOOL_ALIASES.set(resolve(DESKTOP_ROOT, "tools/office/exchange/pptx-export-client.ts"),
  resolve(DESKTOP_ROOT, "components/component-local-bundle-pptx-export.ts"));
TOOL_ALIASES.set(resolve(DESKTOP_ROOT, "platform/component-task-image-runtime.ts"),
  resolve(DESKTOP_ROOT, "components/component-local-bundle-task-image.ts"));
TOOL_ALIASES.set(resolve(DESKTOP_ROOT, "tools/standard-tools/document-reader.ts"),
  resolve(DESKTOP_ROOT, "components/component-local-bundle-document-reader.ts"));
const TOOL_ALIAS_SOURCES = new Set([
  ...TOOL_ALIASES.keys(),
  resolve(DESKTOP_ROOT, "tools/component-user-data/document-store.ts"),
  resolve(DESKTOP_ROOT, "components/component-standard-tools/component-user-data.ts"),
  resolve(DESKTOP_ROOT, "components/component-standard-tools/llm-workbench.ts"),
]);

function invalid(reason) {
  throw new Error(`component author assets: ${reason}`);
}

function requireId(value, prefix) {
  if (typeof value !== "string" || value.length > 128 ||
    !value.startsWith(prefix) || !/^[a-z0-9]+(?:[._-][a-z0-9]+)*$/u.test(value)) {
    invalid("invalid local manifest identifier");
  }
  return value;
}

export function authorAssetMetadata(descriptor, manifest) {
  if (manifest.component_id !== descriptor.componentId ||
    typeof manifest.component_version !== "string" ||
    manifest.component_version.length > 128 ||
    !/^\d+\.\d+\.\d+(?:-[0-9A-Za-z.-]+)?(?:\+[0-9A-Za-z.-]+)?$/u.test(manifest.component_version)) {
    invalid("local component identity or version mismatch");
  }
  const componentId = requireId(descriptor.componentId, "");
  const runtimePackage = descriptor.renderTargetKind === "trusted_local_bundle";
  if (runtimePackage) {
    if (typeof descriptor.rendererId !== "string" ||
      !/^[A-Za-z0-9_.+-]{1,128}$/u.test(descriptor.rendererId) ||
      ["__proto__", "prototype", "constructor"].includes(descriptor.rendererId)) invalid("invalid runtime renderer export");
  } else requireId(descriptor.rendererId, "");
  const targets = manifest.content?.render_targets;
  const surfaces = manifest.content?.surfaces;
  const profiles = manifest.viewport_styles?.profiles;
  if (!Array.isArray(targets) || !Array.isArray(surfaces) || !Array.isArray(profiles)) {
    invalid("missing local surface or viewport metadata");
  }
  const targetIds = new Set(targets.filter((target) =>
    runtimePackage
      ? target.kind === "trusted_local_bundle" && target.export_id === descriptor.rendererId
      : target.kind === "host_builtin" && target.renderer_id === descriptor.rendererId)
    .map((target) => target.render_target_id));
  const viewIds = new Set();
  const styleIds = new Set();
  for (const surface of surfaces) {
    if (!targetIds.has(surface.render_target_id)) continue;
    const surfaceId = requireId(surface.surface_id, `${componentId}.surface.`);
    if (!Array.isArray(surface.host_kinds) || surface.host_kinds.length === 0 ||
      surface.host_kinds.some((kind) => !HOST_KINDS.has(kind))) {
      invalid("invalid local surface host kinds");
    }
    // This is the author compiler's runtime_view_id mapping, not a remote grant.
    const suffix = surfaceId.slice(`${componentId}.surface.`.length);
    for (const host of surface.host_kinds) viewIds.add(requireId(`${componentId}.view.${suffix}.${host}`, `${componentId}.view.`));
    for (const profile of profiles) {
      if (profile.target_surface_id !== surfaceId) continue;
      if (!Array.isArray(profile.host_kinds) || profile.host_kinds.length === 0 ||
        profile.host_kinds.some((kind) => !surface.host_kinds.includes(kind))) {
        invalid("viewport style does not belong to its local surface");
      }
      styleIds.add(requireId(profile.style_profile_id, `${componentId}.style.`));
    }
  }
  if (viewIds.size === 0 || styleIds.size === 0 || viewIds.size > 32 || styleIds.size > 32)
    invalid("renderer has no bounded local supported surface");
  const key = createHash("sha256").update(JSON.stringify([
    componentId, manifest.component_version, descriptor.rendererId,
  ])).digest("hex").slice(0, 32);
  return {
    component_id: componentId,
    component_version: manifest.component_version,
    renderer_id: descriptor.rendererId,
    view_ids: [...viewIds].sort(),
    viewport_style_ids: [...styleIds].sort(),
    script_path: `component-author/renderer_${key}.js`,
    style_path: `component-author/renderer_${key}.css`,
  };
}

export function componentRealmDiagnosticsAlias(diagnosticsPath = DEFAULT_DIAGNOSTICS) {
  return {
    name: "component-realm-exact-diagnostics",
    setup(builder) {
      builder.onResolve({ filter: /yichen-diagnostics\.(?:js|ts)$/ }, (args) => {
        const candidate = resolve(args.resolveDir, args.path).replace(/\.js$/u, ".ts");
        return candidate === DIAGNOSTICS_SOURCE ? { path: diagnosticsPath } : undefined;
      });
    },
  };
}

export function componentRealmToolAliases(overrides = new Map()) {
  const aliases = new Map(TOOL_ALIASES);
  if (!(overrides instanceof Map)) invalid("tool alias overrides must be an explicit framework map");
  for (const [source, replacement] of overrides) {
    if (!TOOL_ALIAS_SOURCES.has(source) || typeof replacement !== "string") invalid("unknown framework tool alias");
    aliases.set(source, replacement);
  }
  return {
    name: "component-realm-exact-tool-providers",
    setup(builder) {
      builder.onResolve({ filter: /\.(?:js|ts)$/ }, (args) => {
        const candidate = resolve(args.resolveDir, args.path).replace(/\.js$/u, ".ts");
        const replacement = aliases.get(candidate);
        return replacement === undefined ? undefined : { path: replacement };
      });
    },
  };
}

export function componentRealmSdkAliases(overrides = new Map()) {
  return {
    name: "component-realm-exact-author-sdk",
    setup(builder) {
      builder.onResolve({ filter: /^@yichen\/component-sdk(?:\/|$)/ }, (args) => {
        const path = resolveComponentAuthorSdkImport(args.path);
        return path === undefined
          ? { errors: [{ text: "Unknown component author SDK import." }] }
          : { path: overrides.get(path) ?? path };
      });
    },
  };
}

export function assertComponentRealmInputs(metafile) {
  for (const input of Object.keys(metafile.inputs)) {
    const path = input.replaceAll("\\", "/");
    if (path.includes("@tauri-apps/") ||
      /apps\/yichen-desktop-ui\/src\/platform\//u.test(path) ||
      /apps\/yichen-desktop-ui\/src\/diagnostics\/yichen-diagnostics\.ts$/u.test(path) ||
      /apps\/yichen-desktop-ui\/src\/components\/component-author-runtime\.ts$/u.test(path) ||
      /apps\/yichen-remote-client\/frontend\/src\/native\.ts$/u.test(path)) {
      invalid(`main-realm dependency is not permitted: ${path}`);
    }
  }
}

export async function buildComponentAuthorAssets({
  output,
  systemRoot,
  packageRoot,
  entryPath,
  diagnosticsPath = DEFAULT_DIAGNOSTICS,
  toolAliasOverrides = new Map(),
  sharedRendererEntry = false,
  development = false,
} = {}) {
  if (typeof output !== "string") invalid("missing owned frontend output");
  if (packageRoot !== undefined && (systemRoot !== undefined || typeof entryPath !== "string"))
    invalid("runtime author root needs an explicit framework realm entry and no builtin scan");
  const descriptors = packageRoot === undefined
    ? await discoverAuthorRenderers({ systemRoot })
    : await discoverAuthorPackageRenderers({ packageRoot });
  if (typeof sharedRendererEntry !== "boolean" || sharedRendererEntry && packageRoot === undefined)
    invalid("shared renderer entry requires one captured author package");
  const realmEntryPath = await resolveRegularFileWithin(
    repositoryRoot, resolve(entryPath ?? DEFAULT_ENTRY), "framework component realm entry",
  );
  const realmDiagnosticsPath = await resolveRegularFileWithin(
    repositoryRoot, resolve(diagnosticsPath), "framework component realm diagnostics",
  );
  if (!(toolAliasOverrides instanceof Map)) invalid("tool alias overrides must be an explicit framework map");
  const verifiedAliases = new Map();
  for (const [source, replacement] of toolAliasOverrides) {
    if (!TOOL_ALIAS_SOURCES.has(source) || typeof replacement !== "string") invalid("unknown framework tool alias");
    verifiedAliases.set(source, await resolveRegularFileWithin(
      repositoryRoot, resolve(replacement), "framework component tool adapter",
    ));
  }
  // Local candidates retain their requirements. Actual opening still requires
  // the Host's bound support, publication and current member use.
  if (descriptors.length > 128) invalid("too many local author renderers");
  const manifests = new Map();
  const entries = [];
  let sharedScriptPath;
  let sharedStylePath;
  const sharedStyles = [];
  if (sharedRendererEntry) {
    for (const descriptor of descriptors) {
      if (descriptor.entryPath !== descriptors[0].entryPath || descriptor.manifestPath !== descriptors[0].manifestPath)
        invalid("shared renderers must belong to one captured frontend");
      const css = await readFile(descriptor.stylePath);
      if (!sharedStyles.some(existing => existing.equals(css))) sharedStyles.push(css);
    }
  }
  const sharedCss = Buffer.concat(sharedStyles.flatMap((css, index) => index === 0 ? [css] : [Buffer.from("\n"), css]));
  const identity = descriptor => ({ componentId: descriptor.componentId, rendererId: descriptor.rendererId,
    styleScope: descriptor.styleScope, toolRequirements: descriptor.toolRequirements });
  await mkdir(resolve(output, "component-author"), { recursive: true });
  for (const descriptor of descriptors) {
    if (!manifests.has(descriptor.manifestPath)) {
      manifests.set(descriptor.manifestPath,
        JSON.parse(await readFile(descriptor.manifestPath, "utf8")));
    }
    const entry = authorAssetMetadata(descriptor, manifests.get(descriptor.manifestPath));
    const source = sharedRendererEntry ? [
      `import { componentRenderers } from ${JSON.stringify(descriptor.entryPath)};`,
      `import { mountComponentLocalBundleRenderers } from ${JSON.stringify(realmEntryPath)};`,
      `void mountComponentLocalBundleRenderers(${JSON.stringify(descriptors.map(identity))}, componentRenderers);`,
    ].join("\n") : [
      `import { componentRenderers } from ${JSON.stringify(descriptor.entryPath)};`,
      `import { mountComponentAuthorRenderer } from ${JSON.stringify(realmEntryPath)};`,
      `void mountComponentAuthorRenderer(${JSON.stringify({
        componentId: descriptor.componentId, rendererId: descriptor.rendererId,
        styleScope: descriptor.styleScope, toolRequirements: descriptor.toolRequirements,
      })}, componentRenderers[${JSON.stringify(descriptor.rendererId)}]);`,
    ].join("\n");
    if (sharedScriptPath === undefined) {
      const result = await build({
      stdin: { contents: source, resolveDir: repositoryRoot, sourcefile: "component-author-entry.tsx", loader: "tsx" },
      outfile: resolve(output, entry.script_path), write: false,
      bundle: true, splitting: false, format: "iife", target: ["chrome105"],
      loader: { ".png": "dataurl" },
      jsx: "automatic", minify: !development, metafile: true,
      define: { "process.env.NODE_ENV": JSON.stringify(development ? "development" : "production") },
      plugins: [componentRealmSdkAliases(verifiedAliases), componentRealmDiagnosticsAlias(realmDiagnosticsPath), componentRealmToolAliases(verifiedAliases), componentCssTextPlugin()],
    });
      assertComponentRealmInputs(result.metafile);
      if (result.outputFiles.length !== 1 || result.outputFiles[0].contents.length > 8 * 1024 * 1024 ||
        Object.values(result.metafile.outputs).some(output => output.imports.length !== 0)) {
        const largestInputs = Object.values(result.metafile.outputs)
          .flatMap(output => Object.entries(output.inputs))
          .sort((left, right) => right[1].bytesInOutput - left[1].bytesInOutput)
          .slice(0, 6).map(([path, input]) => `${path}:${input.bytesInOutput}`).join(", ");
        invalid(`author script is not one bounded local asset (${descriptor.componentId}: ${result.outputFiles.length} outputs, ${result.outputFiles.reduce((size, file) => size + file.contents.length, 0)} bytes; largest inputs: ${largestInputs})`);
      }
      await writeFile(resolve(output, entry.script_path), result.outputFiles[0].contents);
      if (sharedRendererEntry) sharedScriptPath = entry.script_path;
    }
    const css = sharedRendererEntry ? sharedCss : await readFile(descriptor.stylePath);
    if (css.length > 1024 * 1024) invalid("author stylesheet is too large");
    if (sharedStylePath === undefined) {
      await writeFile(resolve(output, entry.style_path), css);
      if (sharedRendererEntry) sharedStylePath = entry.style_path;
    }
    entries.push(sharedRendererEntry ? { ...entry, script_path: sharedScriptPath, style_path: sharedStylePath } : entry);
  }
  const catalog = { schema_version: 1, entries };
  const catalogBytes = Buffer.from(JSON.stringify(catalog));
  if (catalogBytes.length > 256 * 1024) invalid("local author index is too large");
  await writeFile(resolve(output, "component-author/catalog.json"), catalogBytes);
  return { catalog, unsupportedRendererCount: 0 };
}
