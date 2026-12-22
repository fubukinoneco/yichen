import type { ICellData } from "@univerjs/core";
import {
  deserializeRangeWithSheet,
  LexerTreeBuilder,
  sequenceNodeType,
} from "@univerjs/engine-formula";
import type { NativeWorkbookDocument } from "../contracts/models.js";
import {
  WORKBOOK_FUNCTIONS,
  WORKBOOK_PROFILE,
  type WorkbookIssue,
  WorkbookValidationError,
} from "./model.js";

const lexer = new LexerTreeBuilder();
const supportedFunctions = new Set<string>(WORKBOOK_FUNCTIONS);

/** Univer completes unmatched closing brackets when committing a cell. */
export function validatePendingWorkbookFormula(formula: string): WorkbookIssue[] {
  if (formula.length > WORKBOOK_PROFILE.limits.maxFormulaCharacters) return validateParsedWorkbookFormula(formula);
  const missing = lexer.checkIfAddBracket(formula);
  return validateParsedWorkbookFormula(formula + ")".repeat(Math.max(0, missing)));
}

/** Engine lexer nodes distinguish literal text from functions and external references. */
export function validateParsedWorkbookFormula(
  formula: string,
  location = "formula",
): WorkbookIssue[] {
  const issues: WorkbookIssue[] = [];
  const add = (code: string, message: string) =>
    issues.push({ code, location, message });
  if (
    !formula.startsWith("=") ||
    formula.length > WORKBOOK_PROFILE.limits.maxFormulaCharacters
  ) {
    add(
      "formula.invalid",
      "Formula must start with = and contain at most 8192 characters.",
    );
    return issues;
  }
  const tree = lexer.treeBuilder(formula);
  const nodes = lexer.sequenceNodesBuilder(formula);
  if (typeof tree === "string" || tree == null || !nodes?.length) {
    add("formula.syntax", "公式语法无效，请检查括号、引号和运算符。");
    return issues;
  }
  for (const node of nodes) {
    if (typeof node === "string") continue;
    if (
      node.nodeType === sequenceNodeType.FUNCTION &&
      !supportedFunctions.has(node.token.toUpperCase())
    ) {
      add(
        "formula.unsupported-function",
        `函数 ${node.token} 不在基本工作簿范围内。`,
      );
    } else if (node.nodeType === sequenceNodeType.REFERENCE) {
      const reference = deserializeRangeWithSheet(node.token);
      if (reference.unitId)
        add(
          "formula.external-link",
          "不支持外部工作簿引用，不会连接外部数据源。",
        );
    } else if (
      node.nodeType === sequenceNodeType.ARRAY ||
      node.nodeType === sequenceNodeType.TABLE
    ) {
      add("formula.array-or-table", "不支持数组公式和结构化表引用。");
    } else if (
      node.nodeType === sequenceNodeType.DEFINED_NAME &&
      !/^(TRUE|FALSE)$/i.test(node.token)
    ) {
      add(
        "formula.defined-name",
        "基本工作簿只接受单元格引用，不支持自定义名称。",
      );
    }
  }
  return issues;
}

export function assertParsedWorkbookFormulas(
  document: NativeWorkbookDocument,
): void {
  const issues: WorkbookIssue[] = [];
  for (const [sheetId, sheet] of Object.entries(document.model.sheets)) {
    for (const [row, cells] of Object.entries(sheet.cellData ?? {})) {
      for (const [column, value] of Object.entries(cells ?? {})) {
        const cell = value as ICellData | null | undefined;
        if (typeof cell?.f === "string" && cell.f)
          issues.push(
            ...validateParsedWorkbookFormula(
              cell.f,
              `${sheetId}!${row}:${column}`,
            ),
          );
        if (issues.length >= 100) throw new WorkbookValidationError(issues);
      }
    }
  }
  if (issues.length) throw new WorkbookValidationError(issues);
}
