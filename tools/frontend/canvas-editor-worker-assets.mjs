import { createHash } from "node:crypto";
import { lstat, mkdir, readFile, realpath, writeFile } from "node:fs/promises";
import { createRequire } from "node:module";
import { dirname, isAbsolute, relative, resolve, sep } from "node:path";
import ts from "typescript";

const repositoryRoot = resolve(import.meta.dirname, "../..");
const dependencyRequire = createRequire(
  resolve(repositoryRoot, "apps/yichen-desktop-ui/package.json"),
);
const PACKAGE = "@hufe921/canvas-editor";
const VERSION = "1.0.5";
const MODULE = "./dist/canvas-editor.js";
const SOURCE_SHA256 =
  "ae3dab44bd68df5c57f5fdce8d275fd178e7db9d9c4469bb142b4a2f14e28d85";
const ASSET_DIRECTORY = `assets/canvas-editor-${VERSION}`;
const BLOB_PREFIX =
  "(self.URL || self.webkitURL).revokeObjectURL(self.location.href);";
const BLOB_TYPE = "text/javascript;charset=utf-8";
const workers = Object.freeze([
  Object.freeze({
    name: "wordCount",
    payload: "ba",
    blob: "xa",
    factory: "Sa",
    bytes: 1418,
    sourceMap: "wordCount-BWZRHbSB.js.map",
    sha256: "c02d2236892c6534a49a2f39414443fdf553944304b35ae2063eef36a0811563",
    factorySha256:
      "35865aa821df5bf40e77a3f01c9081a1cf0cfca93e1daec33625195a9d00ca3e",
  }),
  Object.freeze({
    name: "catalog",
    payload: "Ca",
    blob: "wa",
    factory: "Ta",
    bytes: 1403,
    sourceMap: "catalog-B-cbxN0s.js.map",
    sha256: "c46a750c41ba2e3c88eadb93dcd0f95cae99608cc4cefec418daa353a971d03a",
    factorySha256:
      "19b4b1b057b817cabafd60e3af3d678fbef0ce0528fae26e42138975095640d4",
  }),
  Object.freeze({
    name: "group",
    payload: "Ea",
    blob: "Da",
    factory: "Oa",
    bytes: 372,
    sourceMap: "group-BZtj1M7o.js.map",
    sha256: "a60d5305152f5490b3027b62d7a8c9dbc4a4fc68d7994ffd73ae411387eef784",
    factorySha256:
      "05196a9eb32231934db09864a6e76a2afd7a1d108c535e3b151859ae40a96e11",
  }),
  Object.freeze({
    name: "value",
    payload: "ka",
    blob: "Aa",
    factory: "ja",
    bytes: 7321,
    sourceMap: "value-CLcLo2uw.js.map",
    sha256: "5c70243e4143e7ec7878ec13f0989989f898bb511ecc427e37793498b295b8c3",
    factorySha256:
      "a1784bb1a725a69008bb034c7544d78b4ea8d9a220ac4a720b3660cd575b573a",
  }),
]);
const digest = (value) => createHash("sha256").update(value).digest("hex");
const fail = (message) => {
  throw new Error(`canvas-editor local workers: ${message}`);
};
const within = (parent, path) => {
  const child = relative(parent, path);
  return (
    child !== "" &&
    child !== ".." &&
    !child.startsWith(`..${sep}`) &&
    !isAbsolute(child)
  );
};
const decode = (bytes) =>
  new TextDecoder("utf-8", { fatal: true }).decode(bytes);
const named = (node, name) => ts.isIdentifier(node) && node.text === name;
const text = (node, value) => ts.isStringLiteral(node) && node.text === value;

async function descriptor() {
  const packagePath = await realpath(
    dependencyRequire.resolve(`${PACKAGE}/package.json`),
  );
  const metadata = JSON.parse(decode(await readFile(packagePath)));
  if (
    metadata.name !== PACKAGE ||
    metadata.version !== VERSION ||
    metadata.module !== MODULE ||
    metadata.type !== "module"
  )
    fail(
      `dependency must be the pinned ${PACKAGE}@${VERSION} ESM distribution`,
    );
  const packageRoot = dirname(packagePath);
  const sourcePath = await realpath(resolve(packageRoot, MODULE));
  if (!within(packageRoot, sourcePath) || !(await lstat(sourcePath)).isFile())
    fail("ESM source escapes the resolved package");
  return { packagePath, packageRoot, sourcePath, version: metadata.version };
}

