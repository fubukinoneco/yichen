export const TIMED_TEXT_MAX_SOURCE_BYTES = 1_048_576;
export const TIMED_TEXT_MAX_CUES = 10_000;
export const TIMED_TEXT_MAX_CUE_TEXT = 2_048;
export const TIMED_TEXT_MAX_TIME_MS = 604_800_000;

export type TimedTextFormat =
  | "lrc"
  | "srt"
  | "vtt"
  | "ass"
  | "ssa"
  | "bilibili_xml"
  | "dplayer_json";

export type TimedTextCue = Readonly<{
  id: string;
  start_ms: number;
  end_ms: number | null;
  text: string;
  mode?: "scroll" | "top" | "bottom" | "subtitle";
  color?: string | null;
  size_percent?: number;
}>;

export type TimedTextDocument = Readonly<{
  format: TimedTextFormat;
  cues: ReadonlyArray<TimedTextCue>;
  metadata: Readonly<Record<string, string>>;
}>;

export type TimedTextParseInput = Readonly<{
  bytes: Uint8Array;
  source_name: string;
  format: TimedTextFormat | null;
}>;

export class TimedTextError extends Error {
  readonly code:
    | "invalid_cue"
    | "invalid_document"
    | "source_too_large"
    | "unsupported_format";

  constructor(code: TimedTextError["code"], message: string) {
    super(message);
    this.name = "TimedTextError";
    this.code = code;
  }
}

export function parseTimedText(input: TimedTextParseInput): TimedTextDocument {
  if (
    input === null ||
    typeof input !== "object" ||
    !(input.bytes instanceof Uint8Array) ||
    input.bytes.byteLength === 0 ||
    input.bytes.byteLength > TIMED_TEXT_MAX_SOURCE_BYTES ||
    typeof input.source_name !== "string" ||
    Array.from(input.source_name).length < 1 ||
    Array.from(input.source_name).length > 256 ||
    !/\S/u.test(input.source_name) ||
    !(
      input.format === null ||
      [
        "lrc",
        "srt",
        "vtt",
        "ass",
        "ssa",
        "bilibili_xml",
        "dplayer_json",
      ].includes(input.format)
    )
  ) {
    throw new TimedTextError(
      input?.bytes instanceof Uint8Array &&
        input.bytes.byteLength > TIMED_TEXT_MAX_SOURCE_BYTES
        ? "source_too_large"
        : "invalid_document",
      "The timed-text source is empty, too large, or invalid.",
    );
  }
  const text = decodeTimedText(input.bytes)
    .replace(/^\uFEFF/u, "")
    .replaceAll("\r\n", "\n")
    .replaceAll("\r", "\n");
  const format = input.format ?? formatFromName(input.source_name, text);
  const parsed =
    format === "lrc"
      ? parseLrc(text)
      : format === "srt"
        ? parseSrt(text)
        : format === "vtt"
          ? parseVtt(text)
          : format === "ass" || format === "ssa"
            ? parseAss(text)
            : format === "bilibili_xml"
              ? parseBilibiliXml(text)
              : parseDplayerJson(text);
  const ordered = parsed.cues
    .map((cue, index) => ({ ...cue, order: index }))
    .sort(
      (left, right) => left.startMs - right.startMs || left.order - right.order,
    )
    .slice(0, TIMED_TEXT_MAX_CUES);
  const nextDistinctStart = new Array<number | null>(ordered.length).fill(null);
  let groupStart = 0;
  while (groupStart < ordered.length) {
    let groupEnd = groupStart + 1;
    while (
      groupEnd < ordered.length &&
      ordered[groupEnd]?.startMs === ordered[groupStart]?.startMs
    ) {
      groupEnd += 1;
    }
    const nextStart = ordered[groupEnd]?.startMs ?? null;
    nextDistinctStart.fill(nextStart, groupStart, groupEnd);
    groupStart = groupEnd;
  }
  const cues: TimedTextCue[] = ordered.map((cue, index) => {
    const nextStart = nextDistinctStart[index] ?? null;
    const extra: {
      mode?: "scroll" | "top" | "bottom" | "subtitle";
      color?: string | null;
      size_percent?: number;
    } = {};
    if (cue.mode !== undefined) extra.mode = cue.mode;
    if (cue.color !== undefined) extra.color = cue.color;
    if (cue.sizePercent !== undefined) extra.size_percent = cue.sizePercent;
    return Object.freeze({
      id: cue.id,
      start_ms: cue.startMs,
      end_ms:
        cue.endMs ??
        (nextStart === null ? null : Math.max(cue.startMs, nextStart)),
      text: cue.text,
      ...extra,
    });
  });
  return Object.freeze({
    format,
    cues: Object.freeze(cues),
    metadata: Object.freeze(parsed.metadata),
  });
}

