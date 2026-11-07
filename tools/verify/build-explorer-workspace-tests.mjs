import { resolve } from "node:path";
import { build } from "esbuild";

const root = resolve(import.meta.dirname, "../..");
await build({ absWorkingDir: root, bundle: true, jsx: "automatic", format: "cjs", platform: "node", conditions: ["development"], loader: { ".css": "empty" },
  define: { "process.env.NODE_ENV": JSON.stringify("test") }, outdir: resolve(root, ".tmp/explorer-workspace-contract-tests"), outExtension: { ".js": ".cjs" },
  entryPoints: ["local-files-display.test.ts", "local-files-controller.test.ts", "local-files-runtime.test.ts", "local-files-actions.test.ts",
    "local-files-actions-ui.test.tsx", "local-files-window-sessions.test.tsx", "local-files-recycle.test.tsx", "resource-logic-tree.test.tsx",
    "resource-logic-projection-refresh.test.ts"].map(name => `apps/yichen-desktop-ui/tests/${name}`),
});
