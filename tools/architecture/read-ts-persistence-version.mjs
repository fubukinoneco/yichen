import { readFile } from "node:fs/promises";
import { createHash } from "node:crypto";
import ts from "typescript";

function snapshot(source, text, selector) {
  if (selector.startsWith("typescript:items:")) {
    const names = selector.slice("typescript:items:".length).split(",");
    if (!names.length || names.join(",") !== [...new Set(names)].sort().join(",")) throw new Error("Persistence items require sorted unique names");
    const items = names.map((name) => snapshot(source, text, `typescript:declaration:${name}`));
    return { sha256: createHash("sha256").update(JSON.stringify(items)).digest("hex") };
  }
  let node = source;
  let value;
  if (selector !== "typescript:module") {
    const match = /^typescript:(declaration|literal):([A-Za-z_$][A-Za-z0-9_$]*)$/u.exec(selector);
    if (!match) throw new Error("Unsupported TypeScript persistence selector");
    const found = [];
    function visit(current) {
      if ((ts.isVariableDeclaration(current) || ts.isFunctionDeclaration(current)
        || ts.isInterfaceDeclaration(current) || ts.isTypeAliasDeclaration(current)
        || ts.isClassDeclaration(current) || ts.isEnumDeclaration(current))
        && current.name && ts.isIdentifier(current.name) && current.name.text === match[2]) found.push(current);
      ts.forEachChild(current, visit);
    }
    visit(source);
    if (found.length !== 1) throw new Error(`Persistence selector requires one actual declaration: ${selector}`);
    node = found[0];
    const statement = ts.isVariableDeclaration(node) ? node.parent.parent : node;
    if (statement.parent !== source) throw new Error("Persistence selector must be module-level");
    if (match[1] === "literal") {
      if (!ts.isVariableDeclaration(node) || !(node.parent.flags & ts.NodeFlags.Const)
        || node.parent.declarations.length !== 1 || !node.initializer) throw new Error("Persistence literal requires const");
      if (ts.isNumericLiteral(node.initializer) && /^[1-9][0-9]*$/u.test(node.initializer.text)) {
        value = Number(node.initializer.text);
        if (!Number.isSafeInteger(value) || value > 0xffffffff) throw new Error("Persistence integer exceeds u32");
      } else if (ts.isStringLiteral(node.initializer)) value = node.initializer.text;
      else throw new Error("Persistence value requires a string or positive integer literal");
    }
  }
  const printer = ts.createPrinter({ removeComments: true, newLine: ts.NewLineKind.LineFeed });
  const constants = new Map();
  for (const statement of source.statements) {
    if (!ts.isVariableStatement(statement) || !(statement.declarationList.flags & ts.NodeFlags.Const)) continue;
    for (const declaration of statement.declarationList.declarations) {
      if (!ts.isIdentifier(declaration.name) || !/^[A-Z_][A-Z0-9_]*$/u.test(declaration.name.text)) continue;
      const name = declaration.name.text;
      constants.set(name, [...(constants.get(name) ?? []), declaration]);
    }
  }
  const references = (current) => {
    const names = new Set();
    const visit = (child) => { if (ts.isIdentifier(child)) names.add(child.text); ts.forEachChild(child, visit); };
    visit(current); return names;
  };
  const covered = node === source ? new Set(constants.keys()) : new Set(ts.isVariableDeclaration(node) && ts.isIdentifier(node.name) ? [node.name.text] : []);
  const pending = new Set([...references(node)].filter((name) => constants.has(name) && !covered.has(name)));
  const dependencies = new Map();
  while (pending.size) {
    const name = [...pending].sort()[0]; pending.delete(name);
    if (dependencies.has(name)) continue;
    if (constants.get(name).length !== 1 || dependencies.size >= 512) throw new Error(`Ambiguous persistence constant dependency: ${name}`);
    const declaration = constants.get(name)[0];
    dependencies.set(name, printer.printNode(ts.EmitHint.Unspecified, declaration, source));
    for (const referenced of references(declaration))
      if (constants.has(referenced) && !covered.has(referenced) && !dependencies.has(referenced)) pending.add(referenced);
  }
  const normalized = JSON.stringify({ node: printer.printNode(ts.EmitHint.Unspecified, node, source),
    constant_dependencies: [...dependencies].sort(([left], [right]) => left < right ? -1 : left > right ? 1 : 0) });
  const sha256 = createHash("sha256").update(normalized).digest("hex");
  return value === undefined ? { sha256 } : { sha256, value };
}

