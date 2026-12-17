import { wrapTextSelection } from "../../tools/text-editor/text-editor-state.js";

export type ConversationMarkdownFormat = "bold" | "italic" | "strike" | "inline-code" |
  "heading" | "list" | "ordered-list" | "quote" | "code" | "math" | "table";

type MarkdownEdit = Readonly<{
  start: number;
  end: number;
  replacement: string;
  selectionStart: number;
  selectionEnd: number;
}>;

function wrap(text: string, start: number, end: number, head: string, tail = head): MarkdownEdit {
  const { text: replacement, selectionStart, selectionEnd } = wrapTextSelection(text.slice(start, end), 0, end - start, head, tail);
  return { start, end, replacement, selectionStart: start + selectionStart, selectionEnd: start + selectionEnd };
}

function blockGap(edge: string, before: boolean): string {
  return edge === "" || (before ? edge.endsWith("\n\n") : edge.startsWith("\n\n")) ? ""
    : (before ? edge.endsWith("\n") : edge.startsWith("\n")) ? "\n" : "\n\n";
}

function lineFormat(text: string, start: number, end: number, format: "heading" | "list" | "ordered-list" | "quote"): MarkdownEdit {
  // A selection ending at the first column of the next line does not include that line.
  const first = start === 0 ? 0 : text.lastIndexOf("\n", start - 1) + 1;
  const last = text.indexOf("\n", end > start && text[end - 1] === "\n" ? end - 1 : end);
  const finish = last < 0 ? text.length : last;
  const lines = text.slice(first, finish).split("\n");
  const marker = format === "heading" ? "## " : format === "list" ? "- " : format === "quote" ? "> " : "1. ";
  const existing = format === "ordered-list" ? /^\d+\. /u : format === "heading" ? /^#{1,6} /u : null;
  const hasMarker = (line: string) => existing?.exec(line)?.[0] ?? (line.startsWith(marker) ? marker : "");
  const populated = lines.filter((line) => line.trim() !== "");
  const remove = populated.length > 0 && populated.every((line) => hasMarker(line) !== "");
  let order = 1;
  const changes = lines.map((line) => {
    if (lines.length > 1 && line.trim() === "") return { old: 0, added: "", line };
    const old = hasMarker(line).length;
    const added = remove ? "" : format === "ordered-list" ? `${order++}. ` : marker;
    return { old, added, line };
  });
  const replacement = changes.map(({ old, added, line }) => added + line.slice(old)).join("\n");
  const mapPosition = (offset: number) => {
    let source = first;
    let target = first;
    for (const { old, added, line } of changes) {
      if (offset <= source + line.length) return target + added.length + Math.max(0, offset - source - old);
      source += line.length + 1;
      target += added.length + line.length - old + 1;
    }
    return first + replacement.length + (offset - finish);
  };
  return { start: first, end: finish, replacement, selectionStart: mapPosition(start), selectionEnd: mapPosition(end) };
}

function longestTickRun(text: string): number {
  return (text.match(/`+/gu) ?? []).reduce((longest, ticks) => Math.max(longest, ticks.length), 0);
}

export function editConversationMarkdown(text: string, start: number, end: number, format: ConversationMarkdownFormat): MarkdownEdit {
  const selected = text.slice(start, end);
  switch (format) {
    case "heading": case "list": case "ordered-list": case "quote":
      return lineFormat(text, start, end, format);
    case "code": {
      const fence = "`".repeat(Math.max(3, 1 + longestTickRun(selected)));
      return wrap(text, start, end, `${blockGap(text.slice(0, start), true)}${fence}\n`,
        `${selected.endsWith("\n") ? "" : "\n"}${fence}${blockGap(text.slice(end), false)}`);
    }
    case "table": {
      const prefix = blockGap(text.slice(0, start), true);
      const headers = "| \u5217 1 | \u5217 2 |\n| --- | --- |\n";
      const rows = (selected || "\u5185\u5bb9").split("\n").map((line) => `| ${line.replace(/[\\|]/gu, "\\$&")} |  |`).join("\n");
      return { start, end, replacement: prefix + headers + rows + blockGap(text.slice(end), false),
        selectionStart: start + prefix.length + 2, selectionEnd: start + prefix.length + 5 };
    }
    case "inline-code": {
      const ticks = "`".repeat(1 + longestTickRun(selected));
      const padding = /^`|`$/u.test(selected) || (/^ | $/u.test(selected) && /\S/u.test(selected)) ? " " : "";
      return wrap(text, start, end, ticks + padding, padding + ticks);
    }
    case "math":
      return selected.includes("\n") ? wrap(text, start, end, "\\[\n", "\n\\]") : wrap(text, start, end, "\\(", "\\)");
    default: {
      const leading = selected.search(/\S/u);
      const bodyStart = leading < 0 ? end : start + leading;
      const bodyEnd = leading < 0 ? end : start + selected.trimEnd().length;
      const token = format === "bold" ? "**" : format === "italic" ? "*" : "~~";
      if (bodyStart < bodyEnd && text.slice(bodyStart - token.length, bodyStart) === token &&
          text.slice(bodyEnd, bodyEnd + token.length) === token) {
        return { start: bodyStart - token.length, end: bodyEnd + token.length, replacement: text.slice(bodyStart, bodyEnd),
          selectionStart: bodyStart - token.length, selectionEnd: bodyEnd - token.length };
      }
      return wrap(text, bodyStart, bodyEnd, token);
    }
  }
}
