import assert from "node:assert/strict";
import { existsSync, readdirSync, readFileSync } from "node:fs";
import { dirname, join, resolve } from "node:path";
import test from "node:test";
import ts from "typescript";

test("production multimedia relative imports retain explicit Node-compatible source extensions", () => {
  const sourceRoot = resolve("apps/yichen-desktop-ui/src/modules/multimedia");
  assert.equal(existsSync(join(sourceRoot, "testing/browser-entry.tsx")), false,
    "browser-only fixture belongs in tests, outside production module scans");
  const files: string[] = [resolve("apps/yichen-desktop-ui/tests/browser/multimedia-entry.tsx")];
  const walk = (directory: string) => {
    for (const entry of readdirSync(directory, { withFileTypes: true })) {
      const path = join(directory, entry.name);
      if (entry.isDirectory()) walk(path);
      else if (/\.(?:ts|tsx|mjs)$/u.test(entry.name)) files.push(path);
    }
  };
  walk(sourceRoot);
  for (const file of files) {
    const source = ts.createSourceFile(file, readFileSync(file, "utf8"), ts.ScriptTarget.Latest, true);
    const check = (literal: ts.Node | undefined) => {
      if (!literal || !ts.isStringLiteralLike(literal) || !literal.text.startsWith(".")) return;
      const value = literal.text;
      assert.match(value, /\.(?:js|mjs|cjs|css|json|svg|png|wav|mp4)$/u, `${file}: ${value}`);
      if (!value.endsWith(".js")) return;
      const target = resolve(dirname(file), value);
      assert.ok([target, target.replace(/\.js$/u, ".ts"), target.replace(/\.js$/u, ".tsx")].some(existsSync),
        `${file}: ${value} must resolve to a file, not an implicit directory index`);
    };
    const visit = (node: ts.Node) => {
      if (ts.isImportDeclaration(node) || ts.isExportDeclaration(node)) check(node.moduleSpecifier);
      if (ts.isCallExpression(node) && node.expression.kind === ts.SyntaxKind.ImportKeyword) check(node.arguments[0]);
      if (ts.isImportTypeNode(node) && ts.isLiteralTypeNode(node.argument)) check(node.argument.literal);
      ts.forEachChild(node, visit);
    };
    visit(source);
  }
});
