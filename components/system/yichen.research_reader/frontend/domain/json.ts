import { isPlainObject } from "./records.js";

export function canonicalReadingJson(value: unknown): string {
  let visited = 0;
  const normalize = (input: unknown, depth = 0): unknown => {
    if (++visited > 300_000 || depth > 40) throw new Error("reading_json.limit");
    if (input === null || typeof input === "string" || typeof input === "boolean" || typeof input === "number" && Number.isFinite(input)) return input;
    if (Array.isArray(input)) return input.map(item => normalize(item, depth + 1));
    if (isPlainObject(input)) return Object.fromEntries(Object.entries(input).sort(([a], [b]) => a.localeCompare(b, "en")).map(([key, item]) => [key, normalize(item, depth + 1)]));
    throw new Error("reading_json.invalid_value");
  };
  return JSON.stringify(normalize(value));
}