function decodeTimedText(bytes: Uint8Array): string {
  if (bytes.byteLength >= 2 && bytes[0] === 0xff && bytes[1] === 0xfe) {
    return new TextDecoder("utf-16le", { fatal: false }).decode(
      bytes.subarray(2),
    );
  }
  if (bytes.byteLength >= 2 && bytes[0] === 0xfe && bytes[1] === 0xff) {
    const swapped = bytes.slice(2);
    for (let index = 0; index + 1 < swapped.length; index += 2) {
      const first = swapped[index] ?? 0;
      swapped[index] = swapped[index + 1] ?? 0;
      swapped[index + 1] = first;
    }
    return new TextDecoder("utf-16le", { fatal: false }).decode(swapped);
  }
  const source =
    bytes[0] === 0xef && bytes[1] === 0xbb && bytes[2] === 0xbf
      ? bytes.subarray(3)
      : bytes;
  try {
    return new TextDecoder("utf-8", { fatal: true }).decode(source);
  } catch {
    try {
      return new TextDecoder("gb18030", { fatal: true }).decode(source);
    } catch {
      return new TextDecoder("utf-8", { fatal: false }).decode(source);
    }
  }
}

type MutableCue = {
  id: string;
  startMs: number;
  endMs: number | null;
  text: string;
  mode?: "scroll" | "top" | "bottom" | "subtitle";
  color?: string | null;
  sizePercent?: number;
};

type LrcMetadataLine = Readonly<{ key: string; value: string }>;

function formatFromName(name: string, text: string): TimedTextFormat {
  const extension = name.toLowerCase().split(".").pop();
  if (extension === "lrc") return "lrc";
  if (extension === "srt") return "srt";
  if (extension === "vtt" || /^WEBVTT(?:\s|$)/u.test(text)) return "vtt";
  if (extension === "ass") return "ass";
  if (extension === "ssa") return "ssa";
  if (extension === "xml" && /<d\s+p=/iu.test(text)) return "bilibili_xml";
  if (extension === "json") return "dplayer_json";
  if (/<d\s+p=/iu.test(text)) return "bilibili_xml";
  if (/^\[script info\]/imu.test(text)) return "ass";
  throw new TimedTextError(
    "unsupported_format",
    "Supported timed-text formats are LRC, SRT, WebVTT, ASS, SSA, Bilibili XML, and DPlayer JSON.",
  );
}

