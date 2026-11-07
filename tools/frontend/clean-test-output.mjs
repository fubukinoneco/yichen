import { rm } from "node:fs/promises";
import { resolve, sep } from "node:path";

const root = resolve(import.meta.dirname, "../..");
const temporaryRoot = resolve(root, ".tmp");
const outputRoot = resolve(temporaryRoot, "yichen-desktop-ui-tests");

if (!outputRoot.startsWith(`${temporaryRoot}${sep}`)) {
  throw new Error(`Refusing to remove unapproved path: ${outputRoot}`);
}

await rm(outputRoot, { recursive: true, force: true });
