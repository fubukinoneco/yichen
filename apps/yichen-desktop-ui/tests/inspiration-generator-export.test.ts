import assert from "node:assert/strict";
import test from "node:test";
import ExcelJS from "exceljs";
import { getCombinationExporter, type CombinationSaveOptions } from "../../../components/system/yichen.inspiration_generator/frontend/combination-export.js";
import type { ComponentExportPort, ExportXlsxRequest, SaveAsRequest, SaveAsResult } from "../../../components/system/yichen.inspiration_generator/frontend/host-ports.js";
import { cloneTemplate, emptyRichDocument, type ComponentSnapshot, type InspirationInstanceStatePort } from "../../../components/system/yichen.inspiration_generator/frontend/model.js";
import { DEFAULT_INSPIRATION_TEMPLATE } from "../../../components/system/yichen.inspiration_generator/frontend/template-model.js";
import { exportSpreadsheetXlsx } from "../src/tools/spreadsheet-io/index.js";

function snapshot(rowCount = 2): ComponentSnapshot {
  const template = cloneTemplate(DEFAULT_INSPIRATION_TEMPLATE);
  template.name = "完整组合";
  template.fields = ["颜色", "造型"].map((label, index) => ({ field_id: `field-${index}`, label,
    explanation: emptyRichDocument(), required: true, max_length: 300, order: index }));
  template.row_axis = { axis_id: "axis", label: "主题", entries: Array.from({ length: rowCount }, (_, index) => ({
    row_entry_id: `row-${index}`, label: `主题 ${index}`, description: "", order: index,
  })) };
  const rows = template.row_axis.entries.map((entry, index) => ({ round_id: "round", round_index: 1,
    row_entry_id: entry.row_entry_id, candidate_revision: 1, values: { "field-0": index === 0 ? "=1+1" : `颜色 ${index}`, "field-1": `造型 ${index}` },
    combined_text: `完整组合 ${index}\n第二行`, status: "valid" as const }));
  return { template, extra_prompt: emptyRichDocument(), rounds_input: 2, active_execution_ref: null,
    delivery_timing: null, reattach_required_asset_ids: [], session: { schema_version: "1", generation_session_id: "session",
      template, extra_prompt: emptyRichDocument(), target_rounds: 2, phase: "combine", stop_requested: false, cache_limit_reached: false,
      created_at: "2026-10-26T00:00:00.000Z", updated_at: "2026-10-26T00:00:00.000Z", rounds: [{ round_id: "round", round_index: 1,
        status: "accepted", attempts: [], attempt_history: [], rows: [...rows,
          { ...rows[0]!, row_entry_id: "rejected", combined_text: "NEVER EXPORT REJECTED", status: "rejected" },
          { ...rows[0]!, row_entry_id: "failed", combined_text: "NEVER EXPORT FAILED", status: "failed" }],
        rejected_rows: [{ ...rows[0]!, combined_text: "NEVER EXPORT HISTORY", status: "rejected" }], candidate_revisions: {} },
        { round_id: "failed-round", round_index: 2, status: "failed", attempts: [], attempt_history: [], rows: [], rejected_rows: [], candidate_revisions: {} }],
    } };
}

function harness(options: { source?: ComponentSnapshot; save?: ComponentExportPort["saveAs"]; xlsx?: ComponentExportPort["createXlsx"] } = {}) {
  let source = options.source ?? snapshot(), revision = 7;
  const writes: SaveAsRequest[] = [], workbooks: ExportXlsxRequest[] = [], marked: number[] = [];
  const port: ComponentExportPort = { async createXlsx(request) { workbooks.push(request); return options.xlsx ? options.xlsx(request) : (await exportSpreadsheetXlsx(request)).bytes; },
    async saveAs(request) { writes.push(request); return options.save ? options.save(request) : { status: "saved", displayName: `Data/资源数据/灵感/${request.suggestedName}` }; } };
  const statePort = { getContentRevision: () => revision, markExported: (expected: number) => { marked.push(expected); } } as InspirationInstanceStatePort;
  const request: CombinationSaveOptions = { fileName: "我的结果", formats: ["txt", "xlsx"], destination: "resource_data", readSnapshot: () => source, statePort };
  return { port, exporter: getCombinationExporter(port), request, writes, workbooks, marked,
    replace(next: ComponentSnapshot) { source = next; }, bump() { revision += 1; } };
}

