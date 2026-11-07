import {
  inspectXlsxWriteBackSource,
  prepareXlsxWriteBack,
  prepareXlsxWriteBackCore,
  XlsxWriteBackError,
} from "../../src/tools/office/writeback/index.js";
import type { NativeWorkbookDocument } from "../../src/tools/office/contracts/models.js";
import type { OfficeByteFingerprint } from "../../src/tools/office/writeback/types.js";

type Seed = {
  bytes: number[];
  document: NativeWorkbookDocument;
  fingerprint: OfficeByteFingerprint;
};
const nativeWorker = window.Worker;
const activity: {
  url: string;
  type: string | undefined;
  terminated: boolean;
}[] = [];
class ObservedWorker extends nativeWorker {
  private readonly record: (typeof activity)[number];
  constructor(url: string | URL, options?: WorkerOptions) {
    super(url, options);
    this.record = { url: String(url), type: options?.type, terminated: false };
    activity.push(this.record);
  }
  override terminate() {
    this.record.terminated = true;
    super.terminate();
  }
}
window.Worker = ObservedWorker;
function check(condition: unknown, message: string): asserts condition {
  if (!condition) throw new Error(message);
}
async function expectCode(task: Promise<unknown>, code: string) {
  try {
    await task;
  } catch (cause) {
    check(
      cause instanceof XlsxWriteBackError && cause.code === code,
      `Expected ${code}; received ${cause instanceof Error ? cause.message : String(cause)}`,
    );
    return;
  }
  throw new Error(`Missing ${code} rejection`);
}

async function run(seed: Seed) {
  const sourceBytes = new Uint8Array(seed.bytes);
  const inspection = await inspectXlsxWriteBackSource({ sourceBytes });
  check(inspection.status === "supported", JSON.stringify(inspection));
  const phases: string[] = [];
  const noEdit = await prepareXlsxWriteBack({
    sourceBytes,
    expectedSourceFingerprint: seed.fingerprint,
    document: seed.document,
    generation: 11,
    onProgress: (phase) => phases.push(phase),
  });
  check(
    noEdit.proof.changedCells.length === 0,
    "No-edit candidate changed cells",
  );
  check(noEdit.generation === 11, "Generation was not preserved");
  const edited = structuredClone(seed.document);
  const sheet = edited.model.sheets[edited.model.sheetOrder[0]!]!;
  sheet.cellData![0]![0] = {
    ...sheet.cellData![0]![0],
    v: "Worker 中文 & <可编辑>",
    t: 1,
  };
  sheet.cellData![0]![1] = { ...sheet.cellData![0]![1], v: 37.25, t: 2 };
  sheet.cellData![0]![2] = { ...sheet.cellData![0]![2], v: 0, t: 3 };
  const candidate = await prepareXlsxWriteBack({
    sourceBytes,
    expectedSourceFingerprint: seed.fingerprint,
    document: edited,
    generation: 12,
  });
  check(
    candidate.proof.changedCells.length === 3,
    "Expected three real scalar changes",
  );
  check(candidate.generation === 12, "Edited generation was not preserved");
  const controller = new AbortController();
  let abortReached = false;
  await expectCode(
    prepareXlsxWriteBack({
      sourceBytes,
      expectedSourceFingerprint: seed.fingerprint,
      document: seed.document,
      signal: controller.signal,
      onProgress: (phase) => {
        if (phase === "source-inspected") {
          abortReached = true;
          controller.abort();
        }
      },
    }),
    "aborted",
  );
  check(abortReached, "Cancellation was only tested before parsing began");
  const changing = structuredClone(seed.document);
  await expectCode(
    prepareXlsxWriteBack({
      sourceBytes,
      expectedSourceFingerprint: seed.fingerprint,
      document: changing,
      onProgress: (phase) => {
        if (phase === "source-inspected") {
          const first = changing.model.sheets[changing.model.sheetOrder[0]!]!;
          first.cellData![0]![1] = { ...first.cellData![0]![1], v: 91 };
        }
      },
    }),
    "model_changed_during_prepare",
  );
  await expectCode(
    prepareXlsxWriteBackCore({
      sourceBytes,
      expectedSourceFingerprint: seed.fingerprint,
      document: seed.document,
    }),
    "worker_required",
  );
  try {
    window.Worker = undefined as unknown as typeof Worker;
    await expectCode(
      inspectXlsxWriteBackSource({ sourceBytes }),
      "worker_unavailable",
    );
  } finally {
    window.Worker = ObservedWorker;
  }
  check(
    activity.length === 5,
    `Expected five dedicated Workers, got ${activity.length}`,
  );
  check(
    activity.every((item) => item.terminated && item.type === "module"),
    "Worker was not terminated",
  );
  check(
    phases.join(",") === "source-inspected,no-edit-verified",
    "Missing genuine validation phases",
  );
  return {
    noEdit: {
      bytes: Array.from(noEdit.bytes),
      fingerprint: noEdit.outputFingerprint,
    },
    candidate: {
      bytes: Array.from(candidate.bytes),
      fingerprint: candidate.outputFingerprint,
      proof: candidate.proof,
    },
    phases,
    abortReached,
    workerActivity: activity,
  };
}
Object.assign(window, { writeBackHarness: { run } });