function parse(source, path) {
  const tree = ts.createSourceFile(
    path,
    source,
    ts.ScriptTarget.Latest,
    true,
    ts.ScriptKind.JS,
  );
  if (tree.parseDiagnostics.length !== 0)
    fail(`JavaScript structure cannot be parsed: ${path}`);
  return tree;
}

function assertBlob(node, payload) {
  const conjunction = (value) =>
    ts.isBinaryExpression(value) &&
    value.operatorToken.kind === ts.SyntaxKind.AmpersandAmpersandToken;
  if (!conjunction(node) || !conjunction(node.left))
    fail(`unexpected blob wrapper for ${payload}`);
  const existence = node.left.left,
    blobProperty = node.left.right,
    allocation = node.right;
  if (
    !ts.isBinaryExpression(existence) ||
    existence.operatorToken.kind !== ts.SyntaxKind.LessThanToken ||
    !ts.isTypeOfExpression(existence.left) ||
    !named(existence.left.expression, "self") ||
    !text(existence.right, "u") ||
    !ts.isPropertyAccessExpression(blobProperty) ||
    !named(blobProperty.expression, "self") ||
    blobProperty.name.text !== "Blob" ||
    !ts.isNewExpression(allocation) ||
    !named(allocation.expression, "Blob") ||
    allocation.arguments?.length !== 2
  )
    fail(`unexpected blob wrapper for ${payload}`);
  const [parts, options] = allocation.arguments;
  if (
    !ts.isArrayLiteralExpression(parts) ||
    parts.elements.length !== 2 ||
    !text(parts.elements[0], BLOB_PREFIX) ||
    !named(parts.elements[1], payload) ||
    !ts.isObjectLiteralExpression(options) ||
    options.properties.length !== 1
  )
    fail(`unexpected blob payload binding for ${payload}`);
  const property = options.properties[0];
  if (
    !ts.isPropertyAssignment(property) ||
    !named(property.name, "type") ||
    !text(property.initializer, BLOB_TYPE)
  )
    fail(`unexpected blob MIME wrapper for ${payload}`);
}

function assertClosedPayload(payload, name) {
  const tree = parse(payload, `${name}.js`);
  const visit = (node) => {
    if (
      ts.isImportDeclaration(node) ||
      ts.isImportEqualsDeclaration(node) ||
      ts.isExportDeclaration(node) ||
      ts.isExportAssignment(node) ||
      (ts.isCallExpression(node) &&
        (node.expression.kind === ts.SyntaxKind.ImportKeyword ||
          named(node.expression, "importScripts") ||
          named(node.expression, "fetch"))) ||
      (ts.isNewExpression(node) &&
        (named(node.expression, "Worker") ||
          named(node.expression, "WebSocket") ||
          named(node.expression, "XMLHttpRequest")))
    )
      fail(`payload is not the closed local computation for ${name}`);
    ts.forEachChild(node, visit);
  };
  visit(tree);
}