test("exports every current valid row, including blank and verbatim results, in TXT and XLSX", async () => {
  const source = snapshot(52);
  const [blank, verbatim] = source.session!.rounds[0]!.rows.slice(1, 3);
  assert.ok(blank && verbatim);
  blank.values = { "field-0": "", "field-1": "" };
  blank.combined_text = "";
  const exactText = "  keep the spaces and tab\t ";
  verbatim.values["field-1"] = exactText;
  verbatim.combined_text = exactText;
  const h = harness({ source });
  const result = await h.exporter.save(h.request);
  assert.equal(result.status, "saved"); assert.equal(result.rowCount, 52); assert.deepEqual(h.marked, [7]);
  assert.deepEqual(h.writes.map(request => [request.extension, request.destination, request.suggestedName]), [
    ["txt", "resource_data", "我的结果.txt"], ["xlsx", "resource_data", "我的结果.xlsx"],
  ]);
  const text = new TextDecoder().decode(h.writes[0]!.bytes);
  assert.deepEqual(text.split("\r\n\r\n").slice(0, 3), ["完整组合 0\n第二行", "", exactText]);
  assert.ok(text.endsWith("完整组合 51\n第二行\r\n"));
  assert.doesNotMatch(text, /NEVER EXPORT/u);
  assert.deepEqual(h.workbooks[0]!.columns.map(column => column.label), ["轮次", "主题", "颜色", "造型", "组合文本"]);
  const book = new ExcelJS.Workbook(); await book.xlsx.load(Uint8Array.from(h.writes[1]!.bytes).buffer);
  const sheet = book.worksheets[0]!;
  assert.equal(sheet.rowCount, 53); assert.equal(sheet.getCell("C2").value, "=1+1", "strings are not converted into formulas");
  assert.deepEqual(["B3", "C3", "D3", "E3"].map(address => sheet.getCell(address).value), ["主题 1", "", "", ""]);
  assert.equal(sheet.getCell("D4").value, exactText);
  assert.equal(sheet.getCell("E4").value, exactText);
  assert.equal(sheet.getCell("E53").value, "完整组合 51\n第二行");
  assert.equal(h.exporter.snapshot().receipts.length, 2);
  assert.ok(h.exporter.snapshot().receipts.every(receipt => receipt.displayName.startsWith("Data/资源数据/灵感/")));
});

test("selected formats and destination are exact, and invalid names or empty results never reach saving", async () => {
  const h = harness();
  const result = await h.exporter.save({ ...h.request, formats: ["txt"], destination: "user_selected", fileName: "结果.TXT" });
  assert.equal(result.status, "saved"); assert.equal(h.workbooks.length, 0);
  assert.deepEqual(h.writes.map(request => [request.extension, request.destination, request.suggestedName]), [["txt", "user_selected", "结果.txt"]]);
  for (const fileName of ["../outside", "CON", "NUL.xlsx", "结".repeat(90)]) {
    assert.equal((await h.exporter.save({ ...h.request, fileName })).status, "failed");
  }
  assert.equal((await h.exporter.save({ ...h.request, formats: [] })).status, "failed");
  h.replace(snapshot(0)); assert.equal((await h.exporter.save(h.request)).status, "failed");
  assert.equal(h.writes.length, 1);
});

test("partial success and cancellation retain each confirmed receipt and never mark the whole result exported", async () => {
  const h = harness({ save: async request => request.extension === "txt" ? { status: "saved", displayName: "Data/资源数据/真实.txt" }
    : { status: "failed", code: "write_failed" } });
  const result = await h.exporter.save(h.request);
  assert.equal(result.status, "partial"); assert.deepEqual(h.marked, []);
  assert.deepEqual(result.outcomes.map(file => file.status), ["saved", "failed"]);
  assert.deepEqual(h.exporter.snapshot().receipts.map(receipt => receipt.displayName), ["Data/资源数据/真实.txt"]);
  const cancelled = harness({ save: async request => request.extension === "txt" ? { status: "cancelled" } : { status: "saved", displayName: "chosen.xlsx" } });
  assert.equal((await cancelled.exporter.save({ ...cancelled.request, destination: "user_selected" })).status, "partial");
  assert.deepEqual(cancelled.marked, []); assert.equal(cancelled.exporter.snapshot().receipts[0]!.format, "xlsx");
});

