import { useMemo, useRef, useState } from "react";
import { AlertCircle, Download, FileText } from "lucide-react";
import type { NotebookDocument } from "../../tools/document-core/contracts.js";
import { encodeNative } from "../../tools/document-core/document-model.js";
import { requireStandardDocumentIoTool } from "../../tools/standard-tools/document-io.js";
import type {
  NativeDocumentExportResult,
  NativeExportFormat,
  NativeExportPlan,
} from "../../tools/document-io/native-export-plan.js";
import type { DocumentPdfPageInput } from "../../tools/document-io/pdf-page-export.js";
import { suggestedExportTarget } from "../../tools/document-io/suggested-export-name.js";

type ExportFormat = NativeExportFormat | "native" | "pdf";

type SaveBytes = (
  bytes: Uint8Array,
  name: string,
  mime: string,
  extension: string,
) => Promise<"saved" | "cancelled">;
const formats: ReadonlyArray<{
  id: ExportFormat;
  label: string;
}> = [
  { id: "native", label: "易辰原生文档 · .ycnote" },
  { id: "docx", label: "Word 文档 · .docx" },
  { id: "pdf", label: "版式副本 · .pdf" },
  { id: "plain_text", label: "纯文本 · .txt" },
  { id: "markdown", label: "Markdown 文本副本 · .md" },
  { id: "html", label: "HTML 文本副本 · .html" },
];
export function NativeExportPanel({
  document,
  flowId,
  onSaveBytes,
  onClose,
  trackOperation,
  readPdfPages,
  pdfUnavailableReason,
}: {
  document: NotebookDocument;
  flowId: string;
  onSaveBytes: SaveBytes;
  onClose: () => void;
  trackOperation: (task: () => Promise<void>) => Promise<void>;
  readPdfPages?: (
    document: NotebookDocument,
    flowId: string,
  ) => Promise<readonly DocumentPdfPageInput[]>;
  pdfUnavailableReason?: string | undefined;
}) {
  const [format, setFormat] = useState<ExportFormat>("native");
  const running = useRef(false);
  const [acceptedPdf, setAcceptedPdf] = useState<{
    document: NotebookDocument;
    flowId: string;
  } | null>(null);
  const [acceptedExport, setAcceptedExport] = useState<{
    document: NotebookDocument;
    plan: NativeExportPlan;
  } | null>(null);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");
  const [prepared, setPrepared] = useState<{
    document: NotebookDocument;
    format: NativeExportFormat;
    flowId: string;
    result: NativeDocumentExportResult;
  } | null>(null);
  const plan = useMemo(
    () =>
      format === "native" || format === "pdf"
        ? null
        : requireStandardDocumentIoTool().inspectNativeExport(
            document,
            format,
            flowId,
          ),
    [document, format, flowId],
  );
  const actualPrepared =
    prepared?.document === document &&
    prepared.format === format &&
    prepared.flowId === flowId
      ? prepared.result
      : null;
  const displayedPlan = actualPrepared?.lossReport ?? plan;
  const accepted =
    acceptedExport?.document === document &&
    acceptedExport.plan === displayedPlan;
  const losses = displayedPlan?.losses ?? [];
  const summary = displayedPlan?.summary;
  const pdfAccepted = acceptedPdf?.document === document && acceptedPdf.flowId === flowId;
  const unavailablePdf = pdfUnavailableReason || (!readPdfPages ? "当前内容没有可导出的分页版式。" : "");
  const exportDisabled = busy || plan?.available === false ||
    (losses.length > 0 && !accepted) ||
    (format === "pdf" && (!!unavailablePdf || !pdfAccepted));
  const title =
    flowId === "main"
      ? document.title
      : document.leaves.find((leaf) => leaf.id === flowId)?.title ||
        document.title;
  const generate = () => {
    if (running.current || exportDisabled) return;
    running.current = true;
    return trackOperation(async () => {
      setBusy(true);
      setError("");
      try {
        if (format === "pdf") {
          if (!readPdfPages) throw new Error(unavailablePdf);
          const pages = await readPdfPages(document, flowId);
          const result = await requireStandardDocumentIoTool().exportPdfPages(pages);
          const target = suggestedExportTarget(title, result.fileExtension);
          const saved = await onSaveBytes(result.bytes, target.suggested_name, result.mimeType, target.format);
          if (saved === "saved") onClose();
          else setError("已取消保存，当前文档未改变。");
          return;
        }
        if (format === "native") {
          const saved = await onSaveBytes(
            new TextEncoder().encode(encodeNative(document)),
            suggestedExportTarget(document.title, "ycnote").suggested_name,
            "application/vnd.yichen.notebook+json",
            "ycnote",
          );
          if (saved === "saved") onClose();
          else setError("已取消保存，当前文档未改变。");
          return;
        }
        const result =
          actualPrepared ??
          (await requireStandardDocumentIoTool().exportNativeDocument(
            document,
            format,
            { flowId },
          ));
        const known = new Set(losses.map((loss) => JSON.stringify(loss)));
        if (
          !actualPrepared &&
          result.lossReport.losses.some(
            (loss) => !known.has(JSON.stringify(loss)),
          )
        ) {
          setPrepared({ document, format, flowId, result });
          setAcceptedExport(null);
          setError("转换发现额外损失，请确认更新后的完整清单。尚未写入文件。");
          return;
        }
        const target = suggestedExportTarget(title, result.fileExtension);
        const saved = await onSaveBytes(
          result.bytes,
          target.suggested_name,
          result.mimeType,
          target.format,
        );
        if (saved === "saved") onClose();
        else setError("已取消保存，当前文档未改变。");
      } catch (cause) {
        setError(cause instanceof Error ? cause.message : String(cause));
      } finally {
        setBusy(false);
      }
    }).finally(() => { running.current = false; });
  };
  return (
    <div className="dialog-body native-export-panel">
      <div className="export-target">
        <FileText size={20} />
        <div>
          <strong>{format === "native" ? document.title : title}</strong>
          <small>
            {format === "native"
              ? "完整文档、活页本、引用、记录和未知载荷"
              : "仅导出当前内容表面，不包含其他活页本正文"}
          </small>
        </div>
      </div>
      <label className="field-label">
        副本格式
        <select
          aria-label="导出格式"
          value={format}
          disabled={busy}
          onChange={(event) => {
            setFormat(event.target.value as ExportFormat);
            setAcceptedExport(null);
            setAcceptedPdf(null);
            setPrepared(null);
            setError("");
          }}
        >
          {formats.map((item) => (
            <option value={item.id} key={item.id}>
              {item.label}
            </option>
          ))}
        </select>
      </label>
      {format === "pdf" && (
        <section className="export-warnings" aria-label="PDF 副本确认">
          {unavailablePdf ? <p role="alert">{unavailablePdf}</p> : (
            <label className="notebook-export-confirm">
              <input type="checkbox" checked={pdfAccepted} disabled={busy}
                onChange={(event) => setAcceptedPdf(event.target.checked ? { document, flowId } : null)} />
              确认仅导出当前正文的分页图像，文字不可搜索或选取；原文档不变。
            </label>
          )}
        </section>
      )}
      {format !== "native" && format !== "pdf" && (
        <section className="export-warnings" aria-label="导出损失预览">
          <header>
            <AlertCircle size={17} />
            <h3>生成前检查 · 保存基线 r{document.revision}</h3>
          </header>
          {plan?.available === false ? (
            <p role="alert">不可导出：{plan.reason}</p>
          ) : (
            <>
              <p>
                {summary?.affectedObjects || 0} 个对象受影响，转换{" "}
                {summary?.convertedFields || 0} 个字段，移除{" "}
                {summary?.removedFields || 0} 个字段。
              </p>
              {losses.length > 0 && (
                <details>
                  <summary>完整损失清单 · {losses.length} 项</summary>
                  <ul>
                    {losses.map((loss) => (
                      <li key={JSON.stringify(loss)}>
                        <strong>{loss.objectId}</strong>
                        <code>{loss.field}</code>
                        <span>
                          {loss.disposition === "removed" ? "移除" : "转换"} ·{" "}
                          {loss.reason}
                        </span>
                      </li>
                    ))}
                  </ul>
                </details>
              )}
              {losses.length > 0 && (
                <label className="notebook-export-confirm">
                  <input
                    type="checkbox"
                    checked={accepted}
                    onChange={(event) =>
                      setAcceptedExport(
                        event.target.checked && displayedPlan
                          ? { document, plan: displayedPlan }
                          : null,
                      )
                    }
                  />
                  确认这些损失，仅生成副本，不修改原文档
                </label>
              )}
            </>
          )}
        </section>
      )}
      <div className="notebook-export-actions">
        <button
          type="button"
          className="command-button primary"
          disabled={exportDisabled}
          onClick={() => void generate()}
        >
          <Download size={16} />
          {busy ? "正在生成" : "生成并另存副本"}
        </button>
      </div>
      {error && (
        <p role="alert" className="notebook-export-message">
          {error}
        </p>
      )}
    </div>
  );
}
