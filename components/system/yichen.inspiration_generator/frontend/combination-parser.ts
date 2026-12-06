import {
  containsControlCharacter,
  type GeneratedRow,
  type RowEntry,
  recordValue,
  sortFields,
  type TemplateDefinition,
} from "./model.js";

export type CombinationToken =
  | { kind: "literal"; text: string }
  | { kind: "axis"; key: "axis"; label: string }
  | { kind: "field"; key: string; label: string };

export interface CompiledCombination {
  source: string;
  tokens: CombinationToken[];
}

export type BoundedCombinationResult =
  | { ok: true; text: string; bytes: number }
  | { ok: false };

export interface CombinationParseError {
  code:
    | "unclosed_placeholder"
    | "empty_placeholder"
    | "unknown_placeholder"
    | "single_closing_brace"
    | "control_character";
  message: string;
  offset: number;
}

export type CombinationParseResult =
  | { ok: true; value: CompiledCombination }
  | { ok: false; errors: CombinationParseError[] };

function pushLiteral(tokens: CombinationToken[], text: string): void {
  if (!text) return;
  const previous = tokens.at(-1);
  if (previous?.kind === "literal") previous.text += text;
  else tokens.push({ kind: "literal", text });
}

export function parseCombination(
  source: string,
  template: TemplateDefinition,
): CombinationParseResult {
  const fields = sortFields(template.fields);
  const byName = new Map<string, CombinationToken>();
  byName.set(template.row_axis.label.trim(), {
    kind: "axis",
    key: "axis",
    label: template.row_axis.label,
  });
  byName.set(template.row_axis.axis_id, {
    kind: "axis",
    key: "axis",
    label: template.row_axis.label,
  });
  for (const field of fields) {
    const token = {
      kind: "field" as const,
      key: field.field_id,
      label: field.label,
    };
    byName.set(field.label.trim(), token);
    byName.set(field.field_id, token);
  }

  const tokens: CombinationToken[] = [];
  const errors: CombinationParseError[] = [];
  let literal = "";
  let index = 0;
  while (index < source.length) {
    const character = source.charAt(index);
    if (character === "{") {
      if (source.charAt(index + 1) === "{") {
        literal += "{";
        index += 2;
        continue;
      }
      pushLiteral(tokens, literal);
      literal = "";
      const closing = source.indexOf("}", index + 1);
      if (closing < 0) {
        errors.push({
          code: "unclosed_placeholder",
          message: "占位符缺少右花括号。",
          offset: index,
        });
        break;
      }
      const content = source.slice(index + 1, closing).trim();
      if (!content) {
        errors.push({
          code: "empty_placeholder",
          message: "占位符不能为空。",
          offset: index,
        });
      } else {
        const token = byName.get(content);
        if (!token)
          errors.push({
            code: "unknown_placeholder",
            message: `未知占位符“${content}”。`,
            offset: index,
          });
        else tokens.push({ ...token });
      }
      index = closing + 1;
      continue;
    }
    if (character === "}") {
      if (source.charAt(index + 1) === "}") {
        literal += "}";
        index += 2;
        continue;
      }
      errors.push({
        code: "single_closing_brace",
        message: "出现没有对应左花括号的右花括号。",
        offset: index,
      });
      literal += character;
      index += 1;
      continue;
    }
    literal += character;
    index += 1;
  }
  pushLiteral(tokens, literal);

  if (containsControlCharacter(source)) {
    errors.push({
      code: "control_character",
      message: "组合规则不能包含控制字符。",
      offset: 0,
    });
  }
  return errors.length
    ? { ok: false, errors }
    : { ok: true, value: { source, tokens } };
}

export function renderCombination(
  compiled: CompiledCombination,
  template: TemplateDefinition,
  rowEntry: RowEntry,
  values: Record<string, string>,
): string {
  const result = renderCombinationBounded(
    compiled,
    template,
    rowEntry,
    values,
    Number.MAX_SAFE_INTEGER,
  );
  return result.ok ? result.text : "";
}

export function renderCombinationBounded(
  compiled: CompiledCombination,
  _template: TemplateDefinition,
  rowEntry: RowEntry,
  values: Record<string, string>,
  maxBytes: number,
): BoundedCombinationResult {
  const encoder = new TextEncoder();
  const fieldByteLengths = new Map<string, number>();
  const pieces: string[] = [];
  let estimatedBytes = 0;
  for (const token of compiled.tokens) {
    let piece: string;
    let bytes: number;
    if (token.kind === "literal") {
      piece = token.text;
      bytes = encoder.encode(piece).byteLength;
    } else if (token.kind === "axis") {
      piece = rowEntry.label;
      bytes = encoder.encode(piece).byteLength;
    } else {
      piece = recordValue(values, token.key) ?? "";
      const cached = fieldByteLengths.get(token.key);
      bytes = cached ?? encoder.encode(piece).byteLength;
      if (cached === undefined) fieldByteLengths.set(token.key, bytes);
    }
    estimatedBytes += bytes;
    if (estimatedBytes > maxBytes) return { ok: false };
    pieces.push(piece);
  }
  const text = pieces.join("").replace(/\r\n?/gu, "\n").trim();
  const bytes = encoder.encode(text).byteLength;
  return bytes <= maxBytes ? { ok: true, text, bytes } : { ok: false };
}

export function compileCombination(
  source: string,
  template: TemplateDefinition,
): CompiledCombination {
  const result = parseCombination(source, template);
  if (!result.ok)
    throw new Error(result.errors.map((error) => error.message).join(" "));
  return result.value;
}

export function compileTemplateCombination(
  template: TemplateDefinition,
): CombinationParseResult {
  return parseCombination(template.combination_pattern, template);
}

export function renderRowCombination(
  template: TemplateDefinition,
  rowEntry: RowEntry,
  row: Pick<GeneratedRow, "values">,
): string {
  const parsed = compileTemplateCombination(template);
  if (!parsed.ok) return "";
  return renderCombination(parsed.value, template, rowEntry, row.values);
}