if (process.argv[2] === "--catalog-bindings") {
  const chunks = [];
  let length = 0;
  for await (const chunk of process.stdin) {
    length += chunk.length;
    if (length > 2 * 1024 * 1024) throw new Error("Persistence selector request exceeds bound");
    chunks.push(chunk);
  }
  const requests = JSON.parse(Buffer.concat(chunks).toString("utf8"));
  if (!Array.isArray(requests) || requests.length > 2048) throw new Error("Invalid persistence selector requests");
  const sources = new Map();
  const result = [];
  const errors = [];
  for (const request of requests) {
    try {
    if (!request || Object.keys(request).sort().join(",") !== "path,selector" || typeof request.path !== "string"
      || typeof request.selector !== "string") throw new Error("Invalid persistence selector request");
    if (!sources.has(request.path)) {
      const text = await readFile(request.path, "utf8");
      if (Buffer.byteLength(text) > 4 * 1024 * 1024) throw new Error("Persistence source exceeds bound");
      const source = ts.createSourceFile(request.path, text, ts.ScriptTarget.Latest, true,
        request.path.endsWith(".tsx") ? ts.ScriptKind.TSX : ts.ScriptKind.TS);
      if (source.parseDiagnostics.length) throw new Error("Invalid TypeScript persistence source");
      sources.set(request.path, { source, text });
    }
    const { source, text } = sources.get(request.path);
    result.push(snapshot(source, text, request.selector));
    } catch (error) {
      errors.push(`${request?.path} ${request?.selector}: ${error.message}`);
    }
  }
  if (errors.length) throw new Error(errors.join("\n"));
  process.stdout.write(JSON.stringify(result));
} else {
const [path, name, ...rest] = process.argv.slice(2);
if (!path || !/^[A-Z][A-Z0-9_]+$/u.test(name ?? "") || rest.length) throw new Error("Invalid version-source arguments");
const text = await readFile(path, "utf8");
if (Buffer.byteLength(text) > 4 * 1024 * 1024) throw new Error("Version source exceeds bound");
const source = ts.createSourceFile(path, text, ts.ScriptTarget.Latest, true, ts.ScriptKind.TS);
if (source.parseDiagnostics.length) throw new Error("Invalid TypeScript version source");
const declarations = [];
function visit(node) {
  if (ts.isVariableDeclaration(node) && ts.isIdentifier(node.name) && node.name.text === name) declarations.push(node);
  ts.forEachChild(node, visit);
}
visit(source);
if (declarations.length !== 1) throw new Error("Version requires one actual declaration");
const declaration = declarations[0];
const list = declaration.parent;
const statement = list.parent;
if (!ts.isVariableDeclarationList(list) || !(list.flags & ts.NodeFlags.Const)
  || list.declarations.length !== 1 || !ts.isVariableStatement(statement) || statement.parent !== source
  || !declaration.initializer || !ts.isNumericLiteral(declaration.initializer)
  || !/^[1-9][0-9]*$/u.test(declaration.initializer.text)) throw new Error("Version requires one module-level positive const literal");
const version = Number(declaration.initializer.text);
if (!Number.isSafeInteger(version) || version > 0xffffffff) throw new Error("Version exceeds u32 range");
process.stdout.write(JSON.stringify(version));
}
