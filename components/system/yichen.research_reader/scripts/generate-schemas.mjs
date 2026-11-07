import { writeFile } from "node:fs/promises";
import { readingPackageSchema, readingQuestionSchema, readingAnswerSchema } from "../frontend/domain/schema.ts";

for (const [name, schema] of [
  ["reading-package", readingPackageSchema],
  ["reading-question", readingQuestionSchema],
  ["reading-answer", readingAnswerSchema],
]) {
  await writeFile(new URL(`../schemas/${name}.schema.json`, import.meta.url), `${JSON.stringify(schema, null, 2)}\n`, "utf8");
}
