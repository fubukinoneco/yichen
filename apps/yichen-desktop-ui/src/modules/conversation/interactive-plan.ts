import { marked } from "marked";

export type InteractivePlan = Readonly<{ rowKey: string; text: string }>;

export function publicInteractivePlan(message: string): string | undefined {
  if (!message.includes("plan") || !message.includes("```")) return undefined;
  let latest: string | undefined;
  let blocks: ReturnType<typeof marked.lexer>;
  try { blocks = marked.lexer(message, { gfm: true }); }
  catch { return undefined; }
  for (const token of blocks) {
    if (token.type !== "code" || token.lang !== "plan" || typeof token.text !== "string" || !token.text.trim()) continue;
    const opening = /^ {0,3}(`{3,})[ \t]*plan[ \t]*\n/u.exec(token.raw)?.[1];
    const closing = /\n {0,3}(`{3,})[ \t]*(?:\n[ \t]*)*$/u.exec(token.raw)?.[1];
    // The lexer intentionally accepts an unclosed Markdown fence; a plan reference does not.
    if (opening !== undefined && closing !== undefined && closing.length >= opening.length) latest = token.text;
  }
  return latest;
}
