import { createHash } from "node:crypto";
import {
  lstat,
  mkdir,
  readFile,
  readdir,
  realpath,
  writeFile,
} from "node:fs/promises";
import { dirname, isAbsolute, relative, resolve, sep } from "node:path";
import { build, transform } from "esbuild";
import ts from "typescript";
import {
  discoverAuthorPackageRenderers,
  discoverAuthorRenderers,
  repositoryRoot,
  resolveComponentAuthorSdkImport,
} from "./generate-component-renderers.mjs";

const ASSET_ROOT = "assets/private-tool-workers/";
const RUNTIME = "private-tool-classic-worker-v1";
const MODULE_READONLY_RUNTIME =
  "private-tool-module-readonly-classic-worker-v1";
const PROFILE = "private-tool-no-ambient-v1";
const TEMPLATE_ROOT = resolve(
  repositoryRoot,
  "apps/yichen-desktop-ui/src/platform",
);
const USER_DATA_FACADE = resolve(
  repositoryRoot,
  "apps/yichen-desktop-ui/src/components/component-standard-tools/component-user-data.ts",
);
const PURE_TOOL_PROJECTION = resolve(
  TEMPLATE_ROOT,
  "private-tool-worker-pure-tools.ts",
);
const PURE_TOOL_SOURCE_NAMES = new Map([
  [PURE_TOOL_PROJECTION, "sdk/private-tool-worker-pure-tools.ts"],
  [
    resolve(
      repositoryRoot,
      "apps/yichen-desktop-ui/src/tools/component-user-data/document-store.ts",
    ),
    "sdk/component-user-data-document-store.ts",
  ],
]);
const MAX_MODULE_BYTES = 8 * 1024 * 1024;
const MAX_TOTAL_BYTES = 64 * 1024 * 1024;
const digest = (bytes) => createHash("sha256").update(bytes).digest("hex");
const fail = (message) => {
  throw new Error(`private tool workers: ${message}`);
};
const record = (value) =>
  value !== null && typeof value === "object" && !Array.isArray(value);
const exact = (value, names) =>
  record(value) &&
  Object.keys(value).length === names.length &&
  names.every((name) => Object.hasOwn(value, name));
const within = (root, path) => {
  const part = relative(root, path);
  return part !== ".." && !part.startsWith(`..${sep}`) && !isAbsolute(part);
};
const bindingKey = (item) =>
  JSON.stringify([
    item.package_id,
    item.package_version,
    item.handler_ref,
    item.host_operation,
  ]);
const ref = (value) =>
  typeof value === "string" && /^[a-z][a-z0-9_.-]{0,191}$/u.test(value);
const opaqueRef = (value) =>
  typeof value === "string" &&
  /^[A-Za-z0-9][A-Za-z0-9._:@-]{0,191}$/u.test(value);
const exportName = (value) =>
  typeof value === "string" &&
  /^[A-Za-z_$][A-Za-z0-9_$]{0,127}$/u.test(value) &&
  !["__proto__", "prototype", "constructor"].includes(value);

async function regularWithin(root, path) {
  if (!within(root, path)) fail(`source escapes its component: ${path}`);
  let cursor = path;
  while (cursor !== root) {
    if (!within(root, cursor)) fail("source ancestry escapes component");
    if ((await lstat(cursor)).isSymbolicLink())
      fail(`symbolic source is not permitted: ${cursor}`);
    cursor = dirname(cursor);
  }
  const resolved = await realpath(path);
  if (!within(root, resolved) || !(await lstat(resolved)).isFile())
    fail(`not a regular bounded source: ${path}`);
  return resolved;
}

/** Static imports must close at build time; caller code is never executed here. */
export function assertPrivateToolWorkerSource(source, path) {
  const tree = ts.createSourceFile(
    path,
    source,
    ts.ScriptTarget.Latest,
    true,
    path.endsWith(".ts") ? ts.ScriptKind.TS : ts.ScriptKind.JS,
  );
  if (tree.parseDiagnostics.length !== 0)
    fail(`source cannot be parsed: ${path}`);
  const visit = (node) => {
    if (
      ts.isImportEqualsDeclaration(node) ||
      (ts.isMetaProperty(node) &&
        node.keywordToken === ts.SyntaxKind.ImportKeyword) ||
      (ts.isCallExpression(node) &&
        (node.expression.kind === ts.SyntaxKind.ImportKeyword ||
          (ts.isIdentifier(node.expression) &&
            node.expression.text === "require")))
    )
      fail(`runtime module loading is not permitted: ${path}`);
    ts.forEachChild(node, visit);
  };
  visit(tree);
}

