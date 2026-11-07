export type SourceTextEncoding = "utf-8" | "utf-16le" | "utf-16be" | "gb18030";
export type SourceLineEnding = "lf" | "crlf" | "cr" | "mixed" | "none";

export type SourceTextDocument = Readonly<{
  text: string;
  encoding: SourceTextEncoding;
  bom: boolean;
  lineEnding: SourceLineEnding;
  trailingNewline: boolean;
  inferredEncoding: boolean;
  originalBytes: Uint8Array;
}>;

export class SourceTextCodecError extends Error {
  constructor(
    readonly code: "invalid_text" | "encoding_conversion_required",
    message: string,
    options?: ErrorOptions,
  ) {
    super(message, options);
    this.name = "SourceTextCodecError";
  }
}

const utf8 = new TextEncoder();
const bomBytes: Readonly<Record<SourceTextEncoding, ReadonlyArray<number>>> = {
  "utf-8": [0xef, 0xbb, 0xbf],
  "utf-16le": [0xff, 0xfe],
  "utf-16be": [0xfe, 0xff],
  gb18030: [],
};

export function decodeSourceText(input: Uint8Array): SourceTextDocument {
  const bytes = input.slice();
  let encoding: SourceTextEncoding = "utf-8";
  let bom = false;
  let inferredEncoding = false;
  let body = bytes;
  for (const candidate of ["utf-8", "utf-16le", "utf-16be"] as const) {
    const prefix = bomBytes[candidate];
    if (prefix.every((value, index) => bytes[index] === value)) {
      encoding = candidate;
      bom = true;
      body = bytes.subarray(prefix.length);
      break;
    }
  }
  if (!bom) {
    const inferred = inferUtf16(bytes);
    if (inferred !== null) {
      encoding = inferred;
      inferredEncoding = true;
    }
  }
  let text: string;
  try {
    text = strictDecoder(encoding).decode(body);
  } catch (cause) {
    if (bom || encoding !== "utf-8") {
      throw new SourceTextCodecError("invalid_text", "The declared Unicode text encoding is invalid.", { cause });
    }
    try {
      encoding = "gb18030";
      inferredEncoding = true;
      text = strictDecoder(encoding).decode(body);
    } catch (fallbackCause) {
      throw new SourceTextCodecError("invalid_text", "The source is not valid supported text.", { cause: fallbackCause });
    }
  }
  assertScalarText(text);
  return Object.freeze({
    text,
    encoding,
    bom,
    lineEnding: detectLineEnding(text),
    trailingNewline: /(?:\r\n|\r|\n)$/u.test(text),
    inferredEncoding,
    originalBytes: bytes,
  });
}

export function encodeSourceText(
  source: SourceTextDocument,
  text: string,
  options: Readonly<{ transcodeTo?: SourceTextEncoding; bom?: boolean }> = {},
): Uint8Array {
  assertScalarText(text);
  if (text === source.text && options.transcodeTo === undefined && options.bom === undefined) {
    return source.originalBytes.slice();
  }
  const encoding = options.transcodeTo ?? source.encoding;
  const bom = options.bom ?? source.bom;
  const body = encoding === "utf-8"
    ? utf8.encode(text)
    : encoding === "gb18030"
      ? encodeGb18030(text, source)
      : encodeUtf16(text, encoding);
  const prefix = bom ? bomBytes[encoding] : [];
  const bytes = new Uint8Array(prefix.length + body.length);
  bytes.set(prefix);
  bytes.set(body, prefix.length);
  if (strictDecoder(encoding).decode(body) !== text) {
    throw new SourceTextCodecError("encoding_conversion_required", "The original encoding cannot represent this edit. Choose an explicit encoding conversion.");
  }
  return bytes;
}

export function normalizedSourceText(text: string): string {
  return text.replace(/\r\n?/gu, "\n");
}

/** Restore textarea line endings without altering untouched prefix/suffix lines. */
export function restoreSourceLineEndings(previous: string, next: string): string {
  const normalized = normalizedSourceText(next);
  if (normalized === normalizedSourceText(previous)) return previous;
  const oldLines = splitLines(previous);
  const newLines = normalized.split("\n");
  let prefix = 0;
  while (prefix < oldLines.length && prefix < newLines.length && oldLines[prefix]?.text === newLines[prefix]) prefix += 1;
  let suffix = 0;
  while (suffix < oldLines.length - prefix && suffix < newLines.length - prefix &&
    oldLines[oldLines.length - 1 - suffix]?.text === newLines[newLines.length - 1 - suffix]) suffix += 1;
  const counts = new Map<string, number>();
  for (const line of oldLines) if (line.ending) counts.set(line.ending, (counts.get(line.ending) ?? 0) + 1);
  const preferred = [...counts].sort((a, b) => b[1] - a[1])[0]?.[0] ?? "\n";
  return newLines.map((line, index) => {
    if (index === newLines.length - 1) return line;
    const oldIndex = index < prefix ? index : index >= newLines.length - suffix ? oldLines.length - (newLines.length - index) : index;
    return line + (oldLines[oldIndex]?.ending || preferred);
  }).join("");
}

function strictDecoder(encoding: SourceTextEncoding): TextDecoder {
  return new TextDecoder(encoding, { fatal: true, ignoreBOM: true });
}

