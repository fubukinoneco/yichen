import { useEffect, useRef, useState } from "react";
import { DesktopRuntimeError } from "../../core/desktop-runtime-error.js";
import type {
  NotebookFileImportPort, NotebookImportInspection, NotebookImportSaveRequest,
} from "../../platform/notebook-import.js";

interface Selection {
  names: string[];
  inspection: NotebookImportInspection;
}

type ConfigurableSelection = Selection & { readPhoto: (index: number) => Promise<Blob> };

export type NotebookImportScreen =
  | { phase: "picking" }
  | ({ phase: "blocked" } & Selection)
  | ({ phase: "configure"; saving: boolean; error?: string } & ConfigurableSelection)
  | { phase: "failed"; message: string; chooseAgain: boolean }
  | { phase: "saved"; name: string; warnings: readonly unknown[] };

interface ImportRun {
  owner: string;
  port: NotebookFileImportPort;
  selectionId: string | undefined;
  saving: boolean;
}

const saveErrors: Readonly<Record<string, string>> = {
  "notebook.import_target_exists": "该位置已有同名文件。请选择其他位置或文件名，已有文件未被覆盖。",
  "notebook.import_conversion_failed": "转换未完成。请检查选中的文件和导入参数后重试。",
  "notebook.import_timed_out": "转换超时。可以减少所选文件或导入页数后再试。",
  "notebook.import_worker_unavailable": "本机导入工具异常，尚未生成文件。请修复易辰安装后再试。",
  "notebook.import_worker_invalid": "本机导入工具返回异常，尚未生成文件。请修复易辰安装后再试。",
  "notebook.import_invalid": "导入设置或目标文件名无效。请检查设置，并选择以 .docx 结尾的文件名。",
  "notebook.import_invalid_option": "导入参数与所选文件不匹配。请检查页码或照片处理设置。",
  "notebook.import_limits_exceeded": "超出导入大小或页数限制。请选择更少的照片或页面。",
  "notebook.import_busy": "另一个导入正在进行，请等它完成后重试。",
};
const importableKinds = new Set(["image", "samsung", "huawei", "onenote", "pdf"]);

const isDisplayName = (name: unknown): name is string =>
  typeof name === "string" && !!name.trim() && !/[\\/]/u.test(name);

