import quickJsVariant from "@jitl/quickjs-singlefile-cjs-release-sync";
import {
  type DisposableResult,
  newQuickJSWASMModuleFromVariant,
  newVariant,
  type QuickJSContext,
  type QuickJSHandle,
  type QuickJSRuntime,
  type QuickJSWASMModule,
} from "quickjs-emscripten-core";
import type {
  HtmlEvent,
  HtmlFrame,
  HtmlNode,
  HtmlOutput,
} from "./html-protocol.js";

declare const __YICHEN_GUEST_SOURCE__: string;

const HTML_BYTES = 128 * 1024;
const FRAME_BYTES = 256 * 1024;
const GUEST_BYTES = 512 * 1024;
const SCRIPT_PACKET_CHARS = HTML_BYTES * 6 + 64;
const START_MS = 300;
const TURN_MS = 50;
const FRAME_MS = 34;
const HEARTBEAT_MS = 750;
const MAX_JOBS = 64;
const MAX_SCRIPTS = 32;
const MAX_EVENTS = 64;
const MAX_NODES = 4_096;
const MAX_DEPTH = 64;
const MAX_CANVAS_COMMANDS = 8_192;
const utf8 = new TextEncoder();

type FailureCode =
  | "invalid-input"
  | "engine-unavailable"
  | "runtime-error"
  | "execution-limit"
  | "frame-limit";

class WorkerFailure extends Error {
  constructor(readonly code: FailureCode) {
    super(code);
  }
}

const bridgeMethods = [
  "start",
  "nextScript",
  "finish",
  "event",
  "tick",
  "snapshot",
] as const;
type BridgeMethod = (typeof bridgeMethods)[number];

// Capture only guest functions and drop their global name before any inline script runs.
// Clamp returns inside WASM before copying strings out through the FFI.
const bridgeSource = `
  (() => {
    "use strict";
    const api = globalThis.__yichenHtmlVm;
    if (!delete globalThis.__yichenHtmlVm) throw new Error();
    const apply = Reflect.apply;
    const wrap = (fn, limit) => {
      if (typeof fn !== "function") throw new Error();
      return (json) => {
        const result = apply(fn, api, [json]);
        if (typeof result !== "string") return "?";
        return result.length <= limit ? result : "!";
      };
    };
    return {
      start: wrap(api.start, 0),
      nextScript: wrap(api.nextScript, ${SCRIPT_PACKET_CHARS}),
      finish: wrap(api.finish, 0),
      event: wrap(api.event, 0),
      tick: wrap(api.tick, 0),
      snapshot: wrap(api.snapshot, ${FRAME_BYTES})
    };
  })()
`;

async function loadEngine(): Promise<QuickJSWASMModule> {
  // The pinned CJS build is default-wrapped in Node, but some bundlers unwrap it.
  const imported = quickJsVariant as typeof quickJsVariant & {
    default?: typeof quickJsVariant;
  };
  return newQuickJSWASMModuleFromVariant(
    newVariant(imported.default ?? imported, {
      wasmMemory: new WebAssembly.Memory({ initial: 256, maximum: 512 }),
    }),
  );
}

class HtmlMachine {
  readonly #runtime: QuickJSRuntime;
  readonly #context: QuickJSContext;
  readonly #commands = new Map<BridgeMethod, QuickJSHandle>();
  #deadline = Infinity;
  #jobsLeft = 0;

