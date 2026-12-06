import {
  EXPORT_LIMIT_BYTES,
  type ComponentExportPort,
  type ExportXlsxRequest,
  type SaveAsRequest,
} from "./host-ports.js";
import {
  recordValue,
  type ComponentSnapshot,
  type InspirationInstanceStatePort,
} from "./model.js";

export type CombinationExportFormat = SaveAsRequest["extension"];
export type CombinationExportDestination = NonNullable<SaveAsRequest["destination"]>;
export interface CombinationSaveOptions {
  fileName: string;
  formats: readonly CombinationExportFormat[];
  destination: CombinationExportDestination;
  readSnapshot(): ComponentSnapshot;
  statePort?: InspirationInstanceStatePort | undefined;
}
export interface CombinationFileOutcome {
  format: CombinationExportFormat;
  status: "saved" | "cancelled" | "failed" | "unconfirmed" | "changed" | "not_started";
  message: string;
  displayName?: string;
}
export interface CombinationSaveOutcome {
  status: "saved" | "partial" | "cancelled" | "failed" | "unconfirmed" | "changed" | "busy";
  message: string;
  outcomes: readonly CombinationFileOutcome[];
  rowCount: number;
  contentUnchanged: boolean;
}
export interface CombinationSaveReceipt {
  id: number;
  format: CombinationExportFormat;
  displayName: string;
  destination: CombinationExportDestination;
  rowCount: number;
}
export interface CombinationExportState {
  busy: boolean;
  outcome: CombinationSaveOutcome | null;
  receipts: readonly CombinationSaveReceipt[];
}

class CombinationExportValidationError extends Error {}

function exportData(snapshot: ComponentSnapshot) {
  const session = snapshot.session;
  if (!session || snapshot.active_execution_ref || !["combine", "results", "completed", "completed_with_failures", "stopped"].includes(session.phase)) {
    throw new CombinationExportValidationError("请先等待生成结束，再保存当前有效组合结果。");
  }
  const fields = session.template.fields;
  const rowNames = new Map(session.template.row_axis.entries.map(entry => [entry.row_entry_id, entry.label]));
  const rows = session.rounds.flatMap(round => round.rows.filter(row => row.status === "valid").map(row => {
    const rowLabel = rowNames.get(row.row_entry_id);
    const values = fields.map(field => recordValue(row.values, field.field_id));
    if (rowLabel === undefined || row.round_id !== round.round_id || row.round_index !== round.round_index ||
      typeof row.combined_text !== "string" || values.some(value => typeof value !== "string") ||
      Object.keys(row.values).length !== fields.length) {
      throw new CombinationExportValidationError("有效结果的数据不完整，未提交文件保存。");
    }
    return { roundId: round.round_id, roundIndex: round.round_index, rowId: row.row_entry_id,
      candidateRevision: row.candidate_revision, rowLabel, values: values as string[], text: row.combined_text };
  }));
  if (!rows.length) throw new CombinationExportValidationError("当前没有可保存的有效组合结果。");
  const xlsx: ExportXlsxRequest = { sheetName: "组合结果", columns: [
    { key: "round_index", label: "轮次" }, { key: "row_label", label: session.template.row_axis.label },
    ...fields.map(field => ({ key: `field:${field.field_id}`, label: field.label })),
    { key: "combined_text", label: "组合文本" },
  ], rows: rows.map(row => ({ cells: [String(row.roundIndex), row.rowLabel, ...row.values, row.text] })) };
  return { rowCount: rows.length, txt: rows.map(row => row.text).join("\r\n\r\n") + "\r\n", xlsx,
    fingerprint: JSON.stringify({ session: session.generation_session_id, template: session.template.template_id,
      revision: session.template.template_revision, columns: xlsx.columns, rows }) };
}