export function validatePrivateToolWorkerDeclaration(value, componentId) {
  return validateWorkerDeclaration(value, componentId, "component_id");
}

export function validateModuleReadonlyWorkerDeclaration(value, moduleId) {
  return validateWorkerDeclaration(value, moduleId, "module_id");
}

function validateWorkerDeclaration(value, ownerId, ownerField) {
  if (
    !exact(value, ["schema_version", ownerField, "modules"]) ||
    value.schema_version !== 1 ||
    value[ownerField] !== ownerId ||
    !ref(ownerId) ||
    !Array.isArray(value.modules) ||
    value.modules.length < 1 ||
    value.modules.length > 128
  )
    fail(`invalid ${ownerField} tool-workers declaration`);
  const modules = new Set();
  for (const module of value.modules) {
    if (
      !exact(module, ["module_ref", "entry", "exports"]) ||
      !ref(module.module_ref) ||
      !module.module_ref.startsWith(`${ownerId}.`) ||
      modules.has(module.module_ref) ||
      typeof module.entry !== "string" ||
      !/^[A-Za-z0-9_./-]+\.(?:ts|js|mjs)$/u.test(module.entry) ||
      module.entry
        .split("/")
        .some((part) => part === "" || part === "." || part === "..") ||
      !Array.isArray(module.exports) ||
      module.exports.length < 1 ||
      module.exports.length > 256
    )
      fail("invalid or duplicate module declaration");
    modules.add(module.module_ref);
    const bindings = new Set();
    for (const item of module.exports) {
      if (
        !exact(item, [
          "package_id",
          "package_version",
          "handler_ref",
          "host_operation",
          "export_name",
        ]) ||
        !opaqueRef(item.package_id) ||
        !Number.isSafeInteger(item.package_version) ||
        item.package_version < 1 ||
        !opaqueRef(item.handler_ref) ||
        !opaqueRef(item.host_operation) ||
        !exportName(item.export_name) ||
        bindings.has(bindingKey(item))
      )
        fail("invalid or ambiguous export binding");
      bindings.add(bindingKey(item));
    }
  }
  return value;
}

