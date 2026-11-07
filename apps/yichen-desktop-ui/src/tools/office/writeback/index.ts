import ExcelJS from "exceljs";
import JSZip from "jszip";
import {
  cloneNativeOfficeDocument,
  encodeNativeOfficeDocument,
} from "../host/native-codec.js";
import { importXlsxCore } from "../exchange/xlsx.js";
import type { NativeWorkbookDocument } from "../contracts/models.js";
import {
  assertModelChangesAreValuesOnly,
  modelCells,
  scalarFromModel,
} from "./model.js";
import {
  readStrictXlsx,
  same,
  sourceValues,
  type StrictXlsxSource,
} from "./source.js";
import {
  assertSameConsumerLayout,
  assertSameOriginalEnvelope,
  assertXmlMatchesNative,
  readConsumerEvidence,
} from "./semantic.js";
import {
  XLSX_SCALAR_WRITEBACK_PROFILE as PROFILE,
  XlsxWriteBackError,
  type OfficeByteFingerprint,
  type XlsxScalarValue,
  type XlsxSourceInspection,
  type XlsxSourceInspectRequest,
  type XlsxWriteBackPrepared,
  type XlsxWriteBackPrepareRequest,
} from "./types.js";
import {
  array,
  assertActive,
  assertFingerprint,
  buildXml,
  digestValue,
  fail,
  fingerprint,
  object,
  parseXml,
  text,
  type XmlObject,
} from "./util.js";
import { inspectInWorker, prepareInWorker } from "./worker-client.js";

type Change = {
  sheet: string;
  part: string;
  address: string;
  value: XlsxScalarValue;
};
const warnings = (source: StrictXlsxSource): readonly string[] =>
  source.inventory.retainedSharedStrings
    ? [
        "为避免重指原 SST 索引，本 profile 保留原字符串表；包内可能留有不再使用的旧文字，不承诺安全擦除。",
      ]
    : [];

export function inspectXlsxWriteBackSource(
  request: XlsxSourceInspectRequest,
): Promise<XlsxSourceInspection> {
  return typeof document === "undefined"
    ? inspectXlsxWriteBackSourceCore(request)
    : inspectInWorker(request);
}
export async function inspectXlsxWriteBackSourceCore(
  request: XlsxSourceInspectRequest,
): Promise<XlsxSourceInspection> {
  if (typeof document !== "undefined")
    fail(
      "worker_required",
      "runtime",
      "不允许在 DOM 主线程解析原始 Office 包。",
    );
  assertActive(request.signal);
  if (request.sourceBytes.length > PROFILE.maxSourceBytes)
    fail("source_budget", "package", "源文件超过此 profile 的 8 MiB 预算。");
  const bytes = request.sourceBytes.slice(),
    sourceFingerprint = await fingerprint(bytes);
  try {
    const source = await readStrictXlsx(bytes, request.signal);
    return {
      status: "supported",
      profileId: PROFILE.id,
      sourceFingerprint,
      inventory: source.inventory,
      warnings: warnings(source),
    };
  } catch (cause) {
    if (cause instanceof XlsxWriteBackError && cause.code === "aborted")
      throw cause;
    const issues =
      cause instanceof XlsxWriteBackError
        ? cause.issues
        : [
            {
              code: "invalid_package",
              location: "package",
              message:
                cause instanceof Error ? cause.message : "无法检查源文件。",
            },
          ];
    return {
      status: "rejected",
      profileId: PROFILE.id,
      sourceFingerprint,
      issues,
    };
  }
}

function changesFor(
  source: StrictXlsxSource,
  current: NativeWorkbookDocument,
): Change[] {
  const changes: Change[] = [];
  for (const [index, sheet] of source.sheets.entries()) {
    const cells = modelCells(
      current.model.sheets[current.model.sheetOrder[index]!]!,
    );
    for (const [address, before] of sheet.cells) {
      const after = scalarFromModel(
        cells.get(address),
        `${sheet.name}!${address}`,
      );
      if (!same(before.value, after))
        changes.push({
          sheet: sheet.name,
          part: sheet.part,
          address,
          value: after,
        });
    }
  }
  return changes;
}

