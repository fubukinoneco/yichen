import { createHash } from "node:crypto";
import {
  lstat,
  mkdir,
  mkdtemp,
  readFile,
  realpath,
  writeFile,
} from "node:fs/promises";
import {
  dirname,
  extname,
  isAbsolute,
  relative,
  resolve,
  sep,
} from "node:path";
import { pathToFileURL } from "node:url";

import JSZip from "jszip";
import { buildComponentAuthorAssets } from "./build-component-author-assets.mjs";
import { buildPrivateToolWorkers } from "./build-private-tool-workers.mjs";
import {
  discoverAuthorPackageRenderers,
  repositoryRoot,
} from "./generate-component-renderers.mjs";

const VERSION = 1;
const DESCRIPTOR = "component-runtime.json";
const MAX_TOTAL = 64 * 1024 * 1024;
const MAX_MEMBERS = 256;
const MAX_DESCRIPTOR = 2 * 1024 * 1024;
const MAX_METADATA = 256 * 1024;
const MAX_CODE = 8 * 1024 * 1024;
const MAX_STYLE = 1024 * 1024;
const SDK_VERSION = "component-author-sdk-v1";
const RENDERER_VERSION = "component-native-realm-v1";
const WORKER_VERSION = "private-tool-classic-worker-v1";
const WORKER_PROFILE = "private-tool-no-ambient-v1";
const DESKTOP_SOURCE = resolve(repositoryRoot, "apps/yichen-desktop-ui/src");

/** Fixed framework preset; author packages cannot select their own host bridge. */
export function localComponentRuntimePreset() {
  return {
    rendererEntryPath: resolve(DESKTOP_SOURCE, "components/component-local-bundle-entry.tsx"),
    rendererDiagnosticsPath: resolve(repositoryRoot,
      "apps/yichen-remote-client/frontend/src/component-author-diagnostics.ts"),
    toolAliasOverrides: new Map([
      ["components/component-standard-tools/component-user-data.ts", "components/component-local-bundle-user-data.ts"],
      ["components/component-standard-tools/llm-workbench.ts", "components/component-local-bundle-workbench.ts"],
      ["tools/system-file-picker.ts", "components/component-local-bundle-staged-files.ts"],
    ].map(([source, replacement]) => [resolve(DESKTOP_SOURCE, source), resolve(DESKTOP_SOURCE, replacement)])),
  };
}
const digest = (bytes) => createHash("sha256").update(bytes).digest("hex");
const fail = (reason) => {
  throw new Error(`component runtime package: ${reason}`);
};
const within = (root, path) => {
  const value = relative(root, path);
  return value !== ".." && !value.startsWith(`..${sep}`) && !isAbsolute(value);
};

export function assertRuntimePackagePath(path) {
  if (
    typeof path !== "string" ||
    path.length === 0 ||
    path.length > 1024 ||
    !/^[\x00-\x7f]+$/u.test(path) ||
    path.split("/").length > 32
  )
    fail("invalid archive leaf");
  for (const part of path.split("/")) {
    if (
      !/^[A-Za-z0-9_-][A-Za-z0-9_.-]{0,239}$/u.test(part) ||
      part.endsWith(".") ||
      /^(?:CON|PRN|AUX|NUL|COM[1-9]|LPT[1-9])(?:\.|$)/iu.test(part)
    )
      fail("noncanonical archive leaf");
  }
}

async function regularWithin(root, path, max) {
  const candidate = resolve(root, path);
  if (!within(root, candidate) || candidate === root)
    fail("file escapes its captured root");
  let cursor = candidate;
  while (cursor !== root) {
    const stats = await lstat(cursor);
    if (stats.isSymbolicLink())
      fail("reparse or symbolic source is not permitted");
    cursor = dirname(cursor);
  }
  const resolved = await realpath(candidate);
  const stats = await lstat(resolved);
  if (!within(root, resolved) || !stats.isFile() || stats.size > max)
    fail("file is not a bounded regular leaf");
  const bytes = await readFile(resolved);
  if (bytes.length === 0 || bytes.length > max)
    fail("empty or excessive asset");
  return bytes;
}