  constructor(module: QuickJSWASMModule, guestSource: string) {
    // No host functions, module loader, host references, or host objects are installed.
    this.#runtime = module.newRuntime({
      memoryLimitBytes: 16 * 1024 * 1024,
      maxStackSizeBytes: 256 * 1024,
      interruptHandler: () => performance.now() >= this.#deadline,
    });
    try {
      this.#context = this.#runtime.newContext();
    } catch (error) {
      this.#runtime.dispose();
      throw error;
    }
    try {
      this.#turn(START_MS, () => {
        this.#evaluate(
          '"use strict"; delete globalThis.SharedArrayBuffer; delete globalThis.Atomics;',
          "html-vm-builtins.js",
        );
        this.#evaluate(guestSource, "html-vm-guest.js");
        this.#read(
          this.#context.evalCode(bridgeSource, "html-vm-bridge.js", {
            type: "global",
          }),
          (api) => {
            for (const name of bridgeMethods) {
              this.#commands.set(name, this.#context.getProp(api, name));
            }
          },
        );
      });
    } catch (error) {
      this.dispose();
      throw error;
    }
  }

  start(html: string): string {
    return this.#turn(START_MS, () => {
      this.#invoke("start", JSON.stringify({ html }));
      this.#runJobs();
      let scriptBytesLeft = HTML_BYTES;
      for (let index = 0; ; index += 1) {
        const packet = this.#invoke("nextScript");
        if (packet === "") break;
        if (index >= MAX_SCRIPTS) throw new WorkerFailure("execution-limit");
        const script: unknown = JSON.parse(packet);
        if (
          !record(script) ||
          typeof script.source !== "string" ||
          typeof script.module !== "boolean"
        ) {
          throw new WorkerFailure("runtime-error");
        }
        scriptBytesLeft -= utf8.encode(script.source).length;
        if (scriptBytesLeft < 0) throw new WorkerFailure("execution-limit");
        this.#evaluate(script.source, `inline-${index + 1}.js`, script.module);
        this.#runJobs();
      }
      this.#invoke("finish");
      this.#runJobs();
      return this.#snapshot();
    });
  }

  step(events: readonly HtmlEvent[]): string {
    return this.#turn(TURN_MS, () => {
      for (const event of events) {
        this.#invoke("event", JSON.stringify(event));
        this.#runJobs();
      }
      this.#invoke("tick", JSON.stringify({ now: Date.now() }));
      this.#runJobs();
      return this.#snapshot();
    });
  }

  dispose(): void {
    for (const handle of this.#commands.values()) handle.dispose();
    this.#commands.clear();
    try {
      this.#context.dispose();
    } finally {
      this.#runtime.dispose();
    }
  }

  #turn<T>(budgetMs: number, run: () => T): T {
    this.#deadline = performance.now() + budgetMs;
    this.#jobsLeft = MAX_JOBS;
    try {
      const value = run();
      this.#checkDeadline();
      return value;
    } finally {
      this.#deadline = Infinity;
    }
  }

  #checkDeadline(): void {
    if (performance.now() >= this.#deadline)
      throw new WorkerFailure("execution-limit");
  }

  #evaluate(source: string, filename: string, isModule = false): void {
    this.#checkDeadline();
    this.#read(
      this.#context.evalCode(source, filename, {
        type: isModule ? "module" : "global",
      }),
      () => undefined,
    );
  }

  #invoke(name: BridgeMethod, input?: string): string {
    this.#checkDeadline();
    const method = this.#commands.get(name);
    if (method === undefined) throw new WorkerFailure("runtime-error");
    const arg =
      input === undefined
        ? this.#context.undefined
        : this.#context.newString(input);
    try {
      const value = this.#read(
        this.#context.callFunction(method, this.#context.undefined, arg),
        (handle) => {
          if (this.#context.typeof(handle) !== "string")
            throw new WorkerFailure("runtime-error");
          return this.#context.getString(handle);
        },
      );
      if (value === "?") throw new WorkerFailure("runtime-error");
      if (value === "!")
        throw new WorkerFailure(
          name === "snapshot" ? "frame-limit" : "execution-limit",
        );
      return value;
    } finally {
      if (input !== undefined) arg.dispose();
    }
  }

  #read<T>(
    result: DisposableResult<QuickJSHandle, QuickJSHandle>,
    read: (value: QuickJSHandle) => T,
  ): T {
    try {
      this.#checkDeadline();
      if ("error" in result) throw new WorkerFailure("runtime-error");
      return read(result.value);
    } finally {
      // Never unwrap/dump guest exceptions: inspecting a thrown object can run guest code again.
      result.dispose();
    }
  }

  #runJobs(): void {
    this.#checkDeadline();
    if (!this.#runtime.hasPendingJob()) return;
    if (this.#jobsLeft === 0) throw new WorkerFailure("execution-limit");
    const result = this.#runtime.executePendingJobs(this.#jobsLeft);
    try {
      this.#checkDeadline();
      if ("error" in result) throw new WorkerFailure("runtime-error");
      this.#jobsLeft -= result.value;
      if (this.#runtime.hasPendingJob())
        throw new WorkerFailure("execution-limit");
    } finally {
      result.dispose();
    }
  }

  #snapshot(): string {
    const value = this.#invoke("snapshot");
    this.#runJobs();
    return value;
  }
}

