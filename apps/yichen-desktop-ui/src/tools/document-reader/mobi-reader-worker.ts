import {
  initKf8File,
  initMobiFile,
  type Kf8,
  type Mobi,
} from "@lingo-reader/mobi-parser";

type MobiWorkerRequest = Readonly<{
  operation: "parse";
  sourceName: string;
  sourceBytes: ArrayBuffer;
  kf8: boolean;
}>;

type MobiWorkerResponse =
  | Readonly<{
      status: "progress";
      completed: number;
      total: number;
    }>
  | Readonly<{
      status: "complete";
      chapters: ReadonlyArray<Readonly<{ id: string; html: string }>>;
    }>
  | Readonly<{
      status: "failed";
      message: string;
    }>;

const workerScope = globalThis as unknown as {
  onmessage: ((event: MessageEvent<MobiWorkerRequest>) => void) | null;
  postMessage(message: MobiWorkerResponse): void;
  close(): void;
};

workerScope.onmessage = (event) => {
  if (event.data.operation !== "parse") return;
  void parseMobi(event.data).then(
    (chapters) => {
      workerScope.postMessage({ status: "complete", chapters });
      workerScope.close();
    },
    (error: unknown) => {
      workerScope.postMessage({
        status: "failed",
        message: error instanceof Error ? error.message : "mobi_parse_failed",
      });
      workerScope.close();
    },
  );
};

async function parseMobi(
  request: MobiWorkerRequest,
): Promise<ReadonlyArray<Readonly<{ id: string; html: string }>>> {
  const source = new File([request.sourceBytes], request.sourceName, {
    type: "application/x-mobipocket-ebook",
  });
  let parser: Mobi | Kf8 | null = null;
  try {
    parser = request.kf8
      ? await initKf8File(source)
      : await initMobiFile(source);
    const spine = parser.getSpine();
    if (spine.length === 0 || spine.length > 2_000) {
      throw new Error("mobi_section_limit_exceeded");
    }
    const chapters: Array<{ id: string; html: string }> = [];
    let retainedChars = 0;
    for (const [index, entry] of spine.entries()) {
      const chapter = await parser.loadChapter(entry.id);
      const html = chapter?.html ?? "";
      retainedChars += html.length;
      if (retainedChars > 32_000_000) {
        throw new Error("mobi_content_limit_exceeded");
      }
      chapters.push({ id: entry.id, html });
      workerScope.postMessage({
        status: "progress",
        completed: index + 1,
        total: spine.length,
      });
    }
    return chapters;
  } finally {
    parser?.destroy();
  }
}