async function compileModule(
  componentRoot,
  entry,
  authorPackage,
  moduleReadonly = false,
) {
  const sourceBytes = new Map();
  const result = await build({
    absWorkingDir: repositoryRoot,
    entryPoints: [entry],
    outfile: "private-tool-entry.js",
    write: false,
    bundle: true,
    splitting: false,
    format: "esm",
    platform: "browser",
    target: ["chrome105"],
    sourcemap: false,
    minify: false,
    metafile: true,
    logLevel: "silent",
    plugins: [
      {
        name: "private-tool-closed-source",
        setup(builder) {
          builder.onResolve({ filter: /.*/ }, (args) => {
            if (args.kind === "entry-point") return undefined;
            const sdk = resolveComponentAuthorSdkImport(args.path);
            if (moduleReadonly && sdk !== undefined)
              return {
                errors: [
                  {
                    text: "Module readonly Workers cannot import component SDKs.",
                  },
                ],
              };
            if (authorPackage && sdk !== undefined) {
              return sdk === USER_DATA_FACADE
                ? { path: PURE_TOOL_PROJECTION }
                : {
                    errors: [
                      {
                        text: "Private Workers accept only the published pure component-user-data SDK projection.",
                      },
                    ],
                  };
            }
            const resolved = resolve(args.resolveDir, args.path).replace(
              /\.js$/u,
              ".ts",
            );
            if (
              !moduleReadonly &&
              !authorPackage &&
              resolved === USER_DATA_FACADE
            )
              return { path: PURE_TOOL_PROJECTION };
            if (
              !args.path.startsWith(".") ||
              args.path.includes("\\") ||
              args.path.includes("?") ||
              args.path.includes("#")
            )
              return {
                errors: [
                  {
                    text: "Private Workers accept only closed component-relative runtime imports.",
                  },
                ],
              };
            if (
              (moduleReadonly && !within(componentRoot, resolved)) ||
              (authorPackage &&
                (PURE_TOOL_SOURCE_NAMES.has(resolve(args.importer))
                  ? !PURE_TOOL_SOURCE_NAMES.has(resolved)
                  : !within(componentRoot, resolved)))
            )
              return {
                errors: [
                  {
                    text: "Private Worker author imports must stay inside their package or use the fixed pure SDK.",
                  },
                ],
              };
            return undefined;
          });
          builder.onLoad({ filter: /.*/ }, async (args) => {
            const candidate = resolve(args.path);
            const path = await regularWithin(
              !moduleReadonly && PURE_TOOL_SOURCE_NAMES.has(candidate)
                ? repositoryRoot
                : componentRoot,
              candidate,
            );
            if (!/\.(?:ts|js|mjs)$/u.test(path))
              fail(`non-code dependency is not permitted: ${path}`);
            const bytes = await readFile(path);
            if (bytes.length > MAX_MODULE_BYTES)
              fail("source file exceeds module bound");
            const source = new TextDecoder("utf-8", { fatal: true }).decode(
              bytes,
            );
            assertPrivateToolWorkerSource(source, path);
            sourceBytes.set(path, bytes);
            return {
              contents: source,
              loader: path.endsWith(".ts") ? "ts" : "js",
              resolveDir: dirname(path),
            };
          });
        },
      },
    ],
  });
  if (
    result.outputFiles.length !== 1 ||
    Object.keys(result.metafile.outputs).length !== 1
  )
    fail("Worker must close into exactly one JavaScript module");
  const output = Object.values(result.metafile.outputs)[0];
  if (
    output.imports.length !== 0 ||
    sourceBytes.size < 1 ||
    sourceBytes.size > 512
  )
    fail("Worker graph is not a bounded closed module");
  const source_files = [...sourceBytes]
    .map(([path, bytes]) => {
      const normalized = authorPackage
        ? (PURE_TOOL_SOURCE_NAMES.get(path) ??
          `package/${relative(componentRoot, path).split(sep).join("/")}`)
        : relative(repositoryRoot, path).split(sep).join("/");
      if (
        !(authorPackage
          ? PURE_TOOL_SOURCE_NAMES.has(path) || within(componentRoot, path)
          : within(repositoryRoot, path)) ||
        normalized.length > 1024 ||
        Array.from(normalized).some((character) => {
          const code = character.charCodeAt(0);
          return (
            character === "\\" || code < 32 || (code >= 127 && code <= 159)
          );
        })
      )
        fail("invalid catalog source path");
      return { path: normalized, sha256: digest(bytes) };
    })
    .sort((a, b) => (a.path < b.path ? -1 : a.path > b.path ? 1 : 0));
  const transformed = await transform(result.outputFiles[0].text, {
    format: "cjs",
    target: ["chrome105"],
    minify: false,
  });
  assertPrivateToolWorkerSource(transformed.code, "private-tool-bundle.js");
  return { source_files, exports: output.exports, code: transformed.code };
}

