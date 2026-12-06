import { readFileSync } from "node:fs";
import { fileURLToPath } from "node:url";
import { build } from "esbuild";

const runtime = new URL("../../apps/yichen-desktop-ui/src/platform/interactive-conversation-runtime.ts", import.meta.url);
const { outputFiles } = await build({
  entryPoints: [fileURLToPath(runtime)], bundle: true, platform: "node", format: "esm", write: false,
});
const { checkedInteractiveEventPage } = await import(`data:text/javascript;base64,${Buffer.from(outputFiles[0].contents).toString("base64")}`);
const page = checkedInteractiveEventPage(JSON.parse(readFileSync(0, "utf8")), 0, 50);
const terminal = page.events.find(({ kind }) => kind === "turn.state");
console.log(JSON.stringify({
  messages: page.events.filter(({ kind }) => kind === "item.completed").map(({ payload }) => payload.text),
  finalCount: terminal.payload.final_item_ids?.length ?? (terminal.payload.final_item_id === undefined ? 0 : 1),
}));
