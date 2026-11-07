import assert from "node:assert/strict";
import { createServer } from "node:http";
import { createServer as createTcpServer } from "node:net";
import test from "node:test";
import { jsonRequest } from "./internal-release-owner-readback.mjs";

test("declared SoVITS terminal code survives flat and typed error envelopes without retaining messages", async (t) => {
  const secret = "not-retained-message-or-credential";
  for (const envelope of [
    { error: "SOVITS-RUNTIME-INCOMPLETE" },
    { error: { code: "SOVITS-RUNTIME-INCOMPLETE", message: secret } },
    { error_code: "SOVITS-RUNTIME-INCOMPLETE" },
    { code: "SOVITS-RUNTIME-INCOMPLETE" },
  ]) {
    const journal = [];
    let calls = 0;
    t.mock.method(globalThis, "fetch", async () => {
      calls++;
      return new Response(JSON.stringify({ ...envelope, message: secret, api_key: secret, retryable: true }), { status: 409 });
    });
    const expected = { method: "POST", path: "/api/test/speech/synthesize", outcome: "rejected", phase: "response_validate", http_status: 409,
      code: "SOVITS-RUNTIME-INCOMPLETE", error_name: "Error" };
    await assert.rejects(jsonRequest("http://127.0.0.1:1/api/test/speech/synthesize?private=query", {
      method: "POST", headers: { Authorization: secret }, body: { private: secret }, journal }), (error) => {
      assert.equal(error.message, "owner_readback.request_rejected");
      assert.ok(Number.isSafeInteger(error.httpObservation.elapsed_ms) && error.httpObservation.elapsed_ms >= 0);
      const { elapsed_ms, ...observed } = error.httpObservation;
      assert.deepEqual(observed, expected); return true;
    });
    const { elapsed_ms, ...observed } = journal[0];
    assert.deepEqual(observed, expected); assert.equal(calls, 1);
    assert(!JSON.stringify(journal).includes(secret)); assert(!JSON.stringify(journal).includes("retryable"));
    t.mock.restoreAll();
  }
});

test("unknown uppercase free text and unsafe values are never recorded as provider error codes", async (t) => {
  for (const error of ["SOVITS-UNREVIEWED-CODE", "UNRELATED-SECRET-TOKEN", "SOVITS-RUNTIME-INCOMPLETE: secret/path",
    "SOVITS-RUNTIME-INCOMPLETE\nprivate", "A".repeat(512), { code: { secret: "not-retained" } }, 409]) {
    const journal = [];
    t.mock.method(globalThis, "fetch", async () => new Response(JSON.stringify({ error, message: "not-retained" }), { status: 409 }));
    await assert.rejects(jsonRequest("http://127.0.0.1:1/api/test/speech/synthesize", { journal }));
    const { elapsed_ms, ...observed } = journal[0];
    assert.deepEqual(observed, { method: "GET", path: "/api/test/speech/synthesize", outcome: "rejected", phase: "response_validate",
      http_status: 409, error_name: "Error" });
    t.mock.restoreAll();
  }
});

test("legacy lowercase code contracts retain priority and never fall back to arbitrary message text", async (t) => {
  for (const [body, expected] of [
    [{ error: { code: "speech.inference_timed_out" }, error_code: "SOVITS-INFERENCE" }, "speech.inference_timed_out"],
    [{ error: "speech.inference_failed" }, "speech.inference_failed"],
    [{ message: "SOVITS-RUNTIME-INCOMPLETE" }, undefined],
  ]) {
    const journal = [];
    t.mock.method(globalThis, "fetch", async () => new Response(JSON.stringify(body), { status: 409 }));
    await assert.rejects(jsonRequest("http://127.0.0.1:1/failure", { journal }));
    assert.equal(journal[0].code, expected);
    t.mock.restoreAll();
  }
});