test("an unconfirmed native write is not a failure receipt or a retry and stops the remaining format", async () => {
  for (const save of [async () => { throw new Error("secret/reference/target must not appear"); },
    async (): Promise<SaveAsResult> => ({ status: "failed", code: "outcome_unknown" })]) {
    const h = harness({ save });
    const result = await h.exporter.save(h.request);
    assert.equal(result.status, "unconfirmed"); assert.equal(h.writes.length, 1); assert.equal(h.workbooks.length, 0);
    assert.deepEqual(result.outcomes.map(file => file.status), ["unconfirmed", "not_started"]);
    assert.deepEqual(h.marked, []); assert.equal(h.exporter.snapshot().receipts.length, 0);
    assert.doesNotMatch(JSON.stringify(result), /secret|reference|target|outcome_unknown/u);
  }
});

test("one exporter remains singleflight across callers and keeps accepted receipt state after views unsubscribe", async () => {
  let finish!: (result: SaveAsResult) => void;
  const h = harness({ save: () => new Promise(resolve => { finish = resolve; }) });
  const first = h.exporter.save({ ...h.request, formats: ["txt"] });
  assert.equal(getCombinationExporter(h.port), h.exporter);
  const unsubscribe = h.exporter.subscribe(() => { throw new Error("view error"); }); unsubscribe();
  assert.equal((await getCombinationExporter(h.port).save(h.request)).status, "busy");
  assert.equal(h.writes.length, 1); finish({ status: "saved", displayName: "Data/真实.txt" });
  assert.equal((await first).status, "saved"); assert.equal(h.exporter.snapshot().busy, false);
  assert.equal(getCombinationExporter(h.port).snapshot().receipts[0]!.displayName, "Data/真实.txt");
});

test("content or revision changes keep old file receipts but stop remaining writes and dirty acknowledgement", async () => {
  let finish!: (result: SaveAsResult) => void;
  const h = harness({ save: () => new Promise(resolve => { finish = resolve; }) });
  const saving = h.exporter.save(h.request); h.bump();
  finish({ status: "saved", displayName: "Data/点击时版本.txt" });
  const result = await saving;
  assert.equal(result.status, "changed"); assert.equal(h.writes.length, 1); assert.deepEqual(h.marked, []);
  assert.deepEqual(result.outcomes.map(file => file.status), ["saved", "changed"]);
  assert.equal(h.exporter.snapshot().receipts[0]!.displayName, "Data/点击时版本.txt");
  let generated!: (bytes: Uint8Array) => void;
  const xlsx = harness({ xlsx: () => new Promise(resolve => { generated = resolve; }) });
  const preparing = xlsx.exporter.save({ ...xlsx.request, formats: ["xlsx"] });
  const next = snapshot(); next.session!.rounds[0]!.rows[0]!.combined_text = "New current text"; xlsx.replace(next);
  generated(new Uint8Array([1]));
  assert.equal((await preparing).status, "changed"); assert.equal(xlsx.writes.length, 0); assert.deepEqual(xlsx.marked, []);
});

test("malformed valid flags or active tasks are not exported, and XLSX generation failure cannot erase TXT success", async () => {
  const source = snapshot(); delete source.session!.rounds[0]!.rows[0]!.values["field-0"];
  const invalid = harness({ source }); assert.equal((await invalid.exporter.save(invalid.request)).status, "failed"); assert.equal(invalid.writes.length, 0);
  const active = snapshot(); active.active_execution_ref = "unresolved";
  const running = harness({ source: active }); assert.equal((await running.exporter.save(running.request)).status, "failed"); assert.equal(running.writes.length, 0);
  const failed = harness({ xlsx: async () => { throw new Error("tool capacity"); } });
  const result = await failed.exporter.save(failed.request);
  assert.equal(result.status, "partial"); assert.equal(failed.writes.length, 1); assert.deepEqual(failed.marked, []);
  assert.equal(failed.exporter.snapshot().receipts.length, 1);
  const reader = harness();
  const error = await reader.exporter.save({ ...reader.request, readSnapshot: () => { throw new Error("secret getter failure"); } });
  assert.equal(error.status, "failed"); assert.doesNotMatch(error.message, /secret/u);
});
