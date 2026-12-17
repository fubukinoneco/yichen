import { XMLParser } from "fast-xml-parser";
import { renderToString } from "katex";
import type { CopyInline } from "./design-export-content.js";

export type OfficeRun = CopyInline & Readonly<{ formula?: true; script?: "sup" | "sub" }>;
type Node = Record<string, readonly Node[] | string>;
type MathRun = Readonly<{ text: string; script?: "sup" | "sub" }>;
const xml = new XMLParser({ preserveOrder: true, parseTagValue: false, trimValues: false });
const text = (value: string): MathRun[] => [{ text: value }];

// KaTeX owns parsing and symbol selection. Only the MathML structures we can
// express faithfully in editable Office runs are projected; the rest keep their source.
function linear(nodes: readonly Node[], depth = 0): MathRun[] {
  if (depth > 32) throw new Error("Office formula nesting");
  return nodes.flatMap(node => Object.entries(node).flatMap(([tag, value]): MathRun[] => {
    if (typeof value === "string") return tag === "#text" ? text(value) : [];
    const walk = (items: readonly Node[]) => linear(items, depth + 1);
    const part = (index: number) => walk([value[index]!]);
    switch (tag) {
      case "math": case "mrow": case "mstyle": case "mn": case "mi": case "mtext": return walk(value);
      case "semantics": return part(0);
      case "mo": {
        const operator = walk(value).map(run => run.text).join("");
        return text(/^[+−=×÷<>≤≥≈]$/u.test(operator) ? ` ${operator} ` : operator);
      }
      case "mspace": return text(" ");
      case "mfrac": return [...text("("), ...part(0), ...text(") / ("), ...part(1), ...text(")")];
      case "msqrt": return [...text("√("), ...walk(value), ...text(")")];
      case "msub": case "msup": case "msubsup": {
        const base = value[0]!;
        const baseRuns = part(0);
        const first = baseRuns[0];
        const single = baseRuns.length === 1 && first && !first.script ? first.text : "";
        const atom = (Array.isArray(base.mi) && /^\p{L}\p{M}*$/u.test(single))
          || (Array.isArray(base.mn) && /^\d+(?:[.,]\d+)?$/u.test(single));
        // KaTeX may put a bare closing fence in the base (e.g. (x+1)^2).
        // Its matching opening fence is outside this node, so preserve the source.
        if (Array.isArray(base.mo) || !baseRuns.some(run => run.text.trim())) {
          throw new Error("No isolated base for this Office script");
        }
        const grouped = atom ? baseRuns : [...text("("), ...baseRuns, ...text(")")];
        const script = (index: number, kind: "sup" | "sub") => {
          const runs = part(index);
          if (runs.some(run => run.script)) return [...text(kind === "sup" ? "^(" : "_("), ...runs, ...text(")")];
          return runs.map(run => ({ ...run, script: kind }));
        };
        return [...grouped, ...script(1, tag === "msup" ? "sup" : "sub"), ...(tag === "msubsup" ? script(2, "sup") : [])];
      }
      default: throw new Error("No editable projection for this formula");
    }
  }));
}

export function officeRuns(source: readonly CopyInline[]): OfficeRun[] {
  return source.flatMap((run): OfficeRun[] => {
    if (!run.math) return [run];
    const { math, ...style } = run;
    try {
      const markup = renderToString(math.tex, { displayMode: math.display, output: "mathml", trust: false,
        strict: "error", throwOnError: true, maxSize: 12, maxExpand: 100 });
      const nodes = xml.parse(markup) as readonly Node[];
      // The wrapper is a KaTeX-generated span; its children contain the MathML.
      const wrapper = nodes[0]?.span;
      if (typeof wrapper === "string" || !wrapper) return [run];
      const converted = linear(wrapper);
      return converted.length ? converted.map(part => ({ ...style, ...part, formula: true })) : [run];
    } catch { return [run]; }
  });
}
