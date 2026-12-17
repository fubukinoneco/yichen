import { Play, Square } from "lucide-react";
import { useCallback, useEffect, useRef, useState } from "react";
import type { ExpressionEntry } from "./entry.js";
import type { HtmlEvent, HtmlFrame, HtmlInput, HtmlOutput } from "./html-protocol.js";
import { HtmlSurface } from "./html-surface.js";

const example = {
  type: "html", title: "计数器", preview: "点击增加一次。",
  html: "<button id='count'>0</button><script>const b=document.getElementById('count');b.addEventListener('click',()=>b.textContent=String(Number(b.textContent)+1))</script>",
};

export const htmlEntry: ExpressionEntry = {
  type: "html", example,
  parse(input) {
    const { html, preview } = input;
    if (typeof html !== "string" || !html.trim() || typeof preview !== "string" || !preview.trim() ||
      preview.length > 480 || Object.keys(input).some(key => !["version", "type", "title", "preview", "html"].includes(key))) return null;
    return { summary: preview, render: context => context?.allowRun
      ? <LocalHtmlApplication key={html} html={html} preview={preview} /> : <p>{preview}</p> };
  },
};

const active = new Set<Worker>();
const maxWorkers = 2;

function LocalHtmlApplication({ html, preview }: { html: string; preview: string }) {
  const owner = useRef<Worker | null>(null);
  const alive = useRef(0);
  const [frame, setFrame] = useState<HtmlFrame | null>(null);
  const [running, setRunning] = useState(false);
  const [problem, setProblem] = useState("");
  const root = useRef<HTMLDivElement>(null);
  const release = useCallback(() => {
    const worker = owner.current;
    if (worker) {
      owner.current = null;
      active.delete(worker);
      worker.terminate();
    }
  }, []);
  const stop = useCallback((message: string) => {
    release();
    setRunning(false);
    setFrame(null);
    setProblem(message);
  }, [release]);
  const invalid = useCallback(() => stop("页面无法显示，已停止运行。"), [stop]);
  const send = useCallback((event: HtmlEvent) => {
    owner.current?.postMessage({ type: "event", event } satisfies HtmlInput);
  }, []);
  useEffect(() => release, [release]);
  useEffect(() => {
    if (!running) return;
    const check = () => {
      if (document.hidden || !root.current?.getClientRects().length) stop("");
      else if (performance.now() - alive.current > 6000) stop("程序没有响应，已停止运行。");
    };
    const timer = window.setInterval(check, 1000);
    document.addEventListener("visibilitychange", check);
    return () => {
      window.clearInterval(timer);
      document.removeEventListener("visibilitychange", check);
    };
  }, [running, stop]);
  function start() {
    if (owner.current) return;
    if (active.size >= maxWorkers) return setProblem("请先停止一个运行中的程序。");
    try {
      const worker = new Worker(new URL("./assets/html-vm-worker.js", document.baseURI), { type: "module" });
      owner.current = worker;
      active.add(worker);
      setProblem("");
      alive.current = performance.now();
      setRunning(true);
      worker.onmessage = ({ data }: MessageEvent<HtmlOutput>) => {
        if (owner.current !== worker) return;
        alive.current = performance.now();
        if (data?.type === "heartbeat") return;
        if (data?.type === "frame" && data.frame?.root) return setFrame(data.frame);
        if (data?.type !== "error") return invalid();
        stop(data.code === "execution-limit" || data.code === "frame-limit" ? "程序超出运行限制，已停止。"
          : data.code === "engine-unavailable" ? "当前环境无法启动隔离引擎。" : "程序运行出错，已停止。");
      };
      worker.onerror = worker.onmessageerror = () => {
        if (owner.current === worker) stop("隔离引擎不可用，已停止运行。");
      };
      worker.postMessage({ type: "start", html } satisfies HtmlInput);
    } catch { stop("当前环境无法启动隔离引擎。"); }
  }
  return <div ref={root} className="yc-html">
    <div className="yc-html__controls">
      <span>{preview}</span>
      <button type="button" onClick={() => running ? stop("") : start()}>
        {running ? <Square size={14} /> : <Play size={14} />}{running ? "停止" : "隔离运行"}
      </button>
    </div>
    {problem && <p role="status">{problem}</p>}
    {running && (frame ? <HtmlSurface frame={frame} onEvent={send} onError={invalid} />
      : <p role="status">正在启动隔离引擎…</p>)}
  </div>;
}