async function ownedOutputParent(path) {
  const parent = dirname(resolve(path));
  if (!within(repositoryRoot, parent))
    fail("output parent escapes the workspace");
  let cursor = parent;
  for (;;) {
    try {
      const info = await lstat(cursor);
      if (info.isSymbolicLink() || !info.isDirectory())
        fail("output ancestry is not a regular directory");
    } catch (error) {
      if (error.code !== "ENOENT") throw error;
    }
    const next = dirname(cursor);
    if (next === cursor) break;
    cursor = next;
  }
  await mkdir(parent, { recursive: true });
  if (!within(repositoryRoot, await realpath(parent)))
    fail("output parent escaped workspace");
  return parent;
}

function utf8(bytes) {
  const text = new TextDecoder("utf-8", {
    fatal: true,
    ignoreBOM: true,
  }).decode(bytes);
  if (text.includes("\0") || text.startsWith("\uFEFF"))
    fail("noncanonical text asset");
  return text;
}

function json(bytes) {
  return JSON.parse(utf8(bytes));
}

function jsonBytes(value) {
  return Buffer.from(`${JSON.stringify(value, null, 2)}\n`);
}

/**
 * Assembles existing compiler outputs. It never evaluates author JavaScript,
 * calls an AI provider, registers permissions, or installs into a live app.
 */