function inspect(source, sourcePath, dependency) {
  if (typeof source !== "string") fail("source must be UTF-8 JavaScript text");
  if (dependency.version !== VERSION)
    fail(`version mismatch; expected ${VERSION}`);
  if (
    typeof sourcePath !== "string" ||
    !isAbsolute(sourcePath) ||
    resolve(sourcePath) !== dependency.sourcePath
  )
    fail("only the resolved absolute canvas-editor ESM source is admitted");
  const tree = parse(source, sourcePath);
  const printer = ts.createPrinter({
    removeComments: true,
    newLine: ts.NewLineKind.LineFeed,
  });
  const declarations = new Map(),
    functions = new Map(),
    workerConstructions = [];
  for (const statement of tree.statements) {
    if (ts.isVariableStatement(statement))
      for (const declaration of statement.declarationList.declarations) {
        if (!ts.isIdentifier(declaration.name)) continue;
        const name = declaration.name.text;
        const entries = declarations.get(name) ?? [];
        entries.push({ declaration, statement });
        declarations.set(name, entries);
      }
    if (ts.isFunctionDeclaration(statement) && statement.name) {
      const name = statement.name.text,
        entries = functions.get(name) ?? [];
      entries.push(statement);
      functions.set(name, entries);
    }
  }
  const visit = (node) => {
    if (
      ts.isNewExpression(node) &&
      (named(node.expression, "Worker") ||
        (ts.isPropertyAccessExpression(node.expression) &&
          node.expression.name.text === "Worker"))
    )
      workerConstructions.push(node);
    ts.forEachChild(node, visit);
  };
  visit(tree);
  if (workerConstructions.length !== 8)
    fail("expected exactly four paired blob/data Worker constructions");
  const edits = [],
    assets = [],
    factoryNodes = new Set();
  for (const worker of workers) {
    const payloads = declarations.get(worker.payload),
      blobs = declarations.get(worker.blob),
      factories = functions.get(worker.factory);
    if (
      payloads?.length !== 1 ||
      blobs?.length !== 1 ||
      factories?.length !== 1
    )
      fail(`missing or duplicate payload/blob/factory for ${worker.name}`);
    const payload = payloads[0],
      blob = blobs[0],
      factory = factories[0];
    if (
      !payload.declaration.initializer ||
      !ts.isStringLiteral(payload.declaration.initializer)
    )
      fail(`non-string payload for ${worker.name}`);
    if (
      payload.statement !== blob.statement ||
      payload.statement.declarationList.declarations.length !== 2 ||
      payload.statement.declarationList.declarations[0] !==
        payload.declaration ||
      payload.statement.declarationList.declarations[1] !== blob.declaration ||
      (payload.statement.declarationList.flags & ts.NodeFlags.BlockScoped) !==
        0 ||
      tree.statements[tree.statements.indexOf(payload.statement) + 1] !==
        factory
    )
      fail(`unexpected declaration/factory pair for ${worker.name}`);
    const content = payload.declaration.initializer.text;
    if (
      Buffer.byteLength(content) !== worker.bytes ||
      digest(content) !== worker.sha256
    )
      fail(`payload drift for ${worker.name}`);
    if (!blob.declaration.initializer)
      fail(`missing blob wrapper for ${worker.name}`);
    assertBlob(blob.declaration.initializer, worker.payload);
    if (
      !factory.body ||
      factory.parameters.length !== 1 ||
      !named(factory.parameters[0].name, "e") ||
      digest(printer.printNode(ts.EmitHint.Unspecified, factory, tree)) !==
        worker.factorySha256
    )
      fail(`factory wrapper drift for ${worker.name}`);
    assertClosedPayload(content, worker.name);
    factoryNodes.add(factory);
    const path = `${ASSET_DIRECTORY}/${worker.name}.js`;
    const start = payload.statement.getStart(tree),
      end = factory.end;
    let replacement = `function ${worker.factory}(e) {\nreturn new Worker(new URL(${JSON.stringify(`./${path}`)}, globalThis.document.baseURI), { name: e?.name });\n}`;
    // Keep unaffected SDK line positions stable for the original source graph.
    replacement += "\n".repeat(
      source.slice(start, end).split("\n").length -
        replacement.split("\n").length,
    );
    edits.push(Object.freeze({ start, end, replacement }));
    assets.push(
      Object.freeze({
        name: worker.name,
        path,
        sha256: worker.sha256,
        bytes: worker.bytes,
        content,
      }),
    );
  }
  for (const construction of workerConstructions) {
    let parent = construction.parent;
    while (parent && !factoryNodes.has(parent)) parent = parent.parent;
    if (!parent)
      fail(
        "unregistered Worker construction outside the four approved factories",
      );
  }
  if (digest(source) !== SOURCE_SHA256)
    fail("pinned dependency source bytes drifted");
  let contents = source;
  for (const edit of [...edits].sort((a, b) => b.start - a.start))
    contents =
      contents.slice(0, edit.start) +
      edit.replacement +
      contents.slice(edit.end);
  return Object.freeze({
    sourcePath,
    sourceSha256: SOURCE_SHA256,
    version: VERSION,
    contents,
    edits: Object.freeze(edits),
    assets: Object.freeze(assets),
  });
}

