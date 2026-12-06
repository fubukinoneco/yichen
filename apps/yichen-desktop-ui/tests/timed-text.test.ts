import assert from "node:assert/strict";
import test from "node:test";

import {
  parseTimedText,
  TimedTextError,
  type TimedTextParseInput,
} from "../src/tools/timed-text/index.js";

const encode = (value: string) => new TextEncoder().encode(value);

test("LRC parser keeps metadata, stable ordering, offset, and inferred cue ends", () => {
  const document = parseTimedText({
    source_name: "song.lrc",
    format: null,
    bytes: encode(
      "[ti:Example]\n[offset:100]\n[00:02.50]Second\n[00:01.00][00:03.000]First <b>line</b>",
    ),
  });
  assert.equal(document.format, "lrc");
  assert.equal(document.metadata.ti, "Example");
  assert.deepEqual(
    document.cues.map(({ start_ms, end_ms, text }) => ({
      start_ms,
      end_ms,
      text,
    })),
    [
      { start_ms: 1_100, end_ms: 2_600, text: "First line" },
      { start_ms: 2_600, end_ms: 3_100, text: "Second" },
      { start_ms: 3_100, end_ms: null, text: "First line" },
    ],
  );
});

test("SRT and WebVTT parse plain text without treating a timing line as an id", () => {
  const srt = parseTimedText({
    source_name: "captions.srt",
    format: null,
    bytes: encode("00:00:01,000 --> 00:00:02,000\nHello <i>there</i>"),
  });
  assert.deepEqual(srt.cues[0], {
    id: "srt-1",
    start_ms: 1_000,
    end_ms: 2_000,
    text: "Hello there",
  });

  const vtt = parseTimedText({
    source_name: "captions.vtt",
    format: null,
    bytes: encode(
      "WEBVTT\n\nSTYLE\n::cue { color: red }\n\nintro\n00:00.500 --> 00:01.250 align:start\nWelcome &amp; stay",
    ),
  });
  assert.deepEqual(vtt.cues[0], {
    id: "intro",
    start_ms: 500,
    end_ms: 1_250,
    text: "Welcome & stay",
  });
});

test("SRT and WebVTT accept whitespace-only cue separators", () => {
  const srt = parseTimedText({
    source_name: "spaces.srt",
    format: "srt",
    bytes: encode(
      "1\n00:00:00,000 --> 00:00:01,000\nFirst\n \t \n2\n00:00:01,000 --> 00:00:02,000\nSecond",
    ),
  });
  assert.deepEqual(
    srt.cues.map((cue) => cue.text),
    ["First", "Second"],
  );

  const vtt = parseTimedText({
    source_name: "spaces.vtt",
    format: "vtt",
    bytes: encode(
      "WEBVTT\n\n00:00.000 --> 00:01.000\nFirst\n   \n00:01.000 --> 00:02.000\nSecond",
    ),
  });
  assert.deepEqual(
    vtt.cues.map((cue) => cue.text),
    ["First", "Second"],
  );
});

test("WebVTT skips real NOTE blocks without dropping NOTE-prefixed cue ids", () => {
  const document = parseTimedText({
    source_name: "notes.vtt",
    format: "vtt",
    bytes: encode(
      "WEBVTT\n\nNOTE actual comment\nnot a cue\n\nNOTEworthy\n00:00.000 --> 00:01.000\nKept cue",
    ),
  });
  assert.deepEqual(
    document.cues.map((cue) => ({ id: cue.id, text: cue.text })),
    [{ id: "NOTEworthy", text: "Kept cue" }],
  );
});

test("timed-text parser rejects reverse ranges and unknown formats", () => {
  assert.throws(
    () =>
      parseTimedText({
        source_name: "bad.srt",
        format: null,
        bytes: encode("1\n00:00:02,000 --> 00:00:01,000\nBackwards"),
      }),
    (error: unknown) =>
      error instanceof TimedTextError && error.code === "invalid_cue",
  );
  assert.throws(
    () =>
      parseTimedText({
        source_name: "captions.txt",
        format: null,
        bytes: encode("plain"),
      }),
    (error: unknown) =>
      error instanceof TimedTextError && error.code === "unsupported_format",
  );
  for (const timestamp of ["00:-1:00,000", "1.5:00:00,000"]) {
    assert.throws(
      () =>
        parseTimedText({
          source_name: "bad.srt",
          format: null,
          bytes: encode(`${timestamp} --> 00:01:00,000\nInvalid`),
        }),
      (error: unknown) =>
        error instanceof TimedTextError && error.code === "invalid_cue",
    );
  }
});