function exportNames(value: string, formats: readonly CombinationExportFormat[]) {
  const stem = value.trim().replace(/\.(?:txt|xlsx)$/iu, "");
  if (!stem || stem === "." || stem === ".." || /[<>:"/\\|?*\u0000-\u001f\u007f]/u.test(stem) || /[. ]$/u.test(stem) ||
    /^(?:CON|PRN|AUX|NUL|COM[1-9]|LPT[1-9])(?:\.|$)/iu.test(stem)) {
    throw new CombinationExportValidationError("请输入有效文件名，不包含路径或特殊符号。");
  }
  const names = { txt: `${stem}.txt`, xlsx: `${stem}.xlsx` };
  if (formats.some(format => new TextEncoder().encode(format === "txt" ? names.txt : names.xlsx).byteLength > 256)) {
    throw new CombinationExportValidationError("文件名过长，请缩短后再保存。");
  }
  return names;
}

function describe(files: readonly CombinationFileOutcome[], formats: readonly CombinationExportFormat[], unchanged: boolean, rowCount: number): CombinationSaveOutcome {
  const saved = files.filter(file => file.status === "saved").length;
  if (saved === formats.length && unchanged) return { status: "saved", message: `已保存全部所选格式，共 ${rowCount} 条有效组合结果。`, outcomes: files, rowCount, contentUnchanged: true };
  const unknown = files.some(file => file.status === "unconfirmed");
  const changed = !unchanged || files.some(file => file.status === "changed");
  const status = unknown ? "unconfirmed" : changed ? "changed" : saved > 0 ? "partial"
    : files.every(file => file.status === "cancelled") ? "cancelled" : "failed";
  const detail = unknown ? "部分保存结果未确认，请先检查落点；未自动重试。"
    : changed ? "保存期间内容已变化，当前内容未标记为已保存。"
      : saved > 0 ? "部分格式未保存，已成功的文件回执保留。" : status === "cancelled" ? "已取消保存，内容仍保留。" : "文件未能全部保存，内容仍保留。";
  return { status, message: `${saved ? `已确认 ${saved}/${formats.length} 个文件。` : ""}${detail}`, outcomes: files, rowCount, contentUnchanged: unchanged };
}

/** One in-flight explicit operation per instance exporter, including ordinary view switches. */
function createCombinationExporter(port: ComponentExportPort) {
  let state: CombinationExportState = Object.freeze({ busy: false, outcome: null, receipts: Object.freeze([]) });
  let sequence = 0;
  const listeners = new Set<() => void>();
  const publish = (patch: Partial<CombinationExportState>) => {
    state = Object.freeze({ ...state, ...patch });
    for (const listener of listeners) { try { listener(); } catch { /* Isolate views from an accepted file operation. */ } }
  };
  return {
    snapshot: () => state,
    subscribe(listener: () => void) { listeners.add(listener); return () => { listeners.delete(listener); }; },
    async save(options: CombinationSaveOptions): Promise<CombinationSaveOutcome> {
      if (state.busy) return { status: "busy", message: "正在保存，请等待本次保存结果。", outcomes: [], rowCount: 0, contentUnchanged: false };
      publish({ busy: true, outcome: null });
      let outcome: CombinationSaveOutcome;
      try {
        const formats = (["txt", "xlsx"] as const).filter(format => options.formats.includes(format));
        if (!formats.length) throw new CombinationExportValidationError("请至少选择一种保存格式。");
        if (!["resource_data", "user_selected"].includes(options.destination)) throw new CombinationExportValidationError("保存位置无效，未提交文件保存。");
        const names = exportNames(options.fileName, formats);
        const data = exportData(options.readSnapshot());
        const revision = options.statePort?.getContentRevision();
        const unchanged = () => {
          try { return (options.statePort === undefined || options.statePort.getContentRevision() === revision) &&
            exportData(options.readSnapshot()).fingerprint === data.fingerprint; } catch { return false; }
        };
        const files: CombinationFileOutcome[] = [];
        for (const format of formats) {
          if (!unchanged()) { files.push({ format, status: "changed", message: "内容已变化，未提交此格式保存。" }); break; }
          let bytes: Uint8Array;
          try {
            bytes = format === "txt" ? new TextEncoder().encode(data.txt) : await port.createXlsx(data.xlsx);
            if (!(bytes instanceof Uint8Array) || bytes.byteLength > EXPORT_LIMIT_BYTES) throw new Error("export_size");
          } catch {
            files.push({ format, status: "failed", message: `${format.toUpperCase()} 文件生成失败或超出文件工具容量，未提交保存。` });
            continue;
          }
          if (!unchanged()) { files.push({ format, status: "changed", message: "内容已变化，未提交此格式保存。" }); break; }
          try {
            const result = await port.saveAs({ suggestedName: format === "txt" ? names.txt : names.xlsx, extension: format, bytes,
              mimeType: format === "txt" ? "text/plain;charset=utf-8" : "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
              destination: options.destination });
            if (result.status === "saved" && typeof result.displayName === "string" && result.displayName.trim()) {
              files.push({ format, status: "saved", displayName: result.displayName, message: "已保存" });
              publish({ receipts: Object.freeze([...state.receipts, Object.freeze({ id: ++sequence, format,
                displayName: result.displayName, destination: options.destination, rowCount: data.rowCount })]) });
            } else if (result.status === "cancelled") files.push({ format, status: "cancelled", message: "已取消此格式保存。" });
            else if (result.status === "failed" && ["target_invalid", "write_failed"].includes(result.code)) {
              files.push({ format, status: "failed", message: result.code === "target_invalid" ? "保存目标不可用，未确认保存。" : "文件写入失败。" });
            } else {
              files.push({ format, status: "unconfirmed", message: "保存结果未确认，请先检查落点；未自动重试。" }); break;
            }
          } catch {
            files.push({ format, status: "unconfirmed", message: "保存结果未确认，请先检查落点；未自动重试。" }); break;
          }
        }
        for (const format of formats) {
          if (!files.some(file => file.format === format)) files.push({ format, status: "not_started", message: "未提交此格式保存。" });
        }
        outcome = describe(files, formats, unchanged(), data.rowCount);
        if (outcome.status === "saved" && options.statePort !== undefined) {
          try { options.statePort.markExported(revision!); }
          catch { outcome = { ...outcome, status: "changed", contentUnchanged: false, message: "文件已确认保存，但当前内容的保存状态未确认，请保留内容。" }; }
        }
      } catch (error) {
        outcome = { status: "failed", message: error instanceof CombinationExportValidationError ? error.message : "保存未能开始，内容仍保留。", outcomes: [], rowCount: 0, contentUnchanged: false };
      }
      outcome = Object.freeze({ ...outcome, outcomes: Object.freeze(outcome.outcomes.map(file => Object.freeze(file))) });
      publish({ busy: false, outcome });
      return outcome;
    },
  };
}

const instanceExporters = new WeakMap<ComponentExportPort, ReturnType<typeof createCombinationExporter>>();
export function getCombinationExporter(port: ComponentExportPort) {
  let exporter = instanceExporters.get(port);
  if (!exporter) { exporter = createCombinationExporter(port); instanceExporters.set(port, exporter); }
  return exporter;
}
