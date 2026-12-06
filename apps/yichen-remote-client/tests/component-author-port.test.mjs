import assert from "node:assert/strict";
import test from "node:test";
import { build } from "esbuild";
import { fileURLToPath } from "node:url";

const built = await build({ entryPoints:[fileURLToPath(new URL("../frontend/src/component-author-port.ts",import.meta.url))],
  bundle:true,write:false,format:"esm",platform:"node",target:"es2022",metafile:true });
const { createComponentAuthorPort } = await import(`data:text/javascript;base64,${Buffer.from(built.outputFiles[0].text).toString("base64")}`);
const bootstrap = { componentId:"yichen.owned",instanceId:"owned-instance",workspaceId:"owned-workspace",
  rendererId:"yichen.owned.main",viewportStyleId:"yichen.owned.default",portId:"owned-port" };
const canonicalSeed = { call_id:"original-media-open",directory_ref:"a".repeat(64),cursor:"B".repeat(64),
  entry_ref:"c".repeat(64),expected_revision:"original-revision/v1:2",kind:"video" };
const canonicalRequest = { ...canonicalSeed,component_id:bootstrap.componentId,instance_id:bootstrap.instanceId };

test("author adapter bundles no Desktop backend/Tauri and binds only the captured synthetic instance", async () => {
  const inputs = Object.keys(built.metafile.inputs).map(input => input.replaceAll("\\", "/"));
  assert.ok(inputs.some(input => input.endsWith("/component-author-port.ts")));
  for (const input of inputs) assert.doesNotMatch(input, /@tauri|\/platform\/|\/native\.ts$/u);
  const sent = [], input = { ...bootstrap };
  const port = createComponentAuthorPort(input, message => sent.push(JSON.parse(message)));
  input.instanceId = "owner-normal-instance";
  assert.throws(() => port.backend.status(input.instanceId), /scope_invalid/);
  const pending = port.backend.status(bootstrap.instanceId);
  assert.deepEqual(sent[0], { request_id:"r1",method:"getStatus",args:{} });
  port.receive({ request_id:"r1",ok:true,value:{ synthetic:true } });
  assert.deepEqual(await pending,{ synthetic:true });
  await assert.rejects(port.backend.writeFile({}),/unsupported/);
  assert.equal(sent.length,1);
  port.dispose();
});

test("detach clears presentation waiters but emits no cancel/ack/instance-close and ignores late replies", async () => {
  const sent = [];
  const port = createComponentAuthorPort(bootstrap, message => sent.push(JSON.parse(message)));
  const pending = port.backend.publishStatus(bootstrap.instanceId,3,{ synthetic:true });
  const rejected = assert.rejects(pending,/port_retired/);
  port.dispose();
  await rejected;
  port.receive({ request_id:"r1",ok:true,value:{ late:true } });
  assert.equal(sent.length,1);
  assert.equal(sent[0].method,"publishStatus");
  await assert.rejects(port.backend.status(bootstrap.instanceId),/port_retired/);
});

test("eight physical waiters bound the adapter; timeout does not free slots or retry", async context => {
  context.mock.timers.enable({ apis:["setTimeout"] });
  const sent = [];
  const port = createComponentAuthorPort(bootstrap, message => sent.push(JSON.parse(message)));
  const pending = Array.from({ length:8 },()=>port.backend.status(bootstrap.instanceId));
  const failures = pending.map(value=>assert.rejects(value,/request_timeout/));
  await assert.rejects(port.backend.status(bootstrap.instanceId),/control_busy/);
  context.mock.timers.tick(30_000);
  await Promise.all(failures);
  await assert.rejects(port.backend.status(bootstrap.instanceId),/control_busy/);
  assert.equal(sent.length,8);
  port.receive({ request_id:"r1",ok:false,error:"remote.request_timeout" });
  const next = port.backend.status(bootstrap.instanceId);
  port.receive({ request_id:"r9",ok:true,value:null });
  assert.equal(await next,null);
  port.dispose();
});

test("hidden subscription sends no visual polling; show resumes the same adapter", async context => {
  context.mock.timers.enable({ apis:["setTimeout"] });
  const sent = [];
  const port = createComponentAuthorPort(bootstrap, message => sent.push(JSON.parse(message)));
  port.setVisible(false);
  const unsubscribe = await port.backend.subscribeCommands(()=>{});
  context.mock.timers.tick(5_000);
  assert.equal(sent.length,0);
  port.setVisible(true);
  context.mock.timers.tick(1_000);
  assert.equal(sent[0].method,"pullCommands");
  port.receive({ request_id:sent[0].request_id,ok:true,value:{ commands:[] } });
  await Promise.resolve();
  port.setVisible(false); unsubscribe(); port.dispose();
  assert.equal(sent.length,1);
});