function parseAss(text: string): {
  cues: MutableCue[];
  metadata: Record<string, string>;
} {
  const cues: MutableCue[] = [];
  const lines = text.split("\n");
  let inEvents = false;
  let formatFields: string[] | null = null;
  for (const rawLine of lines) {
    const line = rawLine.trim();
    if (/^\[[^\]]{1,64}\]$/u.test(line)) {
      inEvents = line.toLowerCase() === "[events]";
      if (inEvents) formatFields = null;
      continue;
    }
    if (!inEvents) continue;
    const formatMatch = /^Format:\s*(.+)$/iu.exec(line);
    if (formatMatch !== null) {
      formatFields = (formatMatch[1] ?? "")
        .split(",")
        .map((field) => field.trim().toLowerCase());
      continue;
    }
    const dialogueMatch = /^(Dialogue|Comment):\s*(.+)$/iu.exec(line);
    if (dialogueMatch === null || formatFields === null) continue;
    if ((dialogueMatch[1] ?? "").toLowerCase() === "comment") continue;
    const fields = splitAssFields(dialogueMatch[2] ?? "", formatFields.length);
    const values = new Map<string, string>();
    formatFields.forEach((field, index) => {
      values.set(field, fields[index] ?? "");
    });
    const startMs = parseAssTimestamp(values.get("start") ?? "");
    const endMs = parseAssTimestamp(values.get("end") ?? "");
    if (startMs === null || endMs === null || endMs < startMs) continue;
    const rawText = values.get("text") ?? "";
    const body = normalizeCueText(rawText, { keepAngleBrackets: true });
    if (body.length === 0) continue;
    const mode = assModeFromText(rawText);
    const color = assColorFromText(rawText);
    cues.push({
      id: `ass-${cues.length + 1}`,
      startMs,
      endMs,
      text: body,
      ...(mode === null ? {} : { mode }),
      ...(color === null ? {} : { color }),
    });
    requireCueCapacity(cues);
  }
  return { cues, metadata: {} };
}

function splitAssFields(value: string, fieldCount: number): string[] {
  const parts = value.split(",");
  if (parts.length <= fieldCount) return parts;
  const head = parts.slice(0, Math.max(1, fieldCount - 1));
  const tail = parts.slice(Math.max(1, fieldCount - 1)).join(",");
  return [...head, tail];
}

function parseAssTimestamp(value: string): number | null {
  const match = /^(\d{1,3}):(\d{1,2}):(\d{1,2})[.:](\d{1,3})$/u.exec(
    value.trim(),
  );
  if (match === null) return null;
  const hours = Number(match[1]);
  const minutes = Number(match[2]);
  const seconds = Number(match[3]);
  const fraction = Number((match[4] ?? "0").padEnd(3, "0").slice(0, 3));
  if (minutes >= 60 || seconds >= 60) return null;
  try {
    return boundedTime(
      hours * 3_600_000 + minutes * 60_000 + seconds * 1_000 + fraction,
    );
  } catch {
    return null;
  }
}

function assModeFromText(value: string): "scroll" | "top" | "bottom" | null {
  const match = /\\(?:an)(\d)/u.exec(value);
  if (match === null) return null;
  const alignment = Number(match[1]);
  if (alignment >= 7) return "top";
  if (alignment >= 1) return "bottom";
  return null;
}

function assColorFromText(value: string): string | null {
  const match = /\\[12]?c&H([0-9a-fA-F]{6})&/u.exec(value);
  if (match === null) return null;
  const bgr = match[1] ?? "";
  const red = bgr.slice(4, 6);
  const green = bgr.slice(2, 4);
  const blue = bgr.slice(0, 2);
  return `#${red}${green}${blue}`.toUpperCase();
}

function parseBilibiliXml(text: string): {
  cues: MutableCue[];
  metadata: Record<string, string>;
} {
  const cues: MutableCue[] = [];
  for (const match of text.matchAll(
    /<d\s+p="([^"]+)"[^>]*>([\s\S]*?)<\/d>/giu,
  )) {
    const fields = (match[1] ?? "").split(",");
    const timeSeconds = Number(fields[0]);
    const mode = Number(fields[1]);
    const color = Number(fields[3]);
    const rawBody = decodeXmlEntities(match[2] ?? "");
    if (!Number.isFinite(timeSeconds) || timeSeconds < 0) continue;
    const body = normalizeCueText(rawBody, { keepAngleBrackets: true });
    if (body.length === 0) continue;
    const cueMode = mode === 4 ? "bottom" : mode === 5 ? "top" : "scroll";
    const startMs = boundedTime(Math.round(timeSeconds * 1_000));
    const durationMs = cueMode === "scroll" ? 4_000 : 5_000;
    cues.push({
      id: `bili-${cues.length + 1}`,
      startMs,
      endMs: boundedTime(startMs + durationMs),
      text: body,
      mode: cueMode,
      ...(Number.isSafeInteger(color) && color > 0
        ? { color: danmakuColor(color) }
        : {}),
    });
    requireCueCapacity(cues);
  }
  return { cues, metadata: {} };
}