/** Builds only immutable packaged assets, never grants or native trust profiles. */
export async function buildPrivateToolWorkers({
  output,
  systemRoot,
  packageRoot,
  moduleRoot,
} = {}) {
  if (typeof output !== "string" || !within(repositoryRoot, resolve(output)))
    fail("missing owned frontend output");
  if (
    packageRoot !== undefined &&
    (systemRoot !== undefined || moduleRoot !== undefined)
  )
    fail("author package and builtin system roots are mutually exclusive");
  if (moduleRoot !== undefined && typeof moduleRoot !== "string")
    fail("invalid builtin Module source root");
  if (packageRoot !== undefined && typeof packageRoot !== "string")
    fail("invalid explicit author package root");
  const descriptors =
    packageRoot === undefined
      ? await discoverAuthorRenderers({ systemRoot })
      : await discoverAuthorPackageRenderers({ packageRoot });
  const sourcePackageRoot =
    packageRoot === undefined ? null : await realpath(resolve(packageRoot));
  const prefix = await readFile(
    resolve(TEMPLATE_ROOT, "private-tool-worker-bootstrap-prefix.js.txt"),
  );
  const suffix = await readFile(
    resolve(TEMPLATE_ROOT, "private-tool-worker-bootstrap-suffix.js.txt"),
  );
  const template = (name, bytes) => ({
    path: `${ASSET_ROOT}${name}`,
    sha256: digest(bytes),
    size_bytes: bytes.length,
  });
  const catalog = {
    schema_version: 1,
    runtime_version: RUNTIME,
    csp_profile: PROFILE,
    bootstrap_prefix: template("bootstrap-prefix.js.txt", prefix),
    bootstrap_suffix: template("bootstrap-suffix.js.txt", suffix),
    modules: [],
  };
  const components = new Map(
    descriptors.map((item) => [item.componentId, dirname(item.manifestPath)]),
  );
  if (
    sourcePackageRoot !== null &&
    (components.size !== 1 ||
      [...components.values()].some((root) => root !== sourcePackageRoot))
  )
    fail("author discovery did not return the captured single package");
  const refs = new Set();
  let totalBytes = 0;
  for (const [componentId, root] of [...components].sort(([a], [b]) =>
    a < b ? -1 : a > b ? 1 : 0,
  )) {
    const declarationPath = resolve(root, "frontend/tool-workers.json");
    let bytes;
    try {
      bytes = await readFile(await regularWithin(root, declarationPath));
    } catch (error) {
      if (error.code === "ENOENT") continue;
      throw error;
    }
    if (bytes.length > 256 * 1024) fail("component declaration is too large");
    const declaration = validatePrivateToolWorkerDeclaration(
      JSON.parse(bytes.toString("utf8")),
      componentId,
    );
    for (const module of declaration.modules) {
      if (refs.has(module.module_ref) || catalog.modules.length >= 128)
        fail("duplicate or excessive modules");
      refs.add(module.module_ref);
      const entry = await regularWithin(root, resolve(root, module.entry));
      const built = await compileModule(
        root,
        entry,
        sourcePackageRoot !== null,
      );
      if (
        module.exports.some(
          (item) => !built.exports.includes(item.export_name),
        ) ||
        built.exports.length > 64
      )
        fail("declared export is absent from the closed Worker module");
      const worker = Buffer.concat([prefix, Buffer.from(built.code), suffix]);
      totalBytes += worker.length;
      if (worker.length > MAX_MODULE_BYTES || totalBytes > MAX_TOTAL_BYTES)
        fail("packaged Workers exceed their byte bounds");
      const worker_sha256 = digest(worker);
      const worker_path = `${ASSET_ROOT}${worker_sha256}.js`;
      await mkdir(resolve(output, ASSET_ROOT), { recursive: true });
      await writeFile(resolve(output, worker_path), worker);
      catalog.modules.push({
        component_id: componentId,
        module_ref: module.module_ref,
        worker_path,
        worker_sha256,
        size_bytes: worker.length,
        source_graph_sha256: digest(
          Buffer.from(JSON.stringify(built.source_files)),
        ),
        source_files: built.source_files,
        exports: module.exports,
      });
    }
  }
  catalog.modules.sort((a, b) =>
    a.module_ref < b.module_ref ? -1 : a.module_ref > b.module_ref ? 1 : 0,
  );
  const catalogBytes = Buffer.from(JSON.stringify(catalog));
  if (catalogBytes.length > 2 * 1024 * 1024)
    fail("Worker catalog exceeds its byte bound");
  await mkdir(resolve(output, ASSET_ROOT), { recursive: true });
  await writeFile(resolve(output, catalog.bootstrap_prefix.path), prefix);
  await writeFile(resolve(output, catalog.bootstrap_suffix.path), suffix);
  await writeFile(resolve(output, ASSET_ROOT, "catalog.json"), catalogBytes);
  let moduleReadonlyCatalog = null;
  if (packageRoot === undefined) {
    const modulesRoot =
      moduleRoot === undefined
        ? systemRoot === undefined
          ? resolve(repositoryRoot, "tool_packages/modules")
          : null
        : resolve(moduleRoot);
    const modulePrefix = await readFile(
      resolve(
        TEMPLATE_ROOT,
        "private-tool-module-readonly-bootstrap-prefix.js.txt",
      ),
    );
    const moduleSuffix = await readFile(
      resolve(
        TEMPLATE_ROOT,
        "private-tool-module-readonly-bootstrap-suffix.js.txt",
      ),
    );
    moduleReadonlyCatalog = {
      schema_version: 1,
      runtime_version: MODULE_READONLY_RUNTIME,
      csp_profile: PROFILE,
      bootstrap_prefix: template(
        "module-readonly-bootstrap-prefix.js.txt",
        modulePrefix,
      ),
      bootstrap_suffix: template(
        "module-readonly-bootstrap-suffix.js.txt",
        moduleSuffix,
      ),
      modules: [],
    };
    let owners = [];
    if (modulesRoot !== null) {
      if (!within(repositoryRoot, modulesRoot))
        fail("Module source root escapes repository");
      try {
        if ((await lstat(modulesRoot)).isSymbolicLink())
          fail("symbolic Module source root is not permitted");
        owners = await readdir(modulesRoot, { withFileTypes: true });
      } catch (error) {
        if (error.code !== "ENOENT") throw error;
      }
    }
    for (const owner of owners.sort((a, b) =>
      a.name < b.name ? -1 : a.name > b.name ? 1 : 0,
    )) {
      if (!owner.isDirectory() || !ref(owner.name))
        fail("invalid builtin Module source directory");
      const root = await realpath(resolve(modulesRoot, owner.name));
      if (!within(modulesRoot, root))
        fail("Module source directory escapes root");
      const declarationPath = await regularWithin(
        root,
        resolve(root, "frontend/tool-workers.json"),
      );
      const bytes = await readFile(declarationPath);
      if (bytes.length > 256 * 1024) fail("Module declaration is too large");
      const declaration = validateModuleReadonlyWorkerDeclaration(
        JSON.parse(bytes.toString("utf8")),
        owner.name,
      );
      for (const module of declaration.modules) {
        if (
          refs.has(module.module_ref) ||
          moduleReadonlyCatalog.modules.length >= 128
        )
          fail("duplicate or excessive modules");
        refs.add(module.module_ref);
        const entry = await regularWithin(root, resolve(root, module.entry));
        const built = await compileModule(root, entry, false, true);
        if (
          module.exports.some(
            (item) => !built.exports.includes(item.export_name),
          ) ||
          built.exports.length > 64
        )
          fail("declared export is absent from the closed Worker module");
        const worker = Buffer.concat([
          modulePrefix,
          Buffer.from(built.code),
          moduleSuffix,
        ]);
        totalBytes += worker.length;
        if (worker.length > MAX_MODULE_BYTES || totalBytes > MAX_TOTAL_BYTES)
          fail("packaged Workers exceed their byte bounds");
        const worker_sha256 = digest(worker);
        const worker_path = `${ASSET_ROOT}${worker_sha256}.js`;
        await writeFile(resolve(output, worker_path), worker);
        moduleReadonlyCatalog.modules.push({
          module_id: owner.name,
          module_ref: module.module_ref,
          worker_path,
          worker_sha256,
          size_bytes: worker.length,
          source_graph_sha256: digest(
            Buffer.from(JSON.stringify(built.source_files)),
          ),
          source_files: built.source_files,
          exports: module.exports,
        });
      }
    }
    moduleReadonlyCatalog.modules.sort((a, b) =>
      a.module_ref < b.module_ref ? -1 : a.module_ref > b.module_ref ? 1 : 0,
    );
    const bytes = Buffer.from(JSON.stringify(moduleReadonlyCatalog));
    if (bytes.length > 2 * 1024 * 1024)
      fail("Module Worker catalog exceeds its byte bound");
    await writeFile(
      resolve(output, moduleReadonlyCatalog.bootstrap_prefix.path),
      modulePrefix,
    );
    await writeFile(
      resolve(output, moduleReadonlyCatalog.bootstrap_suffix.path),
      moduleSuffix,
    );
    await writeFile(
      resolve(output, ASSET_ROOT, "module-readonly-catalog.json"),
      bytes,
    );
  }
  return { catalog, sourcePackageRoot, moduleReadonlyCatalog };
}