function record(value: unknown): value is Record<string, unknown> {
  return value !== null && typeof value === "object" && !Array.isArray(value);
}

function boundedText(value: unknown, bytes: number): value is string {
  return (
    typeof value === "string" &&
    value.length <= bytes &&
    utf8.encode(value).length <= bytes
  );
}

function htmlEvent(input: unknown): HtmlEvent | null {
  if (
    !record(input) ||
    typeof input.id !== "number" ||
    !Number.isSafeInteger(input.id) ||
    input.id < 1 ||
    typeof input.type !== "string" ||
    !/^[a-z][a-z0-9]{0,31}$/u.test(input.type)
  )
    return null;
  const event: HtmlEvent = { id: input.id, type: input.type };
  if (input.value !== undefined) {
    if (!boundedText(input.value, 16 * 1024)) return null;
    event.value = input.value;
  }
  if (input.checked !== undefined) {
    if (typeof input.checked !== "boolean") return null;
    event.checked = input.checked;
  }
  if (input.key !== undefined) {
    if (!boundedText(input.key, 128)) return null;
    event.key = input.key;
  }
  for (const key of ["x", "y", "buttons"] as const) {
    const value = input[key];
    if (value === undefined) continue;
    if (
      typeof value !== "number" ||
      !Number.isFinite(value) ||
      Math.abs(value) > 1_000_000
    )
      return null;
    event[key] = value;
  }
  return event;
}

function parseFrame(source: string): HtmlFrame {
  if (!boundedText(source, FRAME_BYTES)) throw new WorkerFailure("frame-limit");
  const parsed: unknown = JSON.parse(source);
  const ids = new Set<number>();
  let nodesLeft = MAX_NODES;
  let commandsLeft = MAX_CANVAS_COMMANDS;
  function validNode(value: unknown, depth: number): value is HtmlNode {
    nodesLeft -= 1;
    if (nodesLeft < 0 || depth > MAX_DEPTH) return false;
    if (typeof value === "string") return true;
    if (
      !record(value) ||
      typeof value.id !== "number" ||
      !Number.isSafeInteger(value.id) ||
      value.id < 1 ||
      ids.has(value.id) ||
      typeof value.tag !== "string" ||
      !/^[a-z][a-z0-9-]{0,63}$/u.test(value.tag) ||
      !record(value.attrs) ||
      !Array.isArray(value.children) ||
      value.children.length > nodesLeft ||
      Object.keys(value).some(
        (key) =>
          ![
            "id",
            "tag",
            "attrs",
            "children",
            "value",
            "checked",
            "canvas",
          ].includes(key),
      ) ||
      (value.value !== undefined && typeof value.value !== "string") ||
      (value.checked !== undefined && typeof value.checked !== "boolean")
    )
      return false;
    ids.add(value.id);
    const attrs = Object.entries(value.attrs);
    if (
      attrs.length > 64 ||
      attrs.some(
        ([key, attr]) => key === "__proto__" || typeof attr !== "string",
      )
    )
      return false;
    if (value.canvas !== undefined) {
      if (
        value.tag !== "canvas" ||
        !Array.isArray(value.canvas) ||
        value.canvas.length > commandsLeft
      )
        return false;
      commandsLeft -= value.canvas.length;
      for (const command of value.canvas) {
        if (
          !Array.isArray(command) ||
          command.length === 0 ||
          command.length > 128 ||
          typeof command[0] !== "string" ||
          !command.every(
            (arg: unknown) =>
              typeof arg === "string" ||
              typeof arg === "boolean" ||
              (typeof arg === "number" && Number.isFinite(arg)),
          )
        )
          return false;
      }
    }
    return value.children.every((child: unknown) =>
      validNode(child, depth + 1),
    );
  }
  if (
    !record(parsed) ||
    Object.keys(parsed).length !== 2 ||
    !record(parsed.root) ||
    parsed.root.tag !== "body" ||
    !Array.isArray(parsed.styles) ||
    parsed.styles.length > 64 ||
    !parsed.styles.every((style: unknown) => typeof style === "string") ||
    !validNode(parsed.root, 0)
  )
    throw new WorkerFailure("runtime-error");
  return { root: parsed.root, styles: parsed.styles };
}

