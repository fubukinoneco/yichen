import { openDocumentReaderTracked, sectionAnchor } from "../../src/tools/document-reader/document-reader.js";

const active = new Set<Worker>();
const NativeWorker = globalThis.Worker;
globalThis.Worker = class extends NativeWorker {
  constructor(url: string | URL, options?: WorkerOptions) {
    super(url, options);
    if (options?.name === "yichen-document-reader-xlsx") active.add(this);
  }
  override terminate(): void {
    active.delete(this);
    super.terminate();
  }
};

let handle: ReturnType<typeof openDocumentReaderTracked> | null = null;
let heartbeat = 0;
globalThis.setInterval(() => { heartbeat += 1; }, 10);
const harness = {
  activeWorkers: () => active.size,
  heartbeat: () => heartbeat,
  cancel: () => handle?.cancel(),
  async read() {
    const bytes = new Uint8Array(await (await fetch("/fixture.xlsx")).arrayBuffer());
    const start = performance.now();
    handle = openDocumentReaderTracked({ operation: "open", source_bytes: bytes, source_name: "education.xlsx", mime_type: null }, { ownerKey: "education-fixture" });
    const session = await handle.result;
    try {
      const snapshot = session.snapshot();
      const pages = [];
      for (let index = 0; index < snapshot.pageCount; index += 1) pages.push(await session.read(sectionAnchor(index)));
      return { snapshot, pages, durationMs: performance.now() - start, task: handle.snapshot() };
    } finally {
      await session.dispose();
    }
  },
};
(globalThis as unknown as { xlsxReaderHarness: typeof harness }).xlsxReaderHarness = harness;