export function useNotebookFileImport(port: NotebookFileImportPort | undefined, owner: string) {
  const live = useRef<ImportRun | null>(null);
  const releasing = useRef<Promise<void> | undefined>(undefined);
  const [state, setState] = useState<{ run: ImportRun; screen: NotebookImportScreen } | null>(null);

  function releaseSelection(run: ImportRun) {
    const id = run.selectionId;
    run.selectionId = undefined;
    if (id) releasing.current = run.port.cancel(id).catch(() => undefined);
  }

  useEffect(() => () => {
    const run = live.current;
    if (!run || run.port !== port || run.owner !== owner) return;
    live.current = null;
    if (!run.saving) releaseSelection(run);
  }, [port, owner]);

  function close() {
    const run = live.current;
    if (!run || run.saving) return;
    live.current = null;
    releaseSelection(run);
    setState(null);
  }

  function open() {
    if (!port || live.current) return;
    const run: ImportRun = { owner, port, selectionId: undefined, saving: false };
    live.current = run;
    setState({ run, screen: { phase: "picking" } });
    void (async () => {
      try {
        // Native selection and cancellation share the same picker lock.
        await releasing.current;
        if (live.current !== run) return;
        const result = await port.pick();
        if (result.cancelled === false && typeof result.selection_id === "string") run.selectionId = result.selection_id;
        if (live.current !== run) {
          releaseSelection(run);
          return;
        }
        if (result.cancelled === true) {
          close();
          return;
        }
        const { inspection, names } = result;
        if (result.cancelled !== false || !inspection || !Array.isArray(names) || !names.length ||
          names.some((name) => !isDisplayName(name)) ||
          !Array.isArray(inspection.inputs) || inspection.inputs.length !== names.length ||
          inspection.inputs.some((input) => !input || typeof input.supported !== "boolean") ||
          !Array.isArray(inspection.output_formats) || !Array.isArray(inspection.photo_modes) ||
          !Array.isArray(inspection.trace_modes)) throw new Error("notebook.import_invalid_inspection");
        if (inspection.supported !== true || !inspection.output_formats.includes("docx")) {
          releaseSelection(run);
          setState({ run, screen: { phase: "blocked", names, inspection } });
          return;
        }
        if (!run.selectionId || !importableKinds.has(inspection.kind) ||
          inspection.inputs.some((input) => !input.supported || input.kind !== inspection.kind)) throw new Error("notebook.import_invalid_selection");
        const selectionId = run.selectionId;
        const readPhoto = (index: number) => {
          if (live.current !== run || run.selectionId !== selectionId || inspection.kind !== "image" || !names[index]) {
            return Promise.reject(new Error("notebook.import_photo_unavailable"));
          }
          return run.port.photo({ selection_id: selectionId, index });
        };
        setState({ run, screen: { phase: "configure", names, inspection, saving: false, readPhoto } });
      } catch (error) {
        releaseSelection(run);
        if (live.current === run) {
          const code = error instanceof DesktopRuntimeError ? error.code : "";
          const message = code === "notebook.import_busy" ? "另一个导入正在进行，请等它完成后重试。"
            : ["notebook.import_worker_unavailable", "notebook.import_worker_invalid"].includes(code)
              ? "本机导入工具异常。请修复易辰安装后再试。"
              : code === "notebook.import_limits_exceeded" ? "超出导入大小或数量限制，请减少所选文件。"
              : "未能读取所选文件，请重新选择。";
          setState({ run, screen: { phase: "failed", message, chooseAgain: true } });
        }
      }
    })();
  }

  const screen = state && state.run === live.current && state.run.port === port && state.run.owner === owner ? state.screen : null;

  async function save(request: Omit<NotebookImportSaveRequest, "selection_id">) {
    const run = live.current;
    if (screen?.phase !== "configure" || !run?.selectionId || run.saving) return;
    const { names, inspection, readPhoto } = screen;
    const selected = { names, inspection, readPhoto };
    run.saving = true;
    setState({ run, screen: { ...selected, phase: "configure", saving: true } });
    try {
      const result = await run.port.save({ selection_id: run.selectionId, ...request });
      if (result.cancelled === false && isDisplayName(result.display_name)) {
        run.selectionId = undefined; // The native owner consumed the successful selection.
        const warnings = Array.isArray(result.warnings) ? result.warnings : [];
        if (live.current === run) setState({ run, screen: { phase: "saved", name: result.display_name, warnings } });
      } else if (result.cancelled === true) {
        if (live.current === run) setState({ run, screen: { ...selected, phase: "configure", saving: false } });
      } else {
        throw new Error("notebook.import_invalid_save_receipt");
      }
    } catch (error) {
      if (live.current !== run) return;
      // Unrecognized responses and I/O failures cannot prove that the output was not written.
      const code = error instanceof DesktopRuntimeError ? error.code : "";
      const knownError = Object.hasOwn(saveErrors, code) ? saveErrors[code] : undefined;
      if (knownError) {
        setState({ run, screen: { ...selected, phase: "configure", saving: false, error: knownError } });
      } else {
        releaseSelection(run);
        const expired = code === "notebook.import_selection_expired";
        setState({ run, screen: { phase: "failed", chooseAgain: expired, message: expired
          ? "文件选择已失效，请重新选择。"
          : "无法确认文件是否已保存。请先检查你选择的位置，本次不会自动重试。" } });
      }
    } finally {
      run.saving = false;
      if (live.current !== run) releaseSelection(run);
    }
  }

  return { screen, open: port ? open : undefined, close, save, chooseAgain: () => { close(); open(); } };
}