function parseDplayerJson(text: string): {
  cues: MutableCue[];
  metadata: Record<string, string>;
} {
  let entries: unknown;
  try {
    entries = JSON.parse(text);
  } catch {
    throw new TimedTextError(
      "invalid_document",
      "The DPlayer JSON document is malformed.",
    );
  }
  if (!Array.isArray(entries)) {
    throw new TimedTextError(
      "invalid_document",
      "The DPlayer JSON document must be an array.",
    );
  }
  const cues: MutableCue[] = [];
  for (const entry of entries) {
    const arrayEntry = Array.isArray(entry) ? entry : null;
    const objectEntry =
      entry !== null && typeof entry === "object" && !arrayEntry
        ? (entry as Readonly<Record<string, unknown>>)
        : null;
    if (arrayEntry === null && objectEntry === null) continue;
    const time = arrayEntry !== null ? arrayEntry[0] : objectEntry?.time;
    const mode = arrayEntry !== null ? arrayEntry[1] : objectEntry?.mode;
    const color = arrayEntry !== null ? arrayEntry[2] : objectEntry?.color;
    const rawText = arrayEntry !== null ? arrayEntry[4] : objectEntry?.text;
    if (typeof time !== "number" || typeof rawText !== "string") continue;
    const body = normalizeCueText(rawText, { keepAngleBrackets: true });
    if (body.length === 0) continue;
    const cueMode = mode === 1 ? "top" : mode === 2 ? "bottom" : "scroll";
    const startMs = boundedTime(Math.round(time * 1_000));
    const durationMs = cueMode === "scroll" ? 4_000 : 5_000;
    cues.push({
      id: `dp-${cues.length + 1}`,
      startMs,
      endMs: boundedTime(startMs + durationMs),
      text: body,
      mode: cueMode,
      ...(typeof color === "number" && Number.isSafeInteger(color) && color > 0
        ? { color: danmakuColor(color) }
        : {}),
    });
    requireCueCapacity(cues);
  }
  return { cues, metadata: {} };
}

function decodeXmlEntities(value: string): string {
  return value
    .replace(/&#x([0-9a-fA-F]{1,6});/gu, (_, hex: string) =>
      safeCodePoint(Number.parseInt(hex, 16)),
    )
    .replace(/&#(\d{1,7});/gu, (_, decimal: string) =>
      safeCodePoint(Number(decimal)),
    )
    .replace(/&quot;/giu, '"')
    .replace(/&apos;/giu, "'")
    .replace(/&lt;/giu, "<")
    .replace(/&gt;/giu, ">")
    .replace(/&amp;/giu, "&");
}

function safeCodePoint(value: number): string {
  if (
    !Number.isSafeInteger(value) ||
    value <= 0 ||
    value > 0x10ffff ||
    (value >= 0xd800 && value <= 0xdfff)
  ) {
    return "\uFFFD";
  }
  return String.fromCodePoint(value);
}

function danmakuColor(value: number): string {
  return `#${value.toString(16).padStart(6, "0").slice(-6).toUpperCase()}`;
}

