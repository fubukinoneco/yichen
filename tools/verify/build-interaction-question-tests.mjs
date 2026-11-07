import { resolve } from "node:path";
import { build } from "esbuild";

const root = resolve(import.meta.dirname, "../..");
await build({ absWorkingDir: root, bundle: true, jsx: "automatic", format: "cjs", platform: "node", conditions: ["development"], loader: { ".css": "empty", ".png": "dataurl" },
  define: { "process.env.NODE_ENV": JSON.stringify("test") }, outdir: resolve(root, ".tmp/interaction-question-contract-tests"), outExtension: { ".js": ".cjs" },
  entryPoints: ["interaction-question-history.test.ts", "ai-floating-state.test.ts", "ai-floating-interaction.test.ts", "ai-floating-view.test.tsx",
    "ai-conversation-request-scope.test.ts", "ai-conversation-timeline.test.ts", "ai-conversation-subagent.test.ts",
    "framework-conversation-state.test.tsx", "framework-conversation-runtime.test.ts", "conversation-module.test.tsx"].map(name => `apps/yichen-desktop-ui/tests/${name}`),
});