/** Read-only inspection for focused build verification; never evaluates SDK code. */
export async function inspectCanvasEditorWorkerSource({
  sourcePath,
  source,
  packageVersion,
}) {
  const dependency = await descriptor();
  if (packageVersion !== dependency.version)
    fail(`version mismatch; expected ${VERSION}`);
  return inspect(source, sourcePath, dependency);
}

async function prepare() {
  const dependency = await descriptor();
  const plan = inspect(
    decode(await readFile(dependency.sourcePath)),
    dependency.sourcePath,
    dependency,
  );
  const sourceMaps = [];
  for (const worker of workers) {
    const path = resolve(dependency.packageRoot, "dist", worker.sourceMap);
    let info;
    try {
      info = await lstat(path);
    } catch (error) {
      if (error.code === "ENOENT") continue;
      throw error;
    }
    if (
      !info.isFile() ||
      info.isSymbolicLink() ||
      (await realpath(path)) !== path ||
      info.size > 1024 * 1024
    )
      fail(
        `worker sourcemap is not a bounded regular same-package file: ${worker.sourceMap}`,
      );
    const content = await readFile(path);
    assertCanvasEditorWorkerSourceMap({
      name: worker.sourceMap,
      source: decode(content),
      packageRoot: dependency.packageRoot,
    });
    sourceMaps.push({
      filename: worker.sourceMap,
      path: `${ASSET_DIRECTORY}/${worker.sourceMap}`,
      bytes: content.byteLength,
      sha256: digest(content),
      content,
    });
  }
  return { dependency, plan, sourceMaps };
}

/** Source maps may describe embedded same-package sources, never add URL/path dependencies. */
export function assertCanvasEditorWorkerSourceMap({
  name,
  source,
  packageRoot,
}) {
  if (!workers.some((worker) => worker.sourceMap === name))
    fail("unregistered worker sourcemap name");
  if (
    typeof packageRoot !== "string" ||
    !isAbsolute(packageRoot) ||
    typeof source !== "string" ||
    Buffer.byteLength(source) > 1024 * 1024
  )
    fail("invalid worker sourcemap source");
  const map = JSON.parse(source);
  if (
    map === null ||
    typeof map !== "object" ||
    Array.isArray(map) ||
    map.version !== 3 ||
    (map.sourceRoot !== undefined && map.sourceRoot !== "") ||
    (map.file !== undefined && map.file !== name.slice(0, -4)) ||
    !Array.isArray(map.sources) ||
    map.sources.length < 1 ||
    map.sources.length > 64 ||
    !Array.isArray(map.sourcesContent) ||
    map.sourcesContent.length !== map.sources.length ||
    map.sourcesContent.some((item) => typeof item !== "string") ||
    !Array.isArray(map.names) ||
    map.names.some((item) => typeof item !== "string") ||
    typeof map.mappings !== "string" ||
    map.sections !== undefined
  )
    fail(
      "worker sourcemap must have bounded embedded sources and no external source root",
    );
  for (const item of map.sources) {
    if (
      typeof item !== "string" ||
      item.length > 1024 ||
      item.includes("\\") ||
      item.includes("\0") ||
      [":", "%", "?", "#"].some((character) => item.includes(character)) ||
      isAbsolute(item) ||
      !within(packageRoot, resolve(packageRoot, "dist", item))
    )
      fail("worker sourcemap source escapes its package");
  }
}

function outputPath(outputRoot) {
  if (typeof outputRoot !== "string" || !isAbsolute(outputRoot))
    fail("frontend outputRoot must be absolute");
  return resolve(outputRoot);
}