export async function assembleComponentRuntimePackage({
  packageRoot,
  rendererOutput,
  rendererCatalog,
  workerOutput,
  workerCatalog = null,
  imageAssets = [],
  output,
} = {}) {
  if (
    typeof packageRoot !== "string" ||
    typeof rendererOutput !== "string" ||
    typeof output !== "string" ||
    extname(output) !== ".zip"
  )
    fail("missing explicit package, renderer output, or ZIP output");
  const descriptors = await discoverAuthorPackageRenderers({ packageRoot });
  const root = await realpath(resolve(packageRoot));
  const rendered = await realpath(resolve(rendererOutput));
  const destination = resolve(output);
  if (!within(repositoryRoot, destination) || within(root, destination))
    fail("ZIP output must be workspace-owned and outside the author source");
  // Reuse the original import, feature, style and export-map validator even
  // when an integration caller supplies an already built catalog.
  const manifestBytes = await regularWithin(
    root,
    "component.json",
    MAX_METADATA,
  );
  const manifest = json(manifestBytes);
  if (
    manifest.trust_level !== "trusted_local" ||
    typeof manifest.provider_id !== "string" ||
    typeof manifest.component_version !== "string" ||
    manifest.component_version.length > 32 ||
    !/^\d+\.\d+\.\d+(?:-[0-9A-Za-z.-]+)?(?:\+[0-9A-Za-z.-]+)?$/u.test(
      manifest.component_version,
    )
  )
    fail("invalid runtime author identity or version");
  if (
    rendererCatalog?.schema_version !== 1 ||
    !Array.isArray(rendererCatalog.entries) ||
    rendererCatalog.entries.length !== descriptors.length
  )
    fail("renderer catalog does not close the author package");
  if (!Array.isArray(imageAssets) || imageAssets.length > 128)
    fail("invalid image input list");

  const members = new Map();
  const declarations = new Map();
  const add = (path, role, mime, bytes) => {
    assertRuntimePackagePath(path);
    const prior = members.get(path);
    if (prior !== undefined) {
      if (
        !prior.equals(bytes) ||
        declarations.get(path).role !== role ||
        declarations.get(path).mime !== mime
      )
        fail("conflicting asset declaration");
      return path;
    }
    if (
      [...members.keys()].some(
        (existing) =>
          existing.toLowerCase() === path.toLowerCase() ||
          existing.toLowerCase().startsWith(`${path.toLowerCase()}/`) ||
          path.toLowerCase().startsWith(`${existing.toLowerCase()}/`),
      )
    )
      fail("duplicate or file/directory asset alias");
    if (!Buffer.isBuffer(bytes)) bytes = Buffer.from(bytes);
    if (role !== "image") utf8(bytes);
    members.set(path, bytes);
    declarations.set(path, {
      path,
      role,
      mime,
      sha256: digest(bytes),
      size_bytes: bytes.length,
    });
    return path;
  };
  add("component.json", "author_manifest", "application/json", manifestBytes);
  for (const path of ["README.md", "COMPONENT.md"]) {
    add(
      path,
      "documentation",
      "text/markdown",
      await regularWithin(root, path, MAX_METADATA),
    );
  }
  const schemaRefs = new Set([
    manifest.instance_rules?.status_summary?.schema_ref,
    ...(manifest.content?.content_tools ?? []).flatMap((tool) => [
      tool.input_schema_ref,
      tool.output_schema_ref,
    ]),
  ]);
  for (const path of [...schemaRefs].sort()) {
    assertRuntimePackagePath(path);
    if (!path.startsWith("schemas/") || !path.endsWith(".json"))
      fail("invalid schema reference");
    const bytes = await regularWithin(root, path, MAX_METADATA);
    const schema = json(bytes);
    if (schema === null || Array.isArray(schema) || typeof schema !== "object")
      fail("schema must be an object");
    add(path, "schema", "application/json", bytes);
  }
  const usedRenderers = new Set();
  const renderers = [];
  for (const target of manifest.content.render_targets) {
    const entries = rendererCatalog.entries.filter(
      (entry) =>
        entry.component_id === manifest.component_id &&
        entry.component_version === manifest.component_version &&
        entry.renderer_id === target.export_id,
    );
    if (
      target.kind !== "trusted_local_bundle" ||
      entries.length !== 1 ||
      usedRenderers.has(entries[0])
    )
      fail("renderer export tuple mismatch");
    const entry = entries[0];
    usedRenderers.add(entry);
    assertRuntimePackagePath(entry.script_path);
    assertRuntimePackagePath(entry.style_path);
    const script = await regularWithin(rendered, entry.script_path, MAX_CODE);
    const style = await regularWithin(rendered, entry.style_path, MAX_STYLE);
    utf8(script);
    utf8(style);
    const script_path = add(
      `renderers/${digest(script)}.js`,
      "renderer_script",
      "text/javascript",
      script,
    );
    const style_path = add(
      `renderers/${digest(style)}.css`,
      "renderer_style",
      "text/css",
      style,
    );
    renderers.push({
      render_target_id: target.render_target_id,
      bundle_id: target.bundle_id,
      export_id: target.export_id,
      script_path,
      style_path,
    });
  }
  renderers.sort((left, right) =>
    left.render_target_id < right.render_target_id
      ? -1
      : left.render_target_id > right.render_target_id
        ? 1
        : 0,
  );

  let private_tools = null;
  if (workerCatalog !== null) {
    if (
      typeof workerOutput !== "string" ||
      workerCatalog.schema_version !== 1 ||
      workerCatalog.runtime_version !== WORKER_VERSION ||
      workerCatalog.csp_profile !== WORKER_PROFILE ||
      !Array.isArray(workerCatalog.modules) ||
      workerCatalog.modules.length === 0 ||
      workerCatalog.modules.length > 128
    )
      fail("invalid private Worker compiler output");
    const workers = await realpath(resolve(workerOutput));
    for (const [key, path] of [
      [
        "bootstrap_prefix",
        "assets/private-tool-workers/bootstrap-prefix.js.txt",
      ],
      [
        "bootstrap_suffix",
        "assets/private-tool-workers/bootstrap-suffix.js.txt",
      ],
    ]) {
      const entry = workerCatalog[key];
      if (entry?.path !== path) fail("unexpected Worker bootstrap path");
      const bytes = await regularWithin(workers, path, MAX_METADATA);
      if (entry.sha256 !== digest(bytes) || entry.size_bytes !== bytes.length)
        fail("Worker bootstrap compiler output changed");
      add(path, "private_tool_bootstrap", "text/plain", bytes);
    }
    const modules = [];
    for (const module of workerCatalog.modules) {
      assertRuntimePackagePath(module.worker_path);
      if (
        module.component_id !== manifest.component_id ||
        module.worker_path !==
          `assets/private-tool-workers/${module.worker_sha256}.js`
      )
        fail("cross-component Worker compiler output");
      const bytes = await regularWithin(workers, module.worker_path, MAX_CODE);
      if (
        digest(bytes) !== module.worker_sha256 ||
        bytes.length !== module.size_bytes ||
        !Array.isArray(module.source_files) ||
        module.source_graph_sha256 !==
          digest(Buffer.from(JSON.stringify(module.source_files)))
      )
        fail("Worker bytes or provenance changed");
      add(module.worker_path, "private_tool_worker", "text/javascript", bytes);
      modules.push({
        module_ref: module.module_ref,
        worker_path: module.worker_path,
        worker_sha256: module.worker_sha256,
        size_bytes: module.size_bytes,
        source_graph_sha256: module.source_graph_sha256,
        source_files: module.source_files,
        exports: module.exports,
      });
    }
    private_tools = {
      runtime_version: WORKER_VERSION,
      csp_profile: WORKER_PROFILE,
      bootstrap_prefix_path:
        "assets/private-tool-workers/bootstrap-prefix.js.txt",
      bootstrap_suffix_path:
        "assets/private-tool-workers/bootstrap-suffix.js.txt",
      modules,
    };
  }
  for (const path of imageAssets) {
    assertRuntimePackagePath(path);
    const extension = extname(path).slice(1);
    const mime = {
      png: "image/png",
      jpg: "image/jpeg",
      jpeg: "image/jpeg",
      gif: "image/gif",
      webp: "image/webp",
    }[extension];
    if (mime === undefined) fail("unsupported static image format");
    const bytes = await regularWithin(root, path, MAX_CODE);
    add(`media/${digest(bytes)}.${extension}`, "image", mime, bytes);
  }
  const package_id = `component.${manifest.component_id}.${manifest.component_version.replace(/[^A-Za-z0-9]/gu, "_")}`;
  add(
    "manifest.json",
    "package_manifest",
    "application/json",
    jsonBytes({
      schema_version: VERSION,
      package_id,
      package_kind: "component",
      component_id: manifest.component_id,
      component_version: manifest.component_version,
      author_manifest_file: "component.json",
      runtime_descriptor_file: DESCRIPTOR,
      contains_user_data: false,
      requires_llm_review: true,
      requires_user_confirmation: true,
    }),
  );
  const descriptor = {
    schema_version: VERSION,
    sdk_version: SDK_VERSION,
    renderer_runtime_version: RENDERER_VERSION,
    package_id,
    component_id: manifest.component_id,
    component_version: manifest.component_version,
    provider_id: manifest.provider_id,
    author_manifest_path: "component.json",
    renderers,
    private_tools,
    assets: [...declarations.values()].sort((left, right) =>
      left.path < right.path ? -1 : left.path > right.path ? 1 : 0,
    ),
  };
  const descriptorBytes = jsonBytes(descriptor);
  if (descriptorBytes.length > MAX_DESCRIPTOR)
    fail("runtime descriptor exceeds metadata bound");
  members.set(DESCRIPTOR, descriptorBytes);
  if (
    members.size > MAX_MEMBERS ||
    [...members.values()].reduce((sum, bytes) => sum + bytes.length, 0) >
      MAX_TOTAL
  )
    fail("runtime package exceeds complete expanded bound");
  const orderedMembers = [...members].sort(([left], [right]) =>
    left < right ? -1 : left > right ? 1 : 0,
  );
  const memberDigests = orderedMembers.map(([path, bytes]) => ({
    path,
    sha256: path === DESCRIPTOR ? digest(bytes) : declarations.get(path).sha256,
    size_bytes: bytes.length,
  }));
  const version_digest = digest(Buffer.from(JSON.stringify(memberDigests)));
  const zip = new JSZip();
  for (const [path, bytes] of orderedMembers) {
    zip.file(path, bytes, {
      binary: true,
      createFolders: false,
      date: new Date("1980-01-01T00:00:00Z"),
    });
  }
  // Stored leaves keep every valid bounded compiler output compatible with
  // the native expansion-ratio limit, including very repetitive source text.
  const zipBytes = await zip.generateAsync({
    type: "nodebuffer",
    platform: "DOS",
    compression: "STORE",
    streamFiles: false,
    comment: "",
  });
  if (zipBytes.length > MAX_TOTAL) fail("runtime ZIP exceeds transport bound");
  await ownedOutputParent(destination);
  await writeFile(destination, zipBytes, { flag: "wx" });
  return {
    output: destination,
    descriptor,
    version_digest,
    zip_sha256: digest(zipBytes),
    zip_size_bytes: zipBytes.length,
    member_count: members.size,
  };
}