type WorkerScope = {
  onmessage: ((event: MessageEvent<unknown>) => void) | null;
  postMessage(output: HtmlOutput): void;
  close(): void;
};

export function attachHtmlVmWorker(
  scope: WorkerScope,
  guestSource: string,
): void {
  let phase: "waiting" | "starting" | "running" | "closed" = "waiting";
  let vm: HtmlMachine | null = null;
  let timer: ReturnType<typeof setTimeout> | undefined;
  let lastFrame = "";
  let lastFrameAt = -Infinity;
  let lastHeartbeatAt = performance.now();
  const events: HtmlEvent[] = [];

  function close(): void {
    if (phase === "closed") return;
    phase = "closed";
    scope.onmessage = null;
    clearTimeout(timer);
    events.length = 0;
    lastFrame = "";
    try {
      vm?.dispose();
    } catch {
      // A trapped WASM instance may not be disposable. Closing its worker still drops it.
    } finally {
      vm = null;
      scope.close();
    }
  }

  function fail(error: unknown, fallback: FailureCode = "runtime-error"): void {
    if (phase === "closed") return;
    try {
      scope.postMessage({
        type: "error",
        code: error instanceof WorkerFailure ? error.code : fallback,
      });
    } finally {
      close();
    }
  }

  function emitFrame(source: string): void {
    const now = performance.now();
    if (source === lastFrame || source === "" || now - lastFrameAt < 1_000 / 30)
      return;
    const frame = parseFrame(source);
    lastFrame = source;
    lastFrameAt = now;
    scope.postMessage({ type: "frame", frame });
  }

  function step(): void {
    if (phase !== "running" || vm === null) return;
    try {
      emitFrame(vm.step(events.splice(0)));
      const now = performance.now();
      if (now - lastHeartbeatAt >= HEARTBEAT_MS) {
        scope.postMessage({ type: "heartbeat" });
        lastHeartbeatAt = now;
      }
      timer = setTimeout(step, FRAME_MS);
    } catch (error) {
      fail(error);
    }
  }

  async function start(html: string): Promise<void> {
    try {
      if (guestSource === "" || !boundedText(guestSource, GUEST_BYTES)) {
        throw new WorkerFailure("engine-unavailable");
      }
      const module = await loadEngine();
      if (phase === "closed") return;
      try {
        vm = new HtmlMachine(module, guestSource);
      } catch {
        throw new WorkerFailure("engine-unavailable");
      }
      const first = vm.start(html);
      if (first === "") throw new WorkerFailure("runtime-error");
      emitFrame(first);
      phase = "running";
      timer = setTimeout(step, FRAME_MS);
    } catch (error) {
      fail(error, vm === null ? "engine-unavailable" : "runtime-error");
    }
  }

  scope.onmessage = ({ data }) => {
    if (phase === "closed") return;
    if (!record(data)) {
      fail(null, "invalid-input");
    } else if (data.type === "stop") {
      close();
    } else if (
      data.type === "start" &&
      phase === "waiting" &&
      boundedText(data.html, HTML_BYTES)
    ) {
      phase = "starting";
      void start(data.html);
    } else if (data.type === "event") {
      const incoming = htmlEvent(data.event);
      if (incoming === null) {
        fail(null, "invalid-input");
      } else if (phase === "running") {
        const previous = events[events.length - 1];
        if (
          (incoming.type === "pointermove" || incoming.type === "mousemove") &&
          previous?.type === incoming.type &&
          previous.id === incoming.id &&
          previous.buttons === incoming.buttons
        ) {
          events[events.length - 1] = incoming;
        } else if (events.length < MAX_EVENTS) {
          events.push(incoming);
        } else {
          fail(null, "execution-limit");
        }
      }
    } else {
      fail(null, "invalid-input");
    }
  };
}

if (
  typeof self !== "undefined" &&
  typeof document === "undefined" &&
  "close" in self
) {
  attachHtmlVmWorker(
    self as unknown as WorkerScope,
    typeof __YICHEN_GUEST_SOURCE__ === "string" ? __YICHEN_GUEST_SOURCE__ : "",
  );
}