async function emit(prepared, outputRoot) {
  const output = outputPath(outputRoot);
  await mkdir(output, { recursive: true });
  const physicalRoot = await realpath(output);
  let directory = physicalRoot;
  for (const part of ASSET_DIRECTORY.split("/")) {
    directory = resolve(directory, part);
    try {
      const info = await lstat(directory);
      if (info.isSymbolicLink() || !info.isDirectory())
        fail(
          "asset directory is not a regular directory below frontend output",
        );
    } catch (error) {
      if (error.code !== "ENOENT") throw error;
      await mkdir(directory);
    }
    if (!within(physicalRoot, await realpath(directory)))
      fail("asset directory escapes frontend output");
  }
  const files = [
    ...prepared.plan.assets.map((asset) => ({
      ...asset,
      filename: `${asset.name}.js`,
    })),
    ...prepared.sourceMaps,
  ];
  const targets = [];
  for (const asset of files) {
    const target = resolve(directory, asset.filename);
    if (!within(directory, target))
      fail("worker asset escapes its fixed output directory");
    try {
      const info = await lstat(target);
      if (
        info.isSymbolicLink() ||
        !info.isFile() ||
        !(await readFile(target)).equals(Buffer.from(asset.content))
      )
        fail(
          `existing worker asset does not match the pinned payload: ${target}`,
        );
    } catch (error) {
      if (error.code !== "ENOENT") throw error;
    }
    targets.push({ target, content: asset.content });
  }
  for (const { target, content } of targets) {
    try {
      await writeFile(target, content, { encoding: "utf8", flag: "wx" });
    } catch (error) {
      if (error.code !== "EEXIST") throw error;
      const info = await lstat(target);
      if (
        info.isSymbolicLink() ||
        !info.isFile() ||
        !(await readFile(target)).equals(Buffer.from(content))
      )
        fail(
          `existing worker asset does not match the pinned payload: ${target}`,
        );
    }
  }
  return Object.freeze({
    package: PACKAGE,
    version: VERSION,
    sourceSha256: SOURCE_SHA256,
    assets: Object.freeze(
      prepared.plan.assets.map(({ content: _content, ...asset }) =>
        Object.freeze(asset),
      ),
    ),
    sourceMaps: Object.freeze(
      prepared.sourceMaps.map(
        ({ content: _content, filename: _filename, ...asset }) =>
          Object.freeze(asset),
      ),
    ),
  });
}

/** Optional explicit emit API; ordinary builds use the plugin's successful onEnd. */
export async function emitCanvasEditorWorkerAssets({ outputRoot }) {
  return emit(await prepare(), outputRoot);
}

/** Only rewrites the pinned SDK ESM module; other libraries' workers are untouched. */
export function createCanvasEditorWorkerAssetsPlugin({ outputRoot }) {
  const output = outputPath(outputRoot);
  let prepared,
    loaded = false;
  return {
    name: "yichen-canvas-editor-local-workers",
    setup(build) {
      build.onStart(async () => {
        prepared = undefined;
        loaded = false;
        prepared = await prepare();
      });
      build.onResolve(
        { filter: /^@hufe921\/canvas-editor(?:\/|$)/ },
        async (args) => {
          if (
            args.path !== PACKAGE &&
            args.path !== `${PACKAGE}/dist/canvas-editor.js`
          )
            fail(`unregistered SDK entry: ${args.path}`);
          if (args.namespace && args.namespace !== "file")
            fail("SDK import is not from the file source graph");
          const from =
            args.resolveDir ||
            build.initialOptions.absWorkingDir ||
            repositoryRoot;
          const localRequire = createRequire(
            resolve(from, "__canvas-worker-resolve__.cjs"),
          );
          const localPackage = await realpath(
            localRequire.resolve(`${PACKAGE}/package.json`),
          );
          if (localPackage !== prepared.dependency.packagePath)
            fail("SDK import resolves to another dependency source");
          return { path: prepared.dependency.sourcePath, namespace: "file" };
        },
      );
      build.onLoad(
        {
          filter:
            /[\\/]@hufe921[\\/]canvas-editor[\\/]dist[\\/]canvas-editor(?:\.js|\.umd\.cjs)$/,
        },
        async (args) => {
          if (
            args.namespace !== "file" ||
            (await realpath(args.path)) !== prepared.dependency.sourcePath
          )
            fail(
              "only the resolved absolute canvas-editor ESM source is admitted",
            );
          loaded = true;
          return {
            contents: prepared.plan.contents,
            loader: "js",
            resolveDir: dirname(prepared.dependency.sourcePath),
            watchFiles: [
              prepared.dependency.packagePath,
              prepared.dependency.sourcePath,
              ...workers.map((worker) =>
                resolve(
                  prepared.dependency.packageRoot,
                  "dist",
                  worker.sourceMap,
                ),
              ),
            ],
          };
        },
      );
      build.onEnd(async (result) => {
        if (
          result.errors.length === 0 &&
          loaded &&
          build.initialOptions.write !== false
        )
          await emit(prepared, output);
      });
    },
  };
}
