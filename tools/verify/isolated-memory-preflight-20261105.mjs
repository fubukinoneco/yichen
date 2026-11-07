import assert from "node:assert/strict";
import { readFile, writeFile } from "node:fs/promises";
import { join, resolve } from "node:path";
import * as native from "./native-session.mjs";
import { waitForOwnerFrontend, jsonRequest } from "./internal-release-owner-readback.mjs";
import { invokeOwnerGovernance } from "./isolated-owner-stages-20261104.mjs";
import { requireNoModelRoutes } from "./isolated-memory-stages-20261105.mjs";

const root = resolve(process.argv[2] ?? "");
assert.equal(root, resolve(".validation/beichen-live-20261104-mem02"));
const original = JSON.parse(await readFile(join(root, "report.json"), "utf8"));
assert.equal(original.initial_data_empty, true);
assert.equal(original.identity.session_kind, "formal_device");
assert.equal(original.process.exit, undefined);
const report = { kind: "mem02_memory_preflight_readonly_20261105", commands: [], owner_governance_commands: [], business_writes: 0,
  original_app_pid: original.process.pid, original_cdp_port: original.cdp_port };
let peer;
try {
  peer = await native.connectNative(original.cdp_port, report, { row: original.process }, "http://tauri.localhost/");
  const call = (name, command, payload) => native.invoke(peer, name, command, payload, { timeoutMs: 15_000 });
  const auth = await call("identity_auth_status", "identity.auth_status", {});
  assert.equal(auth.phase, "authenticated");
  for (const key of ["person_id", "device_id", "personal_workspace_id"]) assert.equal(auth[key], original.identity[key]);
  const info = await waitForOwnerFrontend({ call, report });
  const url = new URL(info.url), token = new URLSearchParams(url.hash.slice(1)).get("access_token");
  assert.equal(url.hostname, "127.0.0.1"); assert.match(token, /^[a-f0-9]{64}$/);
  const front = (path) => jsonRequest(new URL(path, url.origin), { headers: { "X-Yichen-Embed-Token": token }, journal: report.http ??= [] });
  const catalog = await front("/api/llm/channels"), settings = await front("/api/settings"), module01 = await front("/api/module01/settings");
  const providers = await call("llm_workbench_provider_management_snapshot", "llm.management.providers.snapshot", {});
  report.zero_models = requireNoModelRoutes(catalog, settings, providers, module01);
  const access = await call("xingshi_external_access_status", "xingshi.formal.external_access.status", {});
  report.external_access = { schema_version: access.schema_version, state: access.state, reason: access.reason, runtime_generation: access.runtime_generation };
  const overview = await call("xingshi_manual_status", "xingshi.manual.status", {});
  report.manual = { kind: overview.kind, task_count: overview.tasks?.length, active_runs: overview.tasks?.filter((task) => task.active_run != null).length };
  const personal = await call("personal_conversation_invoke", "conversation.personal.invoke", {
    workspace_id: auth.personal_workspace_id, content_id: "conversation.personal", action: "personal.context", effect: "read_only", arguments: {},
  });
  report.personal_context = { content_id: personal.content_id, action: personal.action, workspace_matches: personal.data.workspace_id === auth.personal_workspace_id,
    binding_is_sha256: /^[a-f0-9]{64}$/.test(personal.data.binding_fence ?? ""), native_author_kind: personal.data.native_author?.actor_kind,
    can_manage_groups: personal.data.can_manage_groups };
  const context = { peer, report, persist: async () => {}, closed: false, unknown: false, ownerHold: false };
  const hint = (await invokeOwnerGovernance(context, "tool_approval_settings", undefined, { readonly: true })).protected_actor_hint;
  report.reauthentication = { schema_version: hint?.schema_version, reauth_available: hint?.reauth_available,
    actor_hint_present: typeof hint?.actor_person_id === "string" && hint.actor_person_id.length > 0 };
  report.status = "read_completed";
} catch (error) {
  report.status = "read_failed";
  report.code = /^[a-z][a-z0-9_.-]{0,159}$/.test(error.message) ? error.message : report.commands.at(-1)?.code ?? "mem02.readonly_preflight_contract_failed";
  report.error_class = error.name;
} finally {
  await writeFile(join(root, "memory-preflight-readonly.json"), JSON.stringify(report, null, 2) + "\n", { flag: "wx" });
  console.log(JSON.stringify(report));
  process.exit(report.status === "read_completed" ? 0 : 1);
}
