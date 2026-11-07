import { resolve } from "node:path";
import { build } from "esbuild";

const root = resolve(import.meta.dirname, "../..");
await build({
  absWorkingDir: root,
  bundle: true,
  define: { "process.env.NODE_ENV": JSON.stringify("test") },
  entryPoints: [
    "resource-manager-view.test.tsx",
    "local-resource-overview-table.test.tsx",
    "local-resource-catalog-store.test.ts",
    "resource-stage1-direct-review-sheet.test.tsx",
    "resource-logic-tree.test.tsx",
    "resource-logic-projection-refresh.test.ts",
    "external-resource-presentation.test.tsx",
  ].map((name) => `apps/yichen-desktop-ui/tests/${name}`),
  format: "cjs",
  jsx: "automatic",
  loader: { ".css": "empty" },
  outdir: resolve(root, ".tmp/resource-table-tests"),
  outExtension: { ".js": ".cjs" },
  platform: "node",
});