function assertScalarText(text: string): void {
  for (const character of text) {
    const code = character.codePointAt(0) ?? 0;
    if (code === 0 || (code >= 0xd800 && code <= 0xdfff)) {
      throw new SourceTextCodecError("invalid_text", "NUL and unpaired Unicode surrogates are not editable source text.");
    }
  }
}

function encodeUtf16(text: string, encoding: "utf-16le" | "utf-16be"): Uint8Array {
  const bytes = new Uint8Array(text.length * 2);
  const view = new DataView(bytes.buffer);
  for (let index = 0; index < text.length; index += 1) view.setUint16(index * 2, text.charCodeAt(index), encoding === "utf-16le");
  return bytes;
}

let gbTwoByteMap: Map<string, Uint8Array> | null = null;
let gbFourByteBmpMap: Map<string, Uint8Array> | null = null;

function encodeGb18030(text: string, source: SourceTextDocument): Uint8Array {
  const decoder = strictDecoder("gb18030");
  const original = new Map<string, Uint8Array>();
  if (source.encoding === "gb18030") {
    for (let offset = 0; offset < source.originalBytes.length;) {
      const first = source.originalBytes[offset] ?? 0;
      const second = source.originalBytes[offset + 1] ?? 0;
      const length = first <= 0x7f ? 1 : second >= 0x30 && second <= 0x39 ? 4 : 2;
      const token = source.originalBytes.slice(offset, offset + length);
      original.set(decoder.decode(token), token);
      offset += length;
    }
  }
  const output: number[] = [];
  for (const character of text) {
    const code = character.codePointAt(0) ?? 0;
    let token = original.get(character);
    if (token === undefined && code <= 0x7f) token = Uint8Array.of(code);
    if (token === undefined) {
      gbTwoByteMap ??= buildGbTwoByteMap(decoder);
      token = gbTwoByteMap.get(character);
    }
    if (token === undefined && code <= 0xffff) {
      gbFourByteBmpMap ??= buildGbFourByteBmpMap(decoder);
      token = gbFourByteBmpMap.get(character);
    }
    if (token === undefined && code >= 0x10000) {
      const candidate = gbPointerBytes(code - 0x10000 + 189000);
      try { if (decoder.decode(candidate) === character) token = candidate; } catch { /* Explicit conversion remains available. */ }
    }
    if (token === undefined) throw new SourceTextCodecError("encoding_conversion_required", "This character has no verified round-trip in the source encoding. Choose an explicit encoding conversion.");
    output.push(...token);
  }
  return Uint8Array.from(output);
}

function buildGbTwoByteMap(decoder: TextDecoder): Map<string, Uint8Array> {
  const map = new Map<string, Uint8Array>();
  for (let lead = 0x81; lead <= 0xfe; lead += 1) for (let trail = 0x40; trail <= 0xfe; trail += 1) {
    if (trail === 0x7f) continue;
    const bytes = Uint8Array.of(lead, trail);
    try {
      const value = decoder.decode(bytes);
      if ([...value].length === 1 && !map.has(value)) map.set(value, bytes);
    } catch { /* Not every byte pair is assigned. */ }
  }
  return map;
}

function buildGbFourByteBmpMap(decoder: TextDecoder): Map<string, Uint8Array> {
  const map = new Map<string, Uint8Array>();
  for (let pointer = 0; pointer < 65536; pointer += 1) {
    const bytes = gbPointerBytes(pointer);
    try {
      const value = decoder.decode(bytes);
      if (value.length === 1 && !map.has(value)) map.set(value, bytes);
    } catch { /* Keep unassigned byte sequences out of the inverse map. */ }
  }
  return map;
}

function gbPointerBytes(pointer: number): Uint8Array {
  const fourth = pointer % 10; pointer = Math.floor(pointer / 10);
  const third = pointer % 126; pointer = Math.floor(pointer / 126);
  const second = pointer % 10; pointer = Math.floor(pointer / 10);
  return Uint8Array.of(pointer + 0x81, second + 0x30, third + 0x81, fourth + 0x30);
}

function inferUtf16(bytes: Uint8Array): "utf-16le" | "utf-16be" | null {
  if (bytes.length < 4 || bytes.length % 2 !== 0) return null;
  const pairs = Math.min(bytes.length / 2, 256);
  let even = 0; let odd = 0;
  for (let index = 0; index < pairs * 2; index += 2) {
    if (bytes[index] === 0) even += 1;
    if (bytes[index + 1] === 0) odd += 1;
  }
  if (odd / pairs > 0.35 && even / pairs < 0.1) return "utf-16le";
  if (even / pairs > 0.35 && odd / pairs < 0.1) return "utf-16be";
  return null;
}

function detectLineEnding(text: string): SourceLineEnding {
  const endings = new Set(splitLines(text).map((line) => line.ending).filter(Boolean));
  return endings.size > 1 ? "mixed" : endings.has("\r\n") ? "crlf" : endings.has("\r") ? "cr" : endings.has("\n") ? "lf" : "none";
}

function splitLines(text: string): Array<{ text: string; ending: string }> {
  const lines: Array<{ text: string; ending: string }> = [];
  const pattern = /\r\n|\r|\n/gu;
  let start = 0;
  for (const match of text.matchAll(pattern)) {
    const index = match.index;
    lines.push({ text: text.slice(start, index), ending: match[0] });
    start = index + match[0].length;
  }
  lines.push({ text: text.slice(start), ending: "" });
  return lines;
}