/** Let ExcelJS serialize the cell type/value; only the recognized data payload is transplanted. */
async function serializeDonor(
  changes: readonly Change[],
  date1904: boolean,
): Promise<Map<string, XmlObject>> {
  const workbook = new ExcelJS.Workbook();
  workbook.properties.date1904 = date1904;
  const names = [...new Set(changes.map((change) => change.sheet))];
  if (!names.length) return new Map();
  for (const name of names) {
    const sheet = workbook.addWorksheet(name);
    for (const change of changes.filter((item) => item.sheet === name))
      if (change.value.kind !== "blank")
        sheet.getCell(change.address).value = change.value.value;
  }
  const zip = await JSZip.loadAsync(await workbook.xlsx.writeBuffer()),
    table = zip.file("xl/sharedStrings.xml"),
    strings = table
      ? array<XmlObject>(
          parseXml(await table.async("uint8array"), "donor/sharedStrings.xml")
            .sst?.si,
        ).map((item) => object(item).t)
      : [],
    payloads = new Map<string, XmlObject>();
  for (const [index, name] of names.entries()) {
    const part = zip.file(`xl/worksheets/sheet${index + 1}.xml`);
    if (!part)
      fail("serializer_missing_part", name, "成熟写库未生成预期的工作表。");
    const tree = parseXml(await part.async("uint8array"), `donor/${name}`);
    for (const row of array<XmlObject>(tree.worksheet?.sheetData?.row))
      for (const cell of array<XmlObject>(row.c)) {
        const data: XmlObject = {};
        if (cell["@_t"] === "s") {
          const index = Number(text(cell.v));
          if (!Number.isSafeInteger(index) || strings[index] === undefined)
            fail(
              "serializer_string_reference",
              name,
              "成熟写库的字符串引用无效。",
            );
          data["@_t"] = "inlineStr";
          data.is = { t: structuredClone(strings[index]) };
        } else if (cell["@_t"] === "inlineStr") {
          data["@_t"] = "inlineStr";
          data.is = structuredClone(cell.is);
        } else {
          if (cell["@_t"] !== undefined) data["@_t"] = cell["@_t"];
          if (cell.v !== undefined) data.v = structuredClone(cell.v);
        }
        if (
          cell.f !== undefined ||
          Object.keys(data).some((key) => !["@_t", "is", "v"].includes(key))
        )
          fail(
            "serializer_unknown_value",
            name,
            "成熟写库生成了不受支持的值特征。",
          );
        payloads.set(`${name}\0${String(cell["@_r"])}`, data);
      }
  }
  return payloads;
}

async function patchPackage(
  bytes: Uint8Array,
  source: StrictXlsxSource,
  changes: readonly Change[],
  signal?: AbortSignal,
): Promise<{ bytes: Uint8Array; changedParts: Set<string> }> {
  const zip = await JSZip.loadAsync(bytes),
    payloads = await serializeDonor(changes, source.date1904),
    changedParts = new Set<string>();
  assertActive(signal);
  for (const sheet of source.sheets) {
    const edits = new Map(
      changes
        .filter((change) => change.part === sheet.part)
        .map((change) => [change.address, change]),
    );
    if (!edits.size) continue;
    const tree = structuredClone(sheet.tree);
    for (const row of array<XmlObject>(tree.worksheet?.sheetData?.row))
      for (const cell of array<XmlObject>(row.c)) {
        const address = String(cell["@_r"] ?? ""),
          change = edits.get(address);
        if (!change) continue;
        delete cell["@_t"];
        delete cell.v;
        delete cell.is;
        if (change.value.kind !== "blank") {
          const payload = payloads.get(`${sheet.name}\0${address}`);
          if (!payload)
            fail(
              "serializer_missing_cell",
              `${sheet.name}!${address}`,
              "成熟写库未生成目标单元格。",
            );
          Object.assign(cell, structuredClone(payload));
        }
      }
    zip.file(sheet.part, buildXml(tree));
    changedParts.add(sheet.part);
  }
  const changesStrings = changes.some(
    (change) =>
      change.value.kind === "string" ||
      source.sheets
        .find((sheet) => sheet.part === change.part)
        ?.cells.get(change.address)?.value.kind === "string",
  );
  if (changesStrings && source.parts.has("xl/sharedStrings.xml")) {
    const table = structuredClone(source.trees.get("xl/sharedStrings.xml")!);
    delete table.sst["@_count"];
    delete table.sst["@_uniqueCount"];
    zip.file("xl/sharedStrings.xml", buildXml(table));
    changedParts.add("xl/sharedStrings.xml");
  }
  const output = await zip.generateAsync({
    type: "uint8array",
    compression: "DEFLATE",
  });
  assertActive(signal);
  if (output.length > PROFILE.maxSourceBytes)
    fail("output_budget", "package", "候选文件超过此 profile 的写回预算。");
  return { bytes: output, changedParts };
}

async function immutableDigest(source: StrictXlsxSource): Promise<string> {
  const mutable = new Set([
    ...source.sheets.map((sheet) => sheet.part),
    "xl/sharedStrings.xml",
  ]);
  const manifest = [] as { part: string; fingerprint: OfficeByteFingerprint }[];
  for (const part of source.inventory.parts)
    if (!mutable.has(part))
      manifest.push({
        part,
        fingerprint: await fingerprint(source.parts.get(part)!),
      });
  return digestValue(manifest);
}