test("timed-text catalog boundary requires an explicit nullable format", () => {
  const bytes = encode("[00:01.00]Ready");
  for (const input of [
    { source_name: "ready.lrc", bytes },
    { source_name: "ready.lrc", format: "txt", bytes },
  ]) {
    assert.throws(
      () => parseTimedText(input as unknown as TimedTextParseInput),
      (error: unknown) =>
        error instanceof TimedTextError && error.code === "invalid_document",
    );
  }
  assert.equal(
    parseTimedText({ source_name: "ready.lrc", format: null, bytes }).format,
    "lrc",
  );
});

test("LRC offset metadata applies globally regardless of line order", () => {
  const document = parseTimedText({
    source_name: "late-offset.lrc",
    format: null,
    bytes: encode("[00:01.00]First\n[offset:250]\n[00:02.00]Second"),
  });
  assert.deepEqual(
    document.cues.map((cue) => cue.start_ms),
    [1_250, 2_250],
  );
});

test("LRC clamps negative offsets and keeps co-timed cues visible", () => {
  const document = parseTimedText({
    source_name: "translation.lrc",
    format: null,
    bytes: encode(
      "[offset:-1000]\n[00:00.50]Intro\n[00:02.00]Original\n[00:02.00]Translation\n[00:03.00]Next",
    ),
  });
  assert.equal(document.cues[0]?.start_ms, 0);
  assert.equal(document.cues[1]?.end_ms, 2_000);
  assert.equal(document.cues[2]?.end_ms, 2_000);
});

test("timed-text parser accepts UTF-16 and GB18030 legacy lyrics", () => {
  const prefix = new TextEncoder().encode("[00:01.00]");
  const gb18030 = new Uint8Array([...prefix, 0xc4, 0xe3, 0xba, 0xc3]);
  assert.equal(
    parseTimedText({
      source_name: "legacy.lrc",
      format: null,
      bytes: gb18030,
    }).cues[0]?.text,
    "你好",
  );

  const utf16Body = "[00:02.00]世界";
  const utf16 = new Uint8Array(2 + utf16Body.length * 2);
  utf16.set([0xff, 0xfe]);
  for (let index = 0; index < utf16Body.length; index += 1) {
    const code = utf16Body.charCodeAt(index);
    utf16[2 + index * 2] = code & 0xff;
    utf16[3 + index * 2] = code >> 8;
  }
  assert.equal(
    parseTimedText({
      source_name: "utf16.lrc",
      format: null,
      bytes: utf16,
    }).cues[0]?.text,
    "世界",
  );
});

test("timed-text catalog bounds count astral characters as Unicode code points", () => {
  const metadata = "😀".repeat(256);
  const cue = "🎵".repeat(2_048);
  const document = parseTimedText({
    source_name: "unicode.lrc",
    format: "lrc",
    bytes: encode(`[ti:${metadata}]\n[00:00.00]${cue}`),
  });
  assert.equal(document.metadata.ti, metadata);
  assert.equal(document.cues[0]?.text, cue);
});

test("ASS and SSA cues parse timing, override-stripped text, alignment, and color", () => {
  const ass = parseTimedText({
    source_name: "danmaku.ass",
    format: null,
    bytes: encode(
      [
        "[Script Info]",
        "ScriptType: v4.00+",
        "",
        "[Events]",
        "Format: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text",
        "Dialogue: 0,0:00:01.20,0:00:05.20,Default,,0,0,0,,{\\an8\\c&H00FF00&}Top 弹幕",
        "Dialogue: 0,0:00:02.00,0:00:06.00,Default,,0,0,0,,{\\an2}Bottom line",
        "Comment: 0,0:00:00.00,0:00:01.00,Default,,0,0,0,,ignored",
        "Dialogue: 0,0:00:03.00,0:00:04.00,Default,,0,0,0,,Text, with, commas",
      ].join("\n"),
    ),
  });
  assert.equal(ass.format, "ass");
  assert.deepEqual(
    ass.cues.map((cue) => ({
      start_ms: cue.start_ms,
      end_ms: cue.end_ms,
      text: cue.text,
      mode: cue.mode,
      color: cue.color,
    })),
    [
      {
        start_ms: 1_200,
        end_ms: 5_200,
        text: "Top 弹幕",
        mode: "top",
        color: "#00FF00",
      },
      {
        start_ms: 2_000,
        end_ms: 6_000,
        text: "Bottom line",
        mode: "bottom",
        color: undefined,
      },
      {
        start_ms: 3_000,
        end_ms: 4_000,
        text: "Text, with, commas",
        mode: undefined,
        color: undefined,
      },
    ],
  );
});