function parseLrc(text: string): {
  cues: MutableCue[];
  metadata: Record<string, string>;
} {
  const cues: MutableCue[] = [];
  const metadata: Record<string, string> = {};
  const lines = text.split("\n");
  let offsetMs = 0;
  for (const rawLine of lines) {
    const line = rawLine.trim();
    if (line.length === 0) continue;
    const metadataLine = parseLrcMetadataLine(line);
    if (metadataLine === null) continue;
    const { key, value } = metadataLine;
    if (key === "offset") {
      if (/^[+-]?\d{1,5}$/u.test(value)) {
        const parsed = Number(value);
        if (Number.isSafeInteger(parsed) && Math.abs(parsed) <= 60_000) {
          offsetMs = parsed;
        }
      }
    } else if (["al", "ar", "au", "by", "re", "ti", "ve"].includes(key)) {
      metadata[key] = value;
    }
  }
  for (const rawLine of lines) {
    const line = rawLine.trim();
    if (line.length === 0) continue;
    if (parseLrcMetadataLine(line) !== null) continue;
    const tags = [
      ...line.matchAll(/\[(\d{1,3}):(\d{2})(?:[.:](\d{1,3}))?\]/gu),
    ];
    if (tags.length === 0) continue;
    const body = normalizeCueText(line.replace(/^(?:\[[^\]]+\])+/u, ""));
    if (body.length === 0) continue;
    for (const tag of tags) {
      const minutes = Number(tag[1]);
      const seconds = Number(tag[2]);
      const fraction = tag[3] ?? "0";
      const milliseconds = Number(fraction.padEnd(3, "0").slice(0, 3));
      if (seconds >= 60) continue;
      const startMs = boundedTime(
        Math.max(
          0,
          minutes * 60_000 + seconds * 1_000 + milliseconds + offsetMs,
        ),
      );
      cues.push({
        id: `lrc-${cues.length + 1}`,
        startMs,
        endMs: null,
        text: body,
      });
      requireCueCapacity(cues);
    }
  }
  return { cues, metadata };
}

function parseLrcMetadataLine(line: string): LrcMetadataLine | null {
  const match = /^\[([A-Za-z]{1,16}):([^\]]*)\]$/u.exec(line);
  if (match === null) return null;
  const value = (match[2] ?? "").trim();
  if (Array.from(value).length > 256) return null;
  return { key: (match[1] ?? "").toLowerCase(), value };
}

function parseSrt(text: string): {
  cues: MutableCue[];
  metadata: Record<string, string>;
} {
  const cues: MutableCue[] = [];
  for (const block of text.split(/(?:\n[\t ]*){2,}/u)) {
    const lines = block.split("\n").map((line) => line.trimEnd());
    if (lines.length < 2) continue;
    const timingIndex = lines.findIndex((line) => line.includes("-->"));
    if (timingIndex < 0) continue;
    const times = parseTimeRange(lines[timingIndex] ?? "", "srt");
    const body = normalizeCueText(lines.slice(timingIndex + 1).join("\n"));
    if (body.length === 0) continue;
    cues.push({
      id:
        timingIndex > 0
          ? normalizedId(lines[0] ?? "", `srt-${cues.length + 1}`)
          : `srt-${cues.length + 1}`,
      ...times,
      text: body,
    });
    requireCueCapacity(cues);
  }
  return { cues, metadata: {} };
}

function parseVtt(text: string): {
  cues: MutableCue[];
  metadata: Record<string, string>;
} {
  if (!/^WEBVTT(?:\s|$)/u.test(text)) {
    throw new TimedTextError(
      "invalid_document",
      "The WebVTT header is missing.",
    );
  }
  const cues: MutableCue[] = [];
  const body = text.replace(/^WEBVTT[^\n]*\n/u, "");
  for (const block of body.split(/(?:\n[\t ]*){2,}/u)) {
    const lines = block.split("\n").map((line) => line.trimEnd());
    if (/^NOTE(?:[ \t]|$)/u.test(lines[0] ?? "") || lines[0] === "STYLE") {
      continue;
    }
    const timingIndex = lines.findIndex((line) => line.includes("-->"));
    if (timingIndex < 0) continue;
    const times = parseTimeRange(lines[timingIndex] ?? "", "vtt");
    const bodyText = normalizeCueText(lines.slice(timingIndex + 1).join("\n"));
    if (bodyText.length === 0) continue;
    cues.push({
      id:
        timingIndex > 0
          ? normalizedId(lines[0] ?? "", `vtt-${cues.length + 1}`)
          : `vtt-${cues.length + 1}`,
      ...times,
      text: bodyText,
    });
    requireCueCapacity(cues);
  }
  return { cues, metadata: {} };
}

