import assert from "node:assert/strict";
import { createServer } from "node:http";
import { mkdir, mkdtemp, readFile, writeFile } from "node:fs/promises";
import { resolve } from "node:path";
import test from "node:test";
import { chromium } from "../../test_programs/office_lightweight_20261026/node_modules/playwright/index.mjs";
import { buildPrivateToolWorkers } from "./build-private-tool-workers.mjs";
import { repositoryRoot } from "./generate-component-renderers.mjs";

const policy =
  "default-src 'none'; script-src 'none'; connect-src 'none'; worker-src 'none'; child-src 'none'; object-src 'none'; base-uri 'none'";
const resources = [
  {
    resource_ref: "review.package",
    kind: "readonly_input",
    representation: "readonly_input",
    operations: ["describe", "list", "read_text_page"],
    max_list_items: 100,
    max_text_page_bytes: 8192,
    max_result_bytes: 65536,
  },
  {
    resource_ref: "review.handbook",
    kind: "readonly_input",
    representation: "readonly_input",
    operations: ["read_text_page"],
    max_list_items: 100,
    max_text_page_bytes: 8192,
    max_result_bytes: 65536,
  },
];

test("fixed Module readonly template runs real isolated Workers, bounded page IO and the unchanged Component context", {
  timeout: 30000,
}, async () => {
  const base = resolve(
    repositoryRoot,
    ".validation/module-readonly-workers-20261028-a01",
  );
  await mkdir(base, { recursive: true });
  const root = await mkdtemp(resolve(base, "browser-"));
  const systemRoot = resolve(root, "components"),
    output = resolve(root, "dist");
  await mkdir(systemRoot);
  const built = await buildPrivateToolWorkers({
    output,
    systemRoot,
    moduleRoot: resolve(repositoryRoot, "tool_packages/modules"),
  });
  const asset = built.moduleReadonlyCatalog.modules.find(
    (item) => item.module_id === "yichen.modstore",
  );
  const templateRoot = resolve(
    repositoryRoot,
    "apps/yichen-desktop-ui/src/platform",
  );
  const prefix = await readFile(
    resolve(
      templateRoot,
      "private-tool-module-readonly-bootstrap-prefix.js.txt",
    ),
    "utf8",
  );
  const suffix = await readFile(
    resolve(
      templateRoot,
      "private-tool-module-readonly-bootstrap-suffix.js.txt",
    ),
    "utf8",
  );
  const probe =
    prefix +
    `module.exports.probe = async function (context) {
    const ambient = Object.fromEntries(['fetch','XMLHttpRequest','WebSocket','Worker','SharedWorker','importScripts','indexedDB','caches','navigator','location','postMessage','addEventListener','MessageChannel','BroadcastChannel'].map(name => [name, typeof globalThis[name]]));
    let evaluated = false; try { Function('return 1')(); evaluated = true; } catch {}
    const reads = await Promise.allSettled(Array.from({length: 9}, () => context.describeInput('review.package')));
    const invalid = await Promise.allSettled([
      context.listInput('review.package', {offset:0,limit:101}),
      context.readInputTextPage('review.package', {entry_ref:'member.ts',offset:0,limit:8193}),
      context.readInputTextPage('review.package', {entry_ref:'member.ts',offset:0,limit:1,path:'forged'}),
    ]);
    return {status:'succeeded',disposition:'read',retryable:false,retry_after_unix_ms:null,error:null,
      result:{ambient,evaluated,keys:Object.keys(context).sort(),frozen:Object.isFrozen(context)&&Object.isFrozen(context.identity),
        reads:reads.map(value=>value.status==='fulfilled'?'fulfilled':value.reason.code),invalid:invalid.map(value=>value.status==='fulfilled'?'escaped':value.reason.code)}};
  };` +
    suffix;
  const legacyPrefix = await readFile(
    resolve(templateRoot, "private-tool-worker-bootstrap-prefix.js.txt"),
    "utf8",
  );
  const legacySuffix = await readFile(
    resolve(templateRoot, "private-tool-worker-bootstrap-suffix.js.txt"),
    "utf8",
  );
  const legacy =
    legacyPrefix +
    "module.exports.legacy = context => ({status:'succeeded',disposition:'read',retryable:false,retry_after_unix_ms:null,error:null,result:Object.keys(context).sort()});" +
    legacySuffix;
  const requests = [],
    logs = [],
    results = [];
  const scripts = new Map([
    [
      `/${asset.worker_path}`,
      await readFile(resolve(output, asset.worker_path)),
    ],
    ["/probe.js", Buffer.from(probe)],
    ["/legacy.js", Buffer.from(legacy)],
  ]);
  const server = createServer((request, response) => {
    const path = new URL(request.url, "http://127.0.0.1").pathname;
    requests.push(path);
    if (scripts.has(path)) {
      response.writeHead(200, {
        "Content-Type": "text/javascript",
        "Content-Security-Policy": policy,
        "X-Content-Type-Options": "nosniff",
      });
      response.end(scripts.get(path));
    } else {
      response.writeHead(200, {
        "Content-Type": "text/html",
        "Content-Security-Policy":
          "default-src 'self'; script-src 'self'; worker-src 'self'; connect-src 'none'",
      });
      response.end(
        "<!doctype html><title>Module readonly Worker contract</title>",
      );
    }
  });
  await new Promise((resolve) => server.listen(0, "127.0.0.1", resolve));
  let browser;
  try {
    browser = await chromium.launch({ channel: "chrome", headless: true });
    const page = await browser.newPage();
    page.on("console", (message) => logs.push(message.text()));
    await page.goto(`http://127.0.0.1:${server.address().port}/`);
    const run = async (
      exportName,
      arguments_,
      replies,
      path = `/${asset.worker_path}`,
      declared = resources,
    ) => {
      const value = await page.evaluate(
        (spec) =>
          new Promise((resolve, reject) => {
            const worker = new Worker(spec.path, { type: "classic" });
            const requests = [];
            const timer = setTimeout(() => {
              worker.terminate();
              reject(new Error("module_readonly_worker.timeout"));
            }, 5000);
            worker.onerror = (event) => {
              event.preventDefault();
              clearTimeout(timer);
              worker.terminate();
              reject(new Error(event.message));
            };
            worker.onmessage = (event) => {
              const message = event.data;
              if (message.type === "ready")
                worker.postMessage({
                  protocol_version: 1,
                  type: "invoke",
                  invocation_id: "request.original",
                  export_name: spec.exportName,
                  operation: "execute",
                  arguments: spec.arguments_,
                  resources: spec.declared,
                  identity: {
                    package_id: "yichen.modstore.review",
                    package_version: 1,
                    package_digest: "a".repeat(64),
                    handler_ref: "fixture",
                    host_operation: "fixture",
                    execution_id: "child",
                    generation: 1,
                    step_id: "step",
                    attempt_ref: "attempt",
                    idempotency_key: "original",
                    controller_request_sha256: "b".repeat(64),
                    request_sha256: "c".repeat(64),
                    root_execution_id: "root",
                    public_execution_ref: "public",
                  },
                });
              else if (message.type === "resource") {
                requests.push(message.request);
                const reply = spec.replies[requests.length - 1] ?? {
                  frozen: true,
                };
                worker.postMessage({
                  protocol_version: 1,
                  type: "resource_result",
                  invocation_id: "wrong.request",
                  sequence: message.sequence,
                  ok: true,
                  value: { forged: true },
                });
                worker.postMessage({
                  protocol_version: 1,
                  type: "resource_result",
                  invocation_id: "request.original",
                  sequence: message.sequence,
                  ok: true,
                  value: reply,
                });
              } else if (message.type === "outcome") {
                clearTimeout(timer);
                worker.terminate();
                resolve({ outcome: message.outcome, requests });
              } else if (message.type === "fault") {
                clearTimeout(timer);
                worker.terminate();
                reject(new Error(message.error_code));
              }
            };
          }),
        { path, exportName, arguments_, replies, declared },
      );
      results.push({ exportName, ...value });
      return value;
    };
    const describe = await run("describeReviewSubject", {}, [
      { original: "frozen.package" },
    ]);
    assert.deepEqual(describe.outcome.result, { original: "frozen.package" });
    assert.deepEqual(describe.requests, [
      {
        resource_ref: "review.package",
        readonly_input: { operation: "describe" },
      },
    ]);
    const list = {
      items: [{ entry_ref: "frontend/index.ts" }],
      offset: 0,
      next_offset: 1,
      total_items: 1,
      complete: true,
    };
    assert.deepEqual(
      (await run("listReviewMembers", { offset: 0, limit: 100 }, [list]))
        .outcome.result,
      list,
    );
    const text = "汉".repeat(2730) + "ab";
    const member = await run(
      "readReviewMemberPage",
      { path: "frontend/index.ts", offset: 0, limit: 8192 },
      [
        {
          text,
          offset: 0,
          next_offset: 8192,
          total_bytes: 8192,
          complete: true,
        },
      ],
    );
    assert.equal(Buffer.byteLength(member.outcome.result.text), 8192);
    assert.equal(
      member.requests[0].readonly_input.entry_ref,
      "frontend/index.ts",
    );
    const handbook = await run(
      "readReviewHandbookPage",
      { offset: 0, limit: 8192 },
      [
        {
          text: "handbook",
          offset: 0,
          next_offset: 8,
          total_bytes: 8,
          complete: true,
        },
      ],
    );
    assert.deepEqual(handbook.requests, [
      {
        resource_ref: "review.handbook",
        readonly_input: {
          operation: "read_text_page",
          entry_ref: "handbooks/component_install.md",
          offset: 0,
          limit: 8192,
        },
      },
    ]);
    for (const arguments_ of [
      { offset: 0, limit: 8193 },
      { offset: 0, limit: 1, resource_ref: "foreign" },
    ]) {
      const invalid = await run("readReviewHandbookPage", arguments_, []);
      assert.equal(invalid.outcome.disposition, "validation_failed");
      assert.equal(invalid.requests.length, 0);
    }
    const probeResult = await run("probe", {}, [], "/probe.js");
    assert.equal(probeResult.requests.length, 8);
    assert.deepEqual(probeResult.outcome.result.reads, [
      ...Array(8).fill("fulfilled"),
      "private_tool_worker.port_busy",
    ]);
    assert.ok(
      probeResult.outcome.result.invalid.every(
        (value) => value === "private_tool_worker.invalid_readonly_input",
      ),
    );
    assert.ok(
      Object.values(probeResult.outcome.result.ambient).every(
        (value) => value === "undefined",
      ),
    );
    assert.equal(probeResult.outcome.result.evaluated, false);
    assert.equal(probeResult.outcome.result.frozen, true);
    assert.deepEqual(probeResult.outcome.result.keys, [
      "arguments",
      "describeInput",
      "identity",
      "listInput",
      "operation",
      "readInputTextPage",
      "resources",
    ]);
    const old = await run("legacy", {}, [], "/legacy.js", []);
    assert.deepEqual(old.outcome.result, [
      "arguments",
      "atomicReplace",
      "identity",
      "list",
      "loadDocument",
      "operation",
      "read",
      "resources",
      "saveDocument",
    ]);
    assert.ok(
      requests.every((path) =>
        [
          "/",
          "/favicon.ico",
          "/probe.js",
          "/legacy.js",
          `/${asset.worker_path}`,
        ].includes(path),
      ),
    );
    await writeFile(
      resolve(root, "result.json"),
      JSON.stringify(
        {
          status: "passed",
          browser: browser.version(),
          policy,
          requests,
          logs,
          results,
        },
        null,
        2,
      ),
    );
  } catch (error) {
    await writeFile(
      resolve(root, "result.json"),
      JSON.stringify(
        { status: "failed", error: String(error), requests, logs, results },
        null,
        2,
      ),
    );
    throw error;
  } finally {
    await browser?.close();
    server.closeAllConnections();
    await new Promise((resolve) => server.close(resolve));
  }
});