test("bootstrap preserves the original six fields and captures only the optional closed canonical seed", () => {
  const original = createComponentAuthorPort(bootstrap, () => assert.fail("bootstrap must not dispatch"));
  assert.equal(original.bootstrap.canonicalFileMediaSeed, null);
  original.dispose();
  const seed = { ...canonicalSeed };
  const opened = createComponentAuthorPort({ ...bootstrap,canonicalFileMediaSeed:seed }, () => assert.fail("bootstrap must not dispatch"));
  seed.entry_ref = "d".repeat(64);
  assert.deepEqual(opened.bootstrap.canonicalFileMediaSeed, canonicalSeed);
  assert.equal(Object.isFrozen(opened.bootstrap.canonicalFileMediaSeed), true);
  opened.dispose();
  for (const change of [
    { call_id:"a".repeat(97) },{ call_id:"new/call" },{ directory_ref:"host/path" },{ cursor:"stale-page" },
    { entry_ref:"short" },{ expected_revision:"revision changed" },{ kind:"image" },
    { path:"C:\\private.mp4" },{ provider_id:"borrowed" },{ display_name:"forged" },{ size_bytes:1 },
    { component_id:bootstrap.componentId },{ instance_id:bootstrap.instanceId },
  ]) assert.throws(() => createComponentAuthorPort({ ...bootstrap,canonicalFileMediaSeed:{ ...canonicalSeed,...change } }, () => {}),
    /component.bootstrap_invalid/u);
  assert.throws(() => createComponentAuthorPort({ ...bootstrap,canonicalFileMediaSeed:undefined }, () => {}), /component.bootstrap_invalid/u);
  assert.throws(() => createComponentAuthorPort({ ...bootstrap,canonical_file_media_seed:canonicalSeed }, () => {}), /component.bootstrap_invalid/u);
});

test("canonical raw open strips scope and retains its original physical slot without the normal UI timeout", async context => {
  context.mock.timers.enable({ apis:["setTimeout"] });
  const sent = [];
  const port = createComponentAuthorPort(bootstrap, message => sent.push(JSON.parse(message)));
  let settled = false;
  const opening = port.nativeMedia.openCanonicalFile(canonicalRequest);
  void opening.then(() => { settled = true; }, () => { settled = true; });
  assert.deepEqual(sent[0], { request_id:"r1",method:"canonicalFileMediaOpen",args:canonicalSeed });
  const other = Array.from({ length:7 }, () => port.backend.status(bootstrap.instanceId));
  const failures = other.map(pending => assert.rejects(pending, /remote.request_timeout/u));
  context.mock.timers.tick(601_000);
  await Promise.all(failures);
  await Promise.resolve();
  assert.equal(settled, false);
  assert.equal(sent.length, 8);
  await assert.rejects(port.backend.status(bootstrap.instanceId), /remote.control_busy/u);
  const result = { source:{ source_id:"completed-source",url:"http://yichen-media.localhost/completed-source",
    content_fingerprint:"a".repeat(64),display_name:"Host.mp4",mime_type:"video/mp4",size_bytes:5_000_000_000,
    expires_at_unix_ms:Date.now() + 60_000 },resources_draining:true };
  port.receive({ request_id:"r1",ok:true,value:result });
  assert.deepEqual(await opening, result);
  const next = port.backend.status(bootstrap.instanceId);
  port.receive({ request_id:"r9",ok:true,value:null });
  assert.equal(await next, null);
  port.dispose();
});

test("canonical detach rejects only presentation and does not cancel, retry or change the original call id", async () => {
  const sent = [];
  const port = createComponentAuthorPort(bootstrap, message => sent.push(JSON.parse(message)));
  const pending = port.nativeMedia.openCanonicalFile(canonicalRequest);
  const rejected = assert.rejects(pending, /component.port_retired/u);
  port.dispose();
  await rejected;
  port.receive({ request_id:"r1",ok:true,value:{ late:true } });
  assert.equal(sent.length, 1);
  assert.equal(sent[0].args.call_id, canonicalSeed.call_id);
  assert.equal(sent[0].method, "canonicalFileMediaOpen");
});

test("canonical raw rejects scope substitution and non-locator arguments before any dispatch", () => {
  const sent = [];
  const port = createComponentAuthorPort(bootstrap, message => sent.push(JSON.parse(message)));
  assert.throws(() => port.nativeMedia.openCanonicalFile({ ...canonicalRequest,instance_id:"owner-normal" }), /component.port_scope_invalid/u);
  for (const change of [{ path:"C:\\private" },{ mime_type:"video/mp4" },{ call_id:"retry/other" },{ expected_revision:"changed revision" }]) {
    assert.throws(() => port.nativeMedia.openCanonicalFile({ ...canonicalRequest,...change }), /media_source.request_invalid/u);
  }
  assert.equal(sent.length, 0);
  port.dispose();
});