function parseTimeRange(
  line: string,
  format: "srt" | "vtt",
): Pick<MutableCue, "startMs" | "endMs"> {
  const [startRaw, right] = line.split("-->", 2);
  const endRaw = right?.trim().split(/\s+/u)[0];
  if (startRaw === undefined || endRaw === undefined) {
    throw new TimedTextError(
      "invalid_cue",
      "A timed-text cue has an invalid time range.",
    );
  }
  const startMs = parseTimestamp(startRaw.trim(), format);
  const endMs = parseTimestamp(endRaw, format);
  if (endMs < startMs) {
    throw new TimedTextError(
      "invalid_cue",
      "A timed-text cue ends before it starts.",
    );
  }
  return { startMs, endMs };
}

function parseTimestamp(value: string, format: "srt" | "vtt"): number {
  const normalized = format === "srt" ? value.replace(",", ".") : value;
  const hoursMatch = /^(\d{2,3}):(\d{2}):(\d{2})\.(\d{3})$/u.exec(normalized);
  const minutesMatch = /^(\d{2}):(\d{2})\.(\d{3})$/u.exec(normalized);
  const match = hoursMatch ?? minutesMatch;
  if (match === null) {
    throw new TimedTextError(
      "invalid_cue",
      "A timed-text timestamp is malformed.",
    );
  }
  const hasHours = hoursMatch !== null;
  const hours = hasHours ? Number(match[1]) : 0;
  const minutes = Number(match[hasHours ? 2 : 1]);
  const seconds = Number(match[hasHours ? 3 : 2]);
  const milliseconds = Number(match[hasHours ? 4 : 3]);
  if (seconds >= 60 || minutes >= 60) {
    throw new TimedTextError(
      "invalid_cue",
      "A timed-text timestamp is out of range.",
    );
  }
  return boundedTime(
    hours * 3_600_000 + minutes * 60_000 + seconds * 1_000 + milliseconds,
  );
}

function normalizeCueText(
  value: string,
  options: Readonly<{ keepAngleBrackets?: boolean }> = {},
): string {
  const text = value
    .replace(
      options.keepAngleBrackets === true ? /(?!)/gu : /<[^>]{0,256}>/gu,
      "",
    )
    .replace(/\{\\[^}]{0,256}\}/gu, "")
    .replace(/&nbsp;/giu, " ")
    .replace(/&lt;/giu, "<")
    .replace(/&gt;/giu, ">")
    .replace(/&amp;/giu, "&")
    .replace(/[\t ]+/gu, " ")
    .trim();
  if (Array.from(text).length > TIMED_TEXT_MAX_CUE_TEXT) {
    throw new TimedTextError(
      "invalid_cue",
      "A timed-text cue exceeds the text limit.",
    );
  }
  return text;
}

function normalizedId(value: string, fallback: string): string {
  const normalized = value
    .trim()
    .replace(/[^A-Za-z0-9._:-]/gu, "-")
    .slice(0, 128);
  return normalized.length > 0 ? normalized : fallback;
}

function boundedTime(value: number): number {
  if (
    !Number.isSafeInteger(value) ||
    value < 0 ||
    value > TIMED_TEXT_MAX_TIME_MS
  ) {
    throw new TimedTextError(
      "invalid_cue",
      "A timed-text timestamp exceeds the supported range.",
    );
  }
  return value;
}

function requireCueCapacity(cues: ReadonlyArray<MutableCue>): void {
  if (cues.length > TIMED_TEXT_MAX_CUES) {
    throw new TimedTextError(
      "invalid_document",
      "The timed-text cue count exceeds the limit.",
    );
  }
}
