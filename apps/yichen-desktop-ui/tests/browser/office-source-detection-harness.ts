import {
  detectOfficeSourceFormat,
  EXCHANGE_LIMITS,
  importXlsx,
  OFFICE_SOURCE_DETECTION_MAX_BYTES,
  OfficeExchangeError,
} from "../../src/tools/office/exchange/index.js";

type WorkerRecord = { url: string; terminated: number; phases: string[] };
const records: WorkerRecord[] = [];
const ActualWorker = window.Worker;
class ObservedWorker extends ActualWorker {
  constructor(url: string | URL, options?: WorkerOptions) {
    super(url, options);
    const record: WorkerRecord = {
      url: String(url),
      terminated: 0,
      phases: [],
    };
    records.push(record);
    this.addEventListener(
      "message",
      (event: MessageEvent<{ phase?: string }>) => {
        if (event.data.phase) record.phases.push(event.data.phase);
      },
    );
    const terminate = this.terminate.bind(this);
    this.terminate = () => {
      record.terminated++;
      terminate();
    };
  }
}
window.Worker = ObservedWorker;

type DetectionMode =
  | "normal"
  | "pre-aborted"
  | "pending-cancel"
  | "progress-cancel";
function failure(error: unknown) {
  return {
    status: "error",
    code: error instanceof OfficeExchangeError ? error.code : "unexpected",
    message: String(error),
  };
}

Object.assign(window, {
  sourceDetection: {
    async run(
      name: string,
      source: number[],
      mode: DetectionMode = "normal",
      mimeType?: string,
    ) {
      const bytes = new Uint8Array(source);
      const before = bytes.slice();
      const workerCount = records.length;
      const controller = new AbortController();
      const phases: string[] = [];
      if (mode === "pre-aborted") controller.abort();
      try {
        const pending = detectOfficeSourceFormat(name, bytes, {
          signal: controller.signal,
          ...(mimeType ? { mimeType } : {}),
          onProgress: (phase) => {
            phases.push(phase);
            if (mode === "progress-cancel") controller.abort();
          },
        });
        if (mode === "pending-cancel") queueMicrotask(() => controller.abort());
        const detection = await pending;
        return {
          status: "done",
          detection,
          phases,
          workers: records.length - workerCount,
          untouched: bytes.every((byte, index) => byte === before[index]),
        };
      } catch (error) {
        return {
          ...failure(error),
          phases,
          workers: records.length - workerCount,
          untouched: bytes.every((byte, index) => byte === before[index]),
        };
      }
    },
    async boundaries() {
      const large = new Uint8Array(EXCHANGE_LIMITS.maxInputBytes + 1);
      large.set([0x25, 0x50, 0x44, 0x46, 0x2d]);
      const before = records.length;
      const detection = await detectOfficeSourceFormat("bounded.pdf", large);
      const afterDetection = records.length;
      let imported: unknown;
      try {
        await importXlsx("large.xlsx", large);
        imported = { status: "accepted" };
      } catch (error) {
        imported = failure(error);
      }
      const afterImport = records.length;
      let overBudget: unknown;
      try {
        await detectOfficeSourceFormat(
          "over-limit.zip",
          new Uint8Array(OFFICE_SOURCE_DETECTION_MAX_BYTES + 1),
        );
        overBudget = { status: "accepted" };
      } catch (error) {
        overBudget = failure(error);
      }
      return {
        detection,
        imported,
        overBudget,
        length: large.length,
        sourceLimit: OFFICE_SOURCE_DETECTION_MAX_BYTES,
        importLimit: EXCHANGE_LIMITS.maxInputBytes,
        detectionWorkers: afterDetection - before,
        importWorkers: afterImport - afterDetection,
        overBudgetWorkers: records.length - afterImport,
      };
    },
    async noWorker(source: number[]) {
      const before = records.length;
      Object.defineProperty(window, "Worker", {
        configurable: true,
        writable: true,
        value: undefined,
      });
      try {
        await detectOfficeSourceFormat("missing.xlsx", new Uint8Array(source));
        return { status: "accepted" };
      } catch (error) {
        return { ...failure(error), workers: records.length - before };
      } finally {
        window.Worker = ObservedWorker;
      }
    },
    records: () =>
      records.map((record) => ({ ...record, phases: [...record.phases] })),
  },
});