test("Bilibili danmaku XML parses time, mode, color, and XML entities", () => {
  const document = parseTimedText({
    source_name: "danmaku.xml",
    format: null,
    bytes: encode(
      [
        '<?xml version="1.0" encoding="UTF-8"?>',
        "<i>",
        '<d p="1.50,1,25,16711680,0,0,user,1">滚动 &amp; 弹幕</d>',
        '<d p="2.00,4,25,65280,0,0,user,2">底部 弹幕</d>',
        '<d p="3.00,5,25,255,0,0,user,3">顶部 &lt;弹幕&gt;</d>',
        "</i>",
      ].join("\n"),
    ),
  });
  assert.equal(document.format, "bilibili_xml");
  assert.deepEqual(
    document.cues.map((cue) => ({
      start_ms: cue.start_ms,
      end_ms: cue.end_ms,
      text: cue.text,
      mode: cue.mode,
      color: cue.color,
    })),
    [
      {
        start_ms: 1_500,
        end_ms: 5_500,
        text: "滚动 & 弹幕",
        mode: "scroll",
        color: "#FF0000",
      },
      {
        start_ms: 2_000,
        end_ms: 7_000,
        text: "底部 弹幕",
        mode: "bottom",
        color: "#00FF00",
      },
      {
        start_ms: 3_000,
        end_ms: 8_000,
        text: "顶部 <弹幕>",
        mode: "top",
        color: "#0000FF",
      },
    ],
  );
});

test("DPlayer JSON danmaku arrays and objects parse with bounded defaults", () => {
  const arrayDocument = parseTimedText({
    source_name: "danmaku.json",
    format: "dplayer_json",
    bytes: encode(
      JSON.stringify([
        [1.25, 0, 16711680, "author-a", "array 弹幕"],
        [2.5, 1, 65280, "author-b", "top 弹幕"],
      ]),
    ),
  });
  assert.deepEqual(
    arrayDocument.cues.map((cue) => ({
      start_ms: cue.start_ms,
      end_ms: cue.end_ms,
      text: cue.text,
      mode: cue.mode,
      color: cue.color,
    })),
    [
      {
        start_ms: 1_250,
        end_ms: 5_250,
        text: "array 弹幕",
        mode: "scroll",
        color: "#FF0000",
      },
      {
        start_ms: 2_500,
        end_ms: 7_500,
        text: "top 弹幕",
        mode: "top",
        color: "#00FF00",
      },
    ],
  );

  const objectDocument = parseTimedText({
    source_name: "danmaku-object.json",
    format: "dplayer_json",
    bytes: encode(
      JSON.stringify([
        { time: 3, mode: 2, color: 255, author: "a", text: "object 弹幕" },
      ]),
    ),
  });
  assert.equal(objectDocument.cues[0]?.mode, "bottom");
  assert.equal(objectDocument.cues[0]?.color, "#0000FF");

  assert.throws(
    () =>
      parseTimedText({
        source_name: "bad.json",
        format: "dplayer_json",
        bytes: encode("{not json"),
      }),
    (error: unknown) =>
      error instanceof TimedTextError && error.code === "invalid_document",
  );
});

test("format detection covers ASS, SSA, Bilibili XML, and DPlayer JSON", () => {
  assert.equal(
    parseTimedText({
      source_name: "subs.ass",
      format: null,
      bytes: encode("[Script Info]\n[Events]"),
    }).format,
    "ass",
  );
  assert.equal(
    parseTimedText({
      source_name: "subs.ssa",
      format: null,
      bytes: encode("[Script Info]\n[Events]"),
    }).format,
    "ssa",
  );
  assert.equal(
    parseTimedText({
      source_name: "comments.xml",
      format: null,
      bytes: encode('<i><d p="0,1,25,0,0,0,u,1">hello</d></i>'),
    }).format,
    "bilibili_xml",
  );
  assert.equal(
    parseTimedText({
      source_name: "comments.json",
      format: null,
      bytes: encode("[]"),
    }).format,
    "dplayer_json",
  );
});