/** Author-time only. The installed application never calls either compiler. */
export async function buildComponentRuntimePackage({
  packageRoot,
  output,
  rendererEntryPath = localComponentRuntimePreset().rendererEntryPath,
  rendererDiagnosticsPath,
  toolAliasOverrides,
  imageAssets = [],
} = {}) {
  if (
    typeof packageRoot !== "string" ||
    typeof output !== "string" ||
    typeof rendererEntryPath !== "string"
  )
    fail("explicit package, output and framework renderer entry are required");
  const root = await realpath(resolve(packageRoot));
  let hasWorkerDeclaration = false;
  try {
    await lstat(resolve(root, "frontend/tool-workers.json"));
    hasWorkerDeclaration = true;
  } catch (error) {
    if (error.code !== "ENOENT") throw error;
  }
  const buildRoot = resolve(
    repositoryRoot,
    ".validation/component-runtime-author-builds",
  );
  await ownedOutputParent(resolve(buildRoot, "pending"));
  const staging = await mkdtemp(resolve(buildRoot, "package-"));
  const rendererOutput = resolve(staging, "renderer");
  const renderer = await buildComponentAuthorAssets({
    packageRoot,
    output: rendererOutput,
    entryPath: rendererEntryPath,
    ...(rendererDiagnosticsPath === undefined
      ? {}
      : { diagnosticsPath: rendererDiagnosticsPath }),
    toolAliasOverrides: toolAliasOverrides === undefined
      ? (rendererEntryPath === localComponentRuntimePreset().rendererEntryPath
        ? localComponentRuntimePreset().toolAliasOverrides : new Map()) : toolAliasOverrides,
    sharedRendererEntry: rendererEntryPath === localComponentRuntimePreset().rendererEntryPath,
  });
  let workerCatalog = null;
  const workerOutput = resolve(staging, "workers");
  if (hasWorkerDeclaration) {
    const worker = await buildPrivateToolWorkers({
      packageRoot,
      output: workerOutput,
    });
    if (worker.sourcePackageRoot !== root) {
      fail(
        "Worker compiler did not acknowledge the captured author package root",
      );
    }
    workerCatalog = worker.catalog;
  }
  return {
    ...(await assembleComponentRuntimePackage({
      packageRoot,
      rendererOutput,
      rendererCatalog: renderer.catalog,
      workerOutput,
      workerCatalog,
      imageAssets,
      output,
    })),
    build_evidence_root: staging,
  };
}

async function main(args) {
  const options = {};
  const fields = new Map([
    ["--package-root", "packageRoot"],
    ["--output", "output"],
    ["--renderer-entry", "rendererEntryPath"],
    ["--renderer-diagnostics", "rendererDiagnosticsPath"],
  ]);
  for (let index = 0; index < args.length; index += 2) {
    const key = fields.get(args[index]);
    if (
      key === undefined ||
      typeof args[index + 1] !== "string" ||
      options[key] !== undefined
    )
      fail("unknown, repeated, or missing CLI option");
    options[key] = args[index + 1];
  }
  const result = await buildComponentRuntimePackage(options);
  process.stdout.write(
    `${JSON.stringify({
      output: result.output,
      version_digest: result.version_digest,
      zip_sha256: result.zip_sha256,
      zip_size_bytes: result.zip_size_bytes,
      member_count: result.member_count,
      build_evidence_root: result.build_evidence_root,
    })}\n`,
  );
}

if (
  process.argv[1] &&
  import.meta.url === pathToFileURL(resolve(process.argv[1])).href
) {
  main(process.argv.slice(2)).catch((error) => {
    process.stderr.write(`${error.message}\n`);
    process.exitCode = 1;
  });
}