/** This proves a byte candidate, never ownership or OS write permission. Every save must call it again. */
export function prepareXlsxWriteBack(
  request: XlsxWriteBackPrepareRequest,
): Promise<XlsxWriteBackPrepared> {
  return typeof document === "undefined"
    ? prepareXlsxWriteBackCore(request)
    : prepareInWorker(request);
}
export async function prepareXlsxWriteBackCore(
  request: XlsxWriteBackPrepareRequest,
): Promise<XlsxWriteBackPrepared> {
  if (typeof document !== "undefined")
    fail(
      "worker_required",
      "runtime",
      "不允许在 DOM 主线程执行原格式 ZIP 验真。",
    );
  const signal = request.signal,
    generation = request.generation ?? null;
  assertActive(signal);
  if (request.sourceBytes.length > PROFILE.maxSourceBytes)
    fail("source_budget", "package", "源文件超过 8 MiB 写回预算。");
  if (
    request.generation !== undefined &&
    (!Number.isSafeInteger(request.generation) || request.generation < 0)
  )
    fail("invalid_generation", "snapshot", "快照代次无效。");
  const originalInput = request.sourceBytes,
    originalDocument = request.document,
    sourceBytes = originalInput.slice(),
    expectedFingerprint = { ...request.expectedSourceFingerprint },
    current = cloneNativeOfficeDocument(originalDocument),
    modelBytes = encodeNativeOfficeDocument(current);
  const sourceFingerprint = await fingerprint(sourceBytes);
  assertFingerprint(sourceFingerprint, expectedFingerprint, "source");
  const modelFingerprint = await fingerprint(modelBytes),
    source = await readStrictXlsx(sourceBytes, signal),
    imported = await importXlsxCore(
      "source.xlsx",
      sourceBytes,
      signal ? { signal } : {},
    );
  request.onProgress?.("source-inspected");
  if (imported.document.kind !== "workbook")
    fail("native_projection_mismatch", "source", "导入结果不是工作簿。");
  const baseline = imported.document;
  assertModelChangesAreValuesOnly(baseline, current);
  assertXmlMatchesNative(source, baseline);
  const sourceConsumer = await readConsumerEvidence(
    sourceBytes,
    source,
    signal,
  );
  const noEdit = await patchPackage(sourceBytes, source, [], signal),
    noEditParsed = await readStrictXlsx(noEdit.bytes, signal);
  assertSameOriginalEnvelope(source, noEditParsed, new Set());
  assertXmlMatchesNative(noEditParsed, baseline);
  assertSameConsumerLayout(
    sourceConsumer,
    await readConsumerEvidence(noEdit.bytes, noEditParsed, signal),
  );
  request.onProgress?.("no-edit-verified");
  const changes = changesFor(source, current),
    output = changes.length
      ? await patchPackage(sourceBytes, source, changes, signal)
      : noEdit,
    outputParsed = changes.length
      ? await readStrictXlsx(output.bytes, signal)
      : noEditParsed;
  assertSameOriginalEnvelope(source, outputParsed, output.changedParts);
  assertXmlMatchesNative(outputParsed, current);
  assertSameConsumerLayout(
    sourceConsumer,
    changes.length
      ? await readConsumerEvidence(output.bytes, outputParsed, signal)
      : sourceConsumer,
  );
  const noEditOutputFingerprint = await fingerprint(noEdit.bytes),
    noEditSemanticDigest = await digestValue(sourceValues(noEditParsed));
  const result: XlsxWriteBackPrepared = {
    profileId: PROFILE.id,
    bytes: output.bytes,
    sourceFingerprint,
    outputFingerprint: changes.length
      ? await fingerprint(output.bytes)
      : noEditOutputFingerprint,
    modelFingerprint,
    generation,
    inventory: source.inventory,
    warnings: warnings(source),
    proof: {
      validatorVersion: PROFILE.validatorVersion,
      engine: PROFILE.workbookEngine,
      noEditOutputFingerprint,
      noEditSemanticDigest,
      editedSemanticDigest: changes.length
        ? await digestValue(sourceValues(outputParsed))
        : noEditSemanticDigest,
      immutablePartsDigest: await immutableDigest(source),
      readonlyLayoutDigest: await digestValue(source.layout),
      changedCells: changes.map(({ sheet, address }) => ({ sheet, address })),
      independentlyChecked: [
        "strict-opc-xml",
        "exceljs-cell-values",
        "native-model-projection",
      ],
    },
  };
  // No await after this byte fence: async hashing must not leave another mutation window.
  if (
    originalInput.length !== sourceBytes.length ||
    !sourceBytes.every((value, index) => originalInput[index] === value)
  )
    fail(
      "source_changed_during_prepare",
      "source",
      "验真期间输入源字节被修改，候选作废。",
    );
  const afterModel = encodeNativeOfficeDocument(originalDocument);
  if (
    afterModel.length !== modelBytes.length ||
    !modelBytes.every((value, index) => afterModel[index] === value)
  )
    fail(
      "model_changed_during_prepare",
      "snapshot",
      "验真期间模型被修改，请重新收束编辑后保存。",
    );
  assertActive(signal);
  return result;
}

export { XLSX_SCALAR_WRITEBACK_PROFILE, XlsxWriteBackError } from "./types.js";
export type {
  OfficeByteFingerprint,
  XlsxSourceInspection,
  XlsxSourceInspectRequest,
  XlsxWriteBackProgress,
  XlsxWriteBackIssue,
  XlsxWriteBackInventory,
  XlsxWriteBackPrepareRequest,
  XlsxWriteBackPrepared,
} from "./types.js";