test("transport diagnostics whitelist exception fields and never replay a write", async (t) => {
  for (const sample of [
    { error: Object.assign(new TypeError("not-retained-fetch-message"), { cause: { code: "ECONNRESET", message: "not-retained-cause" } }),
      expected: { error_name: "TypeError", cause_code: "ECONNRESET" } },
    { error: new DOMException("not-retained-timeout-detail", "TimeoutError"), expected: { error_name: "TimeoutError" } },
    { error: Object.assign(new Error("not-retained-message"), { name: "not-retained-name", code: "not-retained-code",
      cause: { code: "not-retained-cause" } }), expected: {} },
  ]) {
    let calls = 0;
    t.mock.method(globalThis, "fetch", async () => { calls++; throw sample.error; });
    const journal = [];
    await assert.rejects(jsonRequest("http://127.0.0.1:1/api/llm/sovits/imports/chunk?not-retained=query", {
      method: "POST", headers: { Authorization: "not-retained-header" }, body: { private: "not-retained-body" }, journal,
    }), error => {
      assert.equal(error.message, "owner_readback.transport_unknown_no_replay");
      assert.deepEqual(error.httpObservation, journal[0]); return true;
    });
    const { elapsed_ms, ...observed } = journal[0];
    assert.ok(Number.isSafeInteger(elapsed_ms) && elapsed_ms >= 0);
    assert.deepEqual(observed, { method: "POST", path: "/api/llm/sovits/imports/chunk", outcome: "unknown", phase: "fetch", ...sample.expected });
    assert.equal(calls, 1); assert.ok(!JSON.stringify(journal).includes("not-retained"));
    t.mock.restoreAll();
  }
});

test("request serialization is identified before fetch without retaining the rejected body", async (t) => {
  let calls = 0;
  t.mock.method(globalThis, "fetch", async () => { calls++; throw new Error("must not dispatch"); });
  const body = { private: "not-retained" }; body.circular = body;
  const journal = [];
  await assert.rejects(jsonRequest("http://127.0.0.1:1/api/llm/sovits/imports/chunk", { method: "POST", body, journal }),
    /owner_readback.transport_unknown_no_replay/);
  assert.equal(calls, 0); assert.equal(journal[0].phase, "request_prepare");
  assert.equal(journal[0].error_name, "TypeError"); assert.ok(!JSON.stringify(journal).includes("not-retained"));
});

async function listen(t, server) {
  const sockets = new Set();
  server.on("connection", socket => { sockets.add(socket); socket.on("close", () => sockets.delete(socket)); });
  await new Promise((resolve, reject) => { server.once("error", reject); server.listen(0, "127.0.0.1", resolve); });
  t.after(async () => {
    for (const socket of sockets) socket.destroy();
    await new Promise(resolve => server.close(resolve));
  });
  return `http://127.0.0.1:${server.address().port}/api/llm/sovits/imports/chunk`;
}

test("a real complete server 500 is a known rejection, not transport unknown", { timeout: 15000 }, async t => {
  let requests = 0;
  const url = await listen(t, createServer((request, response) => {
    requests++; request.resume();
    response.writeHead(500, { "Content-Type": "application/json" });
    response.end(JSON.stringify({ error: "internal_error", message: "not-retained-OSError-detail" }));
  }));
  const journal = [];
  await assert.rejects(jsonRequest(url, { method: "POST", body: { content_base64: "eA==" }, journal }), error => {
    assert.equal(error.message, "owner_readback.request_rejected"); return true;
  });
  assert.equal(requests, 1); assert.equal(journal[0].outcome, "rejected");
  assert.equal(journal[0].http_status, 500); assert.equal(journal[0].code, "internal_error");
  assert.equal(journal[0].phase, "response_validate"); assert.ok(!JSON.stringify(journal).includes("not-retained"));
});

test("real headerless close and truncated response remain unknown but keep distinct safe phases", { timeout: 15000 }, async t => {
  for (const truncated of [false, true]) {
    let requests = 0;
    const url = await listen(t, createTcpServer(socket => {
      socket.once("data", () => {
        requests++;
        socket.end(truncated ? "HTTP/1.0 200 OK\r\nContent-Type: application/json\r\nContent-Length: 80\r\n\r\n{\"ok\":" : undefined);
      });
    }));
    const journal = [];
    await assert.rejects(jsonRequest(url, { method: "POST", body: { private: "not-retained-body" }, journal }), error => {
      assert.equal(error.message, "owner_readback.transport_unknown_no_replay");
      assert.deepEqual(error.httpObservation, journal[0]); return true;
    });
    assert.equal(requests, 1); assert.equal(journal.length, 1); assert.equal(journal[0].outcome, "unknown");
    assert.equal(journal[0].phase, truncated ? "response_body" : "fetch");
    assert.equal(journal[0].http_status, truncated ? 200 : undefined); assert.equal(journal[0].error_name, "TypeError");
    assert.ok(["UND_ERR_SOCKET", "UND_ERR_RES_CONTENT_LENGTH_MISMATCH", "ECONNRESET"].includes(journal[0].cause_code));
    assert.ok(Number.isSafeInteger(journal[0].elapsed_ms) && journal[0].elapsed_ms >= 0);
    assert.ok(!JSON.stringify(journal).includes("not-retained"));
  }
});
