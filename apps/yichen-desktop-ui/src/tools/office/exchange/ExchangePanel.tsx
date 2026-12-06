import { Download, FileInput, LoaderCircle, X } from "lucide-react";
import React, { useEffect, useInsertionEffect, useRef, useState } from "react";
import { installComponentStyleSheet } from "../../../components/component-style-loader.js";
import type { SafeRichDocument } from "../compat/document-io.js";
import type {
  NativeOfficeDocument,
  OfficeConversionLoss,
  OfficeExportResult,
  OfficeImportResult,
  OfficeTextImportResult,
} from "../contracts/index.js";
import type { ExchangeOptions } from "./common.js";
import exchangeCss from "./exchange.css?inline";

export type ExchangePanelProps = Readonly<{
  document: NativeOfficeDocument | SafeRichDocument | null;
  title?: string;
  workerUrl?: URL | string;
  beforeExport?(): Promise<NativeOfficeDocument | SafeRichDocument>;
  onImported(
    document: NativeOfficeDocument | SafeRichDocument,
    result: OfficeImportResult | OfficeTextImportResult,
  ): void | Promise<void>;
  onExport(result: OfficeExportResult): void | Promise<void>;
}>;

/** The caller owns file location, persistence, source retention and permissions. */
export function ExchangePanel(props: ExchangePanelProps) {
  useInsertionEffect(
    () =>
      installComponentStyleSheet(
        "yichen.text_editor.office.exchange.v1",
        exchangeCss,
      ),
    [],
  );
  const [busy, setBusy] = useState(false),
    [error, setError] = useState(""),
    [losses, setLosses] = useState<readonly OfficeConversionLoss[]>([]),
    [accepted, setAccepted] = useState<string[]>([]),
    [pending, setPending] = useState<
      OfficeImportResult | OfficeTextImportResult | null
    >(null),
    [exportPending, setExportPending] = useState(false),
    [fileName, setFileName] = useState("");
  const cancel = useRef<AbortController | null>(null),
    file = useRef<HTMLInputElement>(null),
    mounted = useRef(true),
    exportSnapshot = useRef<NativeOfficeDocument | SafeRichDocument | null>(
      null,
    );
  useEffect(() => {
    mounted.current = true;
    return () => {
      mounted.current = false;
      cancel.current?.abort();
    };
  }, []);
  const start = () => {
    cancel.current?.abort();
    cancel.current = new AbortController();
    setBusy(true);
    setError("");
    return {
      signal: cancel.current.signal,
      ...(props.workerUrl !== undefined ? { workerUrl: props.workerUrl } : {}),
    };
  };
  const fail = (cause: unknown) => {
    if (!mounted.current) return;
    setError(cause instanceof Error ? cause.message : String(cause));
  };
  const requiredCodes = [...new Set(losses.map((item) => item.code))],
    allAccepted = requiredCodes.every((code) => accepted.includes(code));
  const receive = async (picked: File | undefined) => {
    if (!picked) return;
    const options = start();
    setPending(null);
    setLosses([]);
    setAccepted([]);
    setExportPending(false);
    setFileName(picked.name);
    try {
      const io = await import("./index.js");
      if (picked.size > io.EXCHANGE_LIMITS.maxInputBytes)
        throw new Error("Office input exceeds 32 MiB.");
      const bytes = new Uint8Array(await picked.arrayBuffer());
      if (options.signal.aborted) throw new Error("Conversion was cancelled.");
      const extension = picked.name.split(".").at(-1)?.toLowerCase(),
        result =
          extension === "xlsx"
            ? await io.importXlsx(picked.name, bytes, options)
            : extension === "pptx"
              ? await io.importPptx(picked.name, bytes, options)
              : extension === "docx"
                ? await io.importDocx(picked.name, bytes, options)
                : null;
      if (!result) throw new Error("Choose a DOCX, XLSX or PPTX file.");
      if (!mounted.current) return;
      setPending(result);
      setLosses(result.losses);
    } catch (cause) {
      fail(cause);
    } finally {
      if (mounted.current) setBusy(false);
      if (file.current) file.current.value = "";
    }
  };
  const deliverImport = async () => {
    if (!pending || !allAccepted) return;
    start();
    try {
      await props.onImported(pending.document, pending);
      setPending(null);
      setLosses([]);
      setAccepted([]);
    } catch (cause) {
      fail(cause);
    } finally {
      if (mounted.current) setBusy(false);
    }
  };
  const exportCopy = async (consented = false) => {
    if (!props.document) return;
    const options = start();
    setPending(null);
    try {
      const io = await import("./index.js"),
        document =
          consented && exportSnapshot.current
            ? exportSnapshot.current
            : props.beforeExport
              ? await props.beforeExport()
              : structuredClone(props.document);
      if (options.signal.aborted) throw new Error("已取消转换，源文件未变更。");
      exportSnapshot.current = structuredClone(document);
      const inspected =
        "kind" in document
          ? document.kind === "deck"
            ? io.inspectPptxExport(document)
            : io.inspectXlsxExport(document)
          : io.inspectDocxDocument(document);
      if (!consented && inspected.length) {
        setLosses(inspected);
        setAccepted([]);
        setExportPending(true);
        return;
      }
      const configured: ExchangeOptions = {
        ...options,
        consent: { acceptedLossCodes: consented ? accepted : [] },
      };
      const result =
        "kind" in document
          ? document.kind === "deck"
            ? await io.exportPptx(document, configured)
            : await io.exportXlsx(document, configured)
          : await io.exportDocxCopy(
              props.title ?? "Document",
              document,
              configured,
            );
      await props.onExport(result);
      if (mounted.current) {
        setExportPending(false);
        setLosses([]);
        setAccepted([]);
      }
    } catch (cause) {
      const io = await import("./index.js");
      if (
        cause instanceof io.OfficeExchangeError &&
        cause.code === "consent_required"
      ) {
        setLosses(cause.losses);
        setExportPending(true);
      } else fail(cause);
    } finally {
      if (mounted.current) setBusy(false);
    }
  };
  return (
    <section className="office-exchange" aria-label="Office file exchange">
      <div className="office-exchange-toolbar">
        <button
          type="button"
          disabled={busy}
          title="导入可编辑副本"
          onClick={() => file.current?.click()}
        >
          <FileInput size={16} aria-hidden="true" />
          <span>导入副本</span>
        </button>
        <button
          type="button"
          disabled={busy || !props.document}
          title="导出可编辑副本"
          onClick={() => {
            void exportCopy();
          }}
        >
          <Download size={16} aria-hidden="true" />
          <span>导出副本</span>
        </button>
        {busy && (
          <>
            <LoaderCircle
              className="exchange-loading"
              size={16}
              aria-hidden="true"
            />
            <button type="button" onClick={() => cancel.current?.abort()}>
              <X size={16} aria-hidden="true" />
              取消
            </button>
          </>
        )}
        <input
          className="office-exchange-file"
          ref={file}
          type="file"
          accept=".docx,.xlsx,.pptx"
          aria-label="Import Office file"
          onChange={(event) => {
            void receive(event.target.files?.[0]);
          }}
        />
      </div>
      {error && (
        <p className="office-exchange-error" role="alert">
          {error}
        </p>
      )}
      {(pending || exportPending) && (
        <div className="office-exchange-review">
          <header>
            <strong>{pending ? fileName : "导出副本"}</strong>
            <button
              type="button"
              title="放弃本次转换"
              aria-label="Dismiss conversion"
              disabled={busy}
              onClick={() => {
                setPending(null);
                setExportPending(false);
                setLosses([]);
              }}
            >
              <X size={16} />
            </button>
          </header>
          {losses.length > 0 && (
            <ul aria-label="Conversion losses">
              {requiredCodes.map((code) => {
                const items = losses.filter((item) => item.code === code),
                  first = items[0];
                if (!first) return null;
                return (
                  <li key={code}>
                    <label>
                      <input
                        type="checkbox"
                        checked={accepted.includes(code)}
                        disabled={busy}
                        onChange={(event) =>
                          setAccepted((current) =>
                            event.target.checked
                              ? [...current, code]
                              : current.filter((value) => value !== code),
                          )
                        }
                      />
                      <span>
                        <strong>
                          {first.severity === "unsupported"
                            ? "不保留"
                            : "转换差异"}
                        </strong>{" "}
                        {first.message}
                        <small>
                          {items.map((item) => item.location).join(", ")}
                        </small>
                      </span>
                    </label>
                  </li>
                );
              })}
            </ul>
          )}
          <button
            type="button"
            disabled={busy || !allAccepted}
            onClick={() => {
              void (pending ? deliverImport() : exportCopy(true));
            }}
          >
            {pending ? "打开可编辑副本" : "导出已确认的副本"}
          </button>
        </div>
      )}
    </section>
  );
}
