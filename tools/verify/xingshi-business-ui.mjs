import assert from "node:assert/strict";
import { createServer } from "node:http";
import { readFile, mkdir, writeFile } from "node:fs/promises";
import path from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";

const root = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "../..");
const ui = path.join(root, "core/beichen_hub/native_ui");
const arg = (name, fallback) => process.argv.find((value) => value.startsWith(`--${name}=`))?.slice(name.length + 3) || fallback;
const output = path.resolve(root, arg("out", ".tmp/task12-xingshi-business-ui"));
const selected = arg("filter", "").split(",").filter(Boolean);
const { chromium } = await import(pathToFileURL(arg("playwright", "C:/Users/23170/.cache/codex-runtimes/codex-primary-runtime/dependencies/node/node_modules/playwright/index.mjs")));

// These host fixtures are isolated samples, not a replacement engine or a native authorization test.
function setupFixture() {
  const params = new URLSearchParams(location.search);
  const clone = (value) => structuredClone(value);
  window.app = document.getElementById("app");
  window.byId = (id) => document.getElementById(id);
  window.escapeHtml = (value) => String(value ?? "").replace(/[&<>"']/g, (char) => ({ "&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;", "'": "&#39;" })[char]);
  window.embedded = true;
  window.v3View = params.get("view") || "xingshi-memory-events";
  window.mountV3PageFrame = () => {};
  window.xingshiFormalDisplayScope = { person_id: "native-person", personal_workspace_id: "workspace-fixture", identity_epoch: 1, worker_generation: 1 };
  const state = window.fixture = { calls: [], tick: 1, failures: {}, capMode: "normal", corrupt: "", currentActor: "PID_current_core", reauthAvailable: true, hintFailure: false, ready: false, firstError: null };
  const boundScope = xingshiFormalDisplayScope;
  let releaseReady;
  const hostReady = params.has("deferred_ready") ? new Promise((resolve) => { releaseReady = resolve; }) : Promise.resolve();
  if (releaseReady) {
    window.xingshiFormalDisplayScope = null;
    setTimeout(() => { window.xingshiFormalDisplayScope = boundScope; releaseReady(); window.dispatchEvent(new Event("xingshi-formal-display-scope")); }, 40);
  }
  window.xingshiFormalWaitForReady = () => hostReady;
  const modified = () => `2026-11-02T10:00:${String(state.tick).padStart(2, "0")}Z`;
  const base = (id) => ({ record_id: id, source_refs: ["20260827-010203004+0800-000000001A"], revision: 1, created_at_unix_ms: 1793610000000, updated_at_unix_ms: 1793610001000 });
  const make = (id, body) => ({ record_id: id, modified_at: modified(), body: { ...base(id), ...body } });
  const event = (id, text) => make(id, { summary: text, occurred_week: "2026-W45", notes: null, score: 42, start_memory_ref: "20260827-010203004+0800-000000001A", cutoff_date: "2026-11-01", experienced_start_unix_ms: null, experienced_end_unix_ms: null, origin_run_id: "owner-run-kept", origin_step_id: "owner-step-kept", origin_item_index: 3 });
  state.records = {
    event_records: [event("event-a", "整理社区活动记录，保留事件时间和原始来源。"), event("event-b", "第二条独立事件"), event("event-c", "第三条独立事件"), event("event-d", "尚未处理的事件")],
    cognition_records: [make("cognition-a", { content: "长期合作需要明确责任和及时回顾。", short_summary: "协作与回顾", domain: "人际协作", notes: null, score: 68, tags: ["协作", "复盘"], classification_basis: "多次活动的共同观察", action_hint: "提前核对分工" })],
    temporary_knowledge: [make("knowledge-a", { content: "活动室周五下午可预约。", classification_basis: null, notes: null, tags: null, recorded_at_unix_ms: 1793610001000 })],
    weekly_journals: [make("week-a", { title: "本周记录", period_start: "2026-10-26", period_end: "2026-11-01", content: "已完成资料整理，下一步核对来源。" })],
    monthly_journals: [make("month-a", { title: "十月回顾", period_start: "2026-10-01", period_end: "2026-10-31", content: "完成两次活动。", last_month_plan_review: "原计划与实际进展的完整回顾。", new_month_plan: "下月保持每周整理。" })],
    yearly_journals: [make("year-a", { title: "年度计划原有标题", period_start: "2025-01-01", period_end: "2025-12-31", content: "保留正式记录原有年度含义，不从日期猜测归属。" })],
    relationship_records: [make("person-a", { person_id: "PID_person_a", objective_identity_attributes: { name: "林青", occupation: "策划" }, channel_identity_index: {}, channel_identities: {}, objective_relationships: ["项目协作"], subjective_relationships: ["可靠伙伴"], subjective_affinity: 30, knowledge_and_experiences: ["共同组织读书会"], long_term_summary: "负责活动策划，合作时重视确认细节。", temporary_notes: "本周联系", occurred_week: "2026-W45", person_relationships: [] })],
    social_organizations: [make("organization-a", { organization_kind: "group", title: "周末读书会", perception: "以阅读与交流为主", member_notes: null, acquaintance_notes: "活动后集中回顾", memo: null, tags: ["阅读"], memberships: [{ person_record_id: "person-a", relation_label: "发起人", notes: "负责议程", source_refs: ["20260827-010203004+0800-000000001A"], created_at_unix_ms: 1793610000000, updated_at_unix_ms: 1793610001000 }] })],
    relationship_account_bindings: [{ record_id: "qq:account-fixture", modified_at: modified(), body: { account_key: "qq:account-fixture", account_value: "sample-account", person_id: "PID_person_a", relationship_record_id: "person-a", created_at_unix_ms: 1793610000000, updated_at_unix_ms: 1793610001000 } }],
  };
  state.notes = [
    ["current_inner_state", "当前内在状态"], ["ideas_and_wishes", "想法与愿望"], ["temporary_memo", "临时备忘"],
    ["self_reflection_reference", "自省参考"], ["interests_and_arrangements", "关注与安排"], ["emotion_calibration", "情绪校准"],
  ].map(([field_key, display_name]) => ({ field_key, display_name, content: `${display_name}的实际字段内容`, reason: field_key === "emotion_calibration" ? "完成阶段工作后的感受" : null, revision: 1, modified_at: modified(), modified_by: "PID_current_core" }));
  for (const dataset of ["weekly_journals", "monthly_journals", "yearly_journals"]) state.records[dataset][0].body.origin_run_id = "formal-journal-run";
  state.prompt = { source: "configuration", content: "实际注入的笔记片段 <script>不能执行</script>", created_at: modified(), token_estimate: 42, token_estimate_kind: "estimated", includes_tool_schemas: false };
  const memory = { canonical_memory_id: "20260827-010203004+0800-000000001A", workspace_id: "workspace-fixture", created_at: modified(), modified_at: modified(), zones: { zone_schema_version: 1, canonical_memory_id: "20260827-010203004+0800-000000001A", memory_type: "human_message.text", path: { ingress_domain: "qq", stable_endpoint: "account-fixture", activity_scope: "group-fixture" }, source_identity: { actor: { display_name_snapshot: "林青" }, source: { channel_account_id: "sample-account" }, identity_snapshot: {} }, body_parts: [{ kind: "text", text: "正式记忆原始正文及来源。" }], relations: [], memory_status: { state: "complete", objective_report: null } } };
  state.memory = memory;
  const caps = (dataset, row) => {
    if (state.capMode === "missing") return undefined;
    if (state.capMode === "future") return { schema_version: 2, allowed_actions: ["update", "delete"], denied_actions: {} };
    const actions = dataset === "relationship_records" ? ["update"] : dataset === "cognition_records" ? ["update", "retire"] : dataset === "social_organizations" ? ["update", "delete", "membership_attach", "membership_update", "membership_detach"] : dataset === "relationship_account_bindings" ? [] : ["update", "delete"];
    const denied = {};
    if (dataset === "social_organizations" && row.body.memberships?.length) denied.delete = "xingshi.business.organization_has_members";
    if (row.body.restore_error) for (const action of actions) denied[action] = "xingshi.business.restore_error_requires_recovery";
    return { schema_version: 1, allowed_actions: actions.filter((action) => !denied[action]), denied_actions: denied };
  };
  const fail = (code) => { const error = new Error(code); error.code = code; throw error; };
  const log = (action, payload) => state.calls.push({ action, payload: clone(payload) });
  window.hostRequest = async (action, payload) => {
    log(action, payload);
    if (action !== "tool_approval_settings") fail("unexpected_tool_action");
    if (state.hintFailure) fail("fixture_hint_unavailable");
    if (state.beforeHint) { state.beforeHint(); state.beforeHint = null; }
    return { protected_actor_hint: { schema_version: 1, actor_person_id: state.currentActor, reauth_available: state.reauthAvailable } };
  };
  window.loadGovernance = async () => { state.governanceDelegated = true; app.innerHTML = "<h2>治理 owner 测试边界</h2>"; };
  window.xingshiFormalHostError = (code) => { const error = new Error(code); error.code = code; return error; };
  window.xingshiFormalHostRequestRaw = async (action, payload) => {
    await hostReady;
    log(action, payload);
    if (action === "external_access_status") return { schema_version: 1, state: state.accessState || "available", reason: null,
      observed_at_unix_ms: Date.now(), person_id: xingshiFormalDisplayScope.person_id, personal_workspace_id: xingshiFormalDisplayScope.personal_workspace_id,
      runtime_generation: 1, lifecycle_token: state.accessToken || "fixture-initial" };
    if (action === "business_query") {
      let records;
      if (["formal_memory", "formal_memory_dialogue"].includes(payload.dataset)) records = [{ record_id: memory.canonical_memory_id, canonical_memory_id: memory.canonical_memory_id, content_preview: "来源记忆：读书会的原始交流记录", sender_label: "林青", source_channel: "qq", source_activity_scope: "group-fixture", memory_type: "human_message.text", memory_status: "complete", modified_at: memory.modified_at }];
      else if (payload.dataset === "social_organization_memberships") {
        assertFixture(payload.organization_id === "organization-a", "membership_query_not_scoped");
        const org = state.records.social_organizations[0];
        records = org.body.memberships.map((member) => ({ ...member, organization_id: org.record_id, person_id: "PID_person_a", objective_identity_attributes: { name: "林青" }, other_organizations: [] }));
      } else records = (state.records[payload.dataset] || []).map((row) => ({ ...clone(row.body), record_id: row.record_id, modified_at: row.modified_at, ...(payload.dataset === "social_organizations" ? { member_count: row.body.memberships.length } : {}), mutation_capabilities: caps(payload.dataset, row) }));
      if (payload.query_text) records = records.filter((record) => JSON.stringify(record).toLowerCase().includes(payload.query_text.toLowerCase()));
      return { dataset: payload.dataset, records: records.slice(payload.offset, payload.offset + payload.limit), total: records.length, page_complete: true };
    }
    if (action === "business_get") {
      const row = state.records[payload.dataset]?.find((item) => item.record_id === payload.record_id);
      if (!row || row.modified_at !== payload.modified_at) fail("xingshi.formal.business_record_not_found");
      const text = JSON.stringify(row.body), bytes = new TextEncoder().encode(text), start = payload.byte_offset;
      let end = Math.min(bytes.length, start + (state.chunkSize || payload.max_output_bytes));
      while (end > start) { try { new TextDecoder("utf-8", { fatal: true }).decode(bytes.slice(start, end)); break; } catch { end--; } }
      const capability = caps(payload.dataset, row);
      if (state.corrupt === "capabilities" && start > 0) capability.denied_actions.update = "fixture_changed_capability";
      return { dataset: payload.dataset, record_id: row.record_id, modified_at: row.modified_at,
        byte_offset: state.corrupt === "offset" ? start + 1 : start,
        chunk_text: new TextDecoder().decode(bytes.slice(start, end)), chunk_bytes: end - start + (state.corrupt === "bytes" ? 1 : 0),
        total_bytes: bytes.length, next_offset: end === bytes.length ? null : end, mutation_capabilities: capability };
    }
    if (action === "memory_maintenance_target") return clone(memory);
    if (action === "business_save") {
      assertFixture(JSON.stringify(Object.keys(payload).sort()) === JSON.stringify(["mutation", "mutation_id", "password"]), "browser_added_authority");
      assertFixture(payload.password === "sample-password", "xingshi.formal.business_save_reauth_failed");
      const request = payload.mutation, dataset = request.dataset;
      assertFixture(!("actor_person_id" in request) && !("workspace_id" in request), "browser_added_mutation_authority");
      let row = state.records[dataset].find((item) => dataset === "relationship_records" ? item.body.person_id === request.person_id : item.record_id === request.record_id);
      const mode = state.failures[row?.record_id];
      if (mode === "reject") fail("xingshi.formal.business_save_not_permitted");
      if (request.action !== "create") {
        assertFixture(row?.modified_at === request.expected_modified_at, "xingshi.formal.business_save_conflict");
        assertFixture(caps(dataset, row)?.allowed_actions.includes(request.action), "xingshi.formal.business_save_not_permitted");
      }
      if (request.action === "delete" && row.body.memberships?.length) fail("xingshi.business.organization_has_members");
      if (request.action === "create") {
        row = make(`created-${dataset}-${++state.tick}`, {}); state.records[dataset].push(row);
      }
      state.tick++;
      let disposition;
      if (["delete", "retire"].includes(request.action)) {
        state.records[dataset] = state.records[dataset].filter((item) => item !== row);
        disposition = request.action === "delete" ? "deleted" : "retired";
      } else if (request.action.startsWith("membership_")) {
        const member = row.body.memberships.find((item) => item.person_record_id === request.payload.person_record_id);
        if (request.action === "membership_detach") row.body.memberships = row.body.memberships.filter((item) => item !== member);
        else if (request.action === "membership_attach") row.body.memberships.push({ ...clone(request.payload), source_refs: clone(request.source_refs) });
        else Object.assign(member, clone(request.payload));
        disposition = { membership_attach: "membership_attached", membership_update: "membership_updated", membership_detach: "membership_detached" }[request.action];
      } else {
        for (const [key, value] of Object.entries(request.payload)) {
          if (dataset.endsWith("_journals") && row.body.origin_run_id !== null && ["period_start", "period_end"].includes(key)) continue;
          // Existing update payload nulls are COALESCE/no-change, not clear operations.
          if (request.action === "create" || value !== null) row.body[key] = clone(value);
        }
        if (request.payload.clear_temporary_notes) { row.body.temporary_notes = null; delete row.body.clear_temporary_notes; }
        row.body.source_refs = clone(request.source_refs);
        disposition = request.action === "create" ? "created" : "updated";
      }
      row.modified_at = modified(); row.body.revision++;
      if (mode === "timeout_after") fail("xingshi.formal_desktop_host_timeout");
      return { receipt: { dataset, action: request.action, disposition, record_id: row.record_id, person_id: row.body.person_id || null, revision: ["deleted", "retired"].includes(disposition) ? null : row.body.revision, mutation_id: payload.mutation_id }, candidate_sha256: "a".repeat(64), reauth_receipt_id: `sample-reauth-${state.tick}`, readback: ["deleted", "retired"].includes(disposition) ? null : { dataset, record_id: row.record_id, modified_at: row.modified_at } };
    }
    fail("unexpected_formal_action:" + action);
  };
  window.beichenSettingsHostRequestRaw = async (action, payload) => {
    log(action, payload);
    if (action === "notebook_read") return { rows: clone(state.notes), prompt: clone(state.prompt) };
    if (action === "prompt_read") return { ...clone(state.prompt), source: payload.source };
    if (action === "notebook_save") {
      assertFixture(payload.password === "sample-password", "xingshi.formal.notebook_save_reauth_failed");
      const row = state.notes.find((item) => item.field_key === payload.field_key);
      assertFixture(row.revision === payload.expected_revision, "notebook.active_note_revision_conflict");
      row.content = payload.content.trim(); row.reason = payload.reason?.trim() || null; row.revision++;
      return { result: { rows: clone(state.notes) } };
    }
    fail("unexpected_settings_action");
  };
  function assertFixture(value, code) { if (!value) fail(code); }
}

const css = (await Promise.all(["shell.css", "components.css", "canvas.css", "table-fields.css", "xingshi.css", "v3.css", "responsive.css"].map((name) => readFile(path.join(ui, name), "utf8")))).join("\n");
const bridges = await readFile(path.join(ui, "bridges.js"), "utf8");
const formalWrapper = "const XINGSHI_EXTERNAL_DATA_ACTIONS" + bridges.split("const XINGSHI_EXTERNAL_DATA_ACTIONS")[1].split("const XINGSHI_ORGANIZER_SCHEDULE_STATUS_VERSION")[0];
const settingsWrapper = "const beichenSettingsHostRequest =" + bridges.split("const beichenSettingsHostRequest =")[1];
const scripts = (await readFile(path.join(ui, "xingshi-external-access.js"), "utf8")) + "\n" + formalWrapper + "\n" + settingsWrapper + "\n" +
  (await Promise.all(["pagination.js", "table-fields.js", "formal-tables.js", "formal-table-dialogs.js", "formal-memory.js"].map((name) => readFile(path.join(ui, name), "utf8")))).join("\n");
const inline = (text) => text.replace(/<\/script/gi, "<\\/script");
const frameHtml = `<!doctype html><html lang="zh-CN"><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1"><style>${css}</style><body class="v3-shell" data-embedded="true"><main id="app"></main><script>(${inline(setupFixture.toString())})()</script><script>${inline(scripts)}</script><script>loadXingshiData().then(()=>fixture.ready=true).catch(error=>{fixture.firstError=String(error.stack||error);fixture.ready=true})</script></body></html>`;
const server = createServer((request, response) => {
  response.setHeader("Content-Type", "text/html; charset=utf-8");
  if (request.url.startsWith("/frame")) response.end(frameHtml);
  else response.end(`<!doctype html><html><style>html,body,iframe{width:100%;height:100%;border:0;margin:0;display:block;overflow:hidden}</style><iframe title="Isolated XingShi production components" src="/frame${new URL(request.url, "http://localhost").search}"></iframe></html>`);
});
await new Promise((resolve) => server.listen(0, "127.0.0.1", resolve));
await mkdir(output, { recursive: true });
const origin = `http://127.0.0.1:${server.address().port}`;
const browser = await chromium.launch({ executablePath: arg("chrome", "C:/Program Files/Google/Chrome/Application/chrome.exe"), headless: true });
const results = [];
const matrix = [
  ["event_records", "xingshi-memory-events", "summary"], ["cognition_records", "xingshi-cognition-long", "content"],
  ["temporary_knowledge", "xingshi-temporary", "content"], ["weekly_journals", "xingshi-cognition-week", "title"],
  ["monthly_journals", "xingshi-cognition-month", "title"], ["yearly_journals", "xingshi-cognition-year", "title"],
  ["relationship_records", "xingshi-social-people", "long_term_summary"], ["social_organizations", "xingshi-social-relationships", "title"],
  ["relationship_account_bindings", "xingshi-social-index", null],
];

async function openPage(view = "xingshi-memory-events", viewport = { width: 1280, height: 800 }, deferredReady = false) {
  const page = await browser.newPage({ viewport });
  page.setDefaultTimeout(8000);
  const errors = [];
  page.on("pageerror", (error) => errors.push(error.message));
  await page.goto(`${origin}/?view=${view}${deferredReady ? "&deferred_ready=1" : ""}`);
  const frame = page.frames().find((item) => item.url().includes("/frame"));
  await frame.waitForFunction(() => fixture.ready);
  assert.equal(await frame.evaluate(() => fixture.firstError), null);
  return { page, frame, errors };
}
async function waitText(frame, selector, text) {
  await frame.waitForFunction(({ selector, text }) => document.querySelector(selector)?.textContent.includes(text), { selector, text });
}
async function authorize(frame, password = "sample-password") {
  const prompt = frame.locator("dialog.xingshiProtectedSave[open]");
  await prompt.waitFor();
  const element = await prompt.elementHandle();
  await frame.waitForFunction(() => document.querySelector("[data-save-confirm]")?.disabled === false);
  assert.equal(await prompt.locator("[data-save-password]").inputValue(), "");
  assert.equal(await prompt.locator("[data-save-actor-hint]").textContent(), "PID_current_core");
  await prompt.locator("[data-save-password]").fill(password);
  await prompt.locator("[data-save-confirm]").click();
  await frame.waitForFunction((node) => !node.isConnected, element);
}
async function openFirst(frame) {
  await frame.locator("[data-record-detail]").first().click();
  await frame.locator(".xingshiDetailGroup").first().waitFor();
  return frame.locator(".xingshiRecordDialog[open]").first();
}
async function inBounds(locator, width, height) {
  const bounds = await locator.boundingBox();
  assert(bounds && bounds.x >= -1 && bounds.y >= -1 && bounds.x + bounds.width <= width + 1 && bounds.y + bounds.height <= height + 1, JSON.stringify(bounds));
}
async function runCase(name, body) {
  if (selected.length && !selected.some((filter) => name.includes(filter))) return;
  const started = Date.now();
  try { await body(); results.push({ name, passed: true, elapsed_ms: Date.now() - started }); process.stdout.write(`PASS ${name}\n`); }
  catch (error) { results.push({ name, passed: false, error: String(error.stack || error) }); process.stdout.write(`FAIL ${name}: ${error.message}\n`); }
}

try {
  for (const [dataset, view, field] of matrix) await runCase(`matrix-${dataset}`, async () => {
    const { page, frame, errors } = await openPage(view);
    try {
      assert.equal(await frame.locator("#xingshiTableRows textarea,#xingshiTableRows input:not([type=checkbox])").count(), 0);
      assert.equal(await frame.evaluate(() => fixture.calls.filter((call) => call.action === "business_get").length), 0);
      if (dataset === "event_records") await page.screenshot({ path: path.join(output, "events-list-desktop.png") });
      const dialog = await openFirst(frame);
      assert((await dialog.innerText()).includes("标识、来源与审计"));
      assert((await dialog.innerText()).includes("created_at_unix_ms"));
      if (dataset.endsWith("_journals")) {
        assert((await dialog.innerText()).includes("周期"));
        if (dataset === "monthly_journals") assert((await dialog.innerText()).includes("原计划与实际进展的完整回顾"));
      }
      if (dataset === "relationship_account_bindings") {
        assert.equal(await dialog.locator("[data-detail-edit]").isVisible(), false);
        assert.equal(await dialog.locator("[data-detail-remove]").isVisible(), false);
        assert.equal(await frame.locator("[data-record-select]").count(), 0);
      } else {
        if (dataset === "relationship_records") assert.equal(await dialog.locator("[data-detail-remove]").isVisible(), false);
        if (dataset === "social_organizations") assert.equal(await dialog.locator("[data-detail-remove]").isDisabled(), true);
        await dialog.locator("[data-detail-edit]").click();
        if (dataset.endsWith("_journals")) assert.equal(await dialog.locator("[data-field=period_start]").getAttribute("readonly"), "");
        assert.equal(await dialog.locator("[data-field=origin_run_id],[data-field=source_refs]").count(), 0);
        await dialog.locator(`[data-field=${field}]`).fill(`经人工核对的${dataset}内容`);
        if (["monthly_journals", "relationship_records"].includes(dataset)) await page.screenshot({ path: path.join(output, `${dataset}-editor-desktop.png`) });
        await dialog.locator("[data-detail-save]").click(); await authorize(frame);
        await waitText(frame, "[data-detail-state]", "已保存并精确回读确认");
        const writes = await frame.evaluate(() => fixture.calls.filter((call) => call.action === "business_save"));
        assert.equal(writes.length, 1); assert.equal(writes[0].payload.mutation.action, "update");
        assert.equal(writes[0].payload.mutation.payload[field], `经人工核对的${dataset}内容`);
        assert.equal(writes[0].payload.mutation.expected_modified_at, "2026-11-02T10:00:01Z");
        assert.equal(Object.hasOwn(writes[0].payload.mutation.payload, "origin_run_id"), false);
        assert.equal(Object.hasOwn(writes[0].payload, "actor_person_id"), false);
        if (dataset === "relationship_records") { assert.equal(writes[0].payload.mutation.record_id, null); assert.equal(writes[0].payload.mutation.person_id, "PID_person_a"); }
        else assert.equal(writes[0].payload.mutation.person_id, null);
        if (dataset === "temporary_knowledge") assert.equal(Object.hasOwn(writes[0].payload.mutation.payload, "tags"), false);
      }
      await inBounds(dialog, 1280, 800);
      if (["social_organizations", "relationship_account_bindings"].includes(dataset)) await page.screenshot({ path: path.join(output, `${dataset}-detail-desktop.png`) });
      await page.setViewportSize({ width: 390, height: 720 }); await inBounds(dialog, 390, 720);
      if (dataset === "monthly_journals") await page.screenshot({ path: path.join(output, "monthly-detail-390.png") });
      await dialog.locator("[data-detail-close]").click();
      await inBounds(frame.locator("[data-record-detail]").first(), 390, 720);
      if (dataset === "event_records") await page.screenshot({ path: path.join(output, "events-list-390.png") });
      assert.equal(errors.length, 0, errors.join("\n"));
    } finally { await page.close(); }
  });

  await runCase("initial-ready-delayed-before-scope-fence", async () => {
    for (const view of ["xingshi-memory-events", "xingshi-notes"]) {
      const { page, frame, errors } = await openPage(view, { width: 1280, height: 800 }, true);
      try {
        assert.equal(await frame.evaluate(() => xingshiFormalDisplayScope.personal_workspace_id), "workspace-fixture");
        assert.equal(await frame.locator(view === "xingshi-notes" ? "[data-note-open]" : "[data-record-detail]").count(), view === "xingshi-notes" ? 6 : 4);
        assert.deepEqual(errors, []);
      } finally { await page.close(); }
    }
  });

  await runCase("nullable-updates-preserve-and-refuse-unsupported-clear", async () => {
    for (const [view, selector, prepare] of [
      ["xingshi-memory-events", "[data-field=score]", null],
      ["xingshi-cognition-long", "[data-x-structured-field=tags] textarea", null],
      ["xingshi-cognition-month", "[data-field=last_month_plan_review]", null],
      ["xingshi-social-relationships", "[data-field=perception]", null],
      ["xingshi-temporary", "[data-field=notes]", "knowledge"],
    ]) {
      const { page, frame } = await openPage(view);
      try {
        if (prepare) await frame.evaluate(() => { fixture.records.temporary_knowledge[0].body.notes = "必须保留的旧备注"; });
        const dialog = await openFirst(frame); await dialog.locator("[data-detail-edit]").click(); await dialog.locator(selector).fill("");
        await dialog.locator("[data-detail-save]").click(); await waitText(frame, "[data-detail-state]", "现有更新合同不支持清空");
        assert.equal(await frame.locator(".xingshiProtectedSave").count(), 0);
        assert.equal(await frame.evaluate(() => fixture.calls.filter((call) => call.action === "business_save").length), 0);
      } finally { await page.close(); }
    }
    const { page, frame } = await openPage();
    try {
      const dialog = await openFirst(frame); await dialog.locator("[data-detail-edit]").click(); await dialog.locator("[data-field=summary]").fill("保留原来空备注的事件");
      await dialog.locator("[data-detail-save]").click(); await authorize(frame); await waitText(frame, "[data-detail-state]", "已保存并精确回读确认");
      const payload = await frame.evaluate(() => fixture.calls.find((call) => call.action === "business_save").payload.mutation.payload);
      assert.equal(Object.hasOwn(payload, "notes"), false); assert.equal(Object.hasOwn(payload, "score"), false);
      assert.equal(await frame.evaluate(() => fixture.records.event_records[0].body.notes), null);
    } finally { await page.close(); }
  });

  await runCase("journal-formal-period-readonly", async () => {
    for (const [dataset, view] of matrix.filter(([dataset]) => dataset.endsWith("_journals"))) {
      const { page, frame } = await openPage(view);
      try {
        const before = await frame.evaluate((dataset) => structuredClone(fixture.records[dataset][0].body), dataset);
        const dialog = await openFirst(frame); await dialog.locator("[data-detail-edit]").click();
        for (const field of ["period_start", "period_end"]) assert.equal(await dialog.locator(`[data-field=${field}]`).getAttribute("readonly"), "");
        // Even a DOM-side change to a readonly projection must not enter the candidate.
        await dialog.locator("[data-field=period_start]").evaluate((input) => { input.value = "2099-01-01"; });
        await dialog.locator("[data-field=title]").fill("仅修订正式记录的标题");
        await dialog.locator("[data-detail-save]").click(); await authorize(frame); await waitText(frame, "[data-detail-state]", "已保存并精确回读确认");
        const write = await frame.evaluate(() => fixture.calls.find((call) => call.action === "business_save").payload.mutation);
        assert.equal(write.payload.period_start, before.period_start); assert.equal(write.payload.period_end, before.period_end);
        assert.equal(Object.hasOwn(write.payload, "origin_run_id"), false);
      } finally { await page.close(); }
    }
    const { page, frame } = await openPage("xingshi-cognition-week");
    try {
      await frame.evaluate(() => { delete fixture.records.weekly_journals[0].body.origin_run_id; });
      const dialog = await openFirst(frame); await dialog.locator("[data-detail-edit]").click();
      assert.equal(await dialog.locator("[data-field=period_start]").getAttribute("readonly"), "");
      assert.equal(await dialog.locator("[data-field=period_end]").getAttribute("readonly"), "");
      assert.equal(await frame.evaluate(() => fixture.calls.filter((call) => call.action === "business_save").length), 0);
    } finally { await page.close(); }
  });

  await runCase("journal-manual-period-exact-update", async () => {
    for (const [dataset, view] of matrix.filter(([dataset]) => dataset.endsWith("_journals"))) {
      const { page, frame } = await openPage(view);
      try {
        await frame.evaluate((dataset) => { fixture.records[dataset][0].body.origin_run_id = null; }, dataset);
        const dialog = await openFirst(frame); await dialog.locator("[data-detail-edit]").click();
        assert.equal(await dialog.locator("[data-field=period_start]").getAttribute("readonly"), null);
        assert.equal(await dialog.locator("[data-field=period_end]").getAttribute("readonly"), null);
        await dialog.locator("[data-field=period_start]").fill("2026-11-02"); await dialog.locator("[data-field=period_end]").fill("2026-11-08");
        await dialog.locator("[data-detail-save]").click(); await authorize(frame); await waitText(frame, "[data-detail-state]", "已保存并精确回读确认");
        const write = await frame.evaluate(() => fixture.calls.find((call) => call.action === "business_save").payload.mutation);
        assert.equal(write.payload.period_start, "2026-11-02"); assert.equal(write.payload.period_end, "2026-11-08");
        assert.equal(write.expected_modified_at, "2026-11-02T10:00:01Z"); assert.equal(Object.hasOwn(write.payload, "origin_run_id"), false);
        assert.equal(await frame.evaluate((dataset) => fixture.records[dataset][0].body.origin_run_id, dataset), null);
      } finally { await page.close(); }
    }
  });

  await runCase("journal-editor-layout-capture", async () => {
    const { page, frame, errors } = await openPage("xingshi-cognition-month");
    try {
      const dialog = await openFirst(frame); await dialog.locator("[data-detail-edit]").click();
      const title = await dialog.locator("[data-field=title]").boundingBox();
      const start = await dialog.locator("[data-field=period_start]").boundingBox();
      const end = await dialog.locator("[data-field=period_end]").boundingBox();
      assert(title && start && end);
      assert(title.y + title.height < start.y);
      assert(Math.abs(start.y - end.y) <= 1);
      assert(title.width >= start.width + end.width);
      await page.screenshot({ path: path.join(output, "monthly-journal-editor-layout.png") });
      assert.deepEqual(errors, []);
    } finally { await page.close(); }
  });

  await runCase("fresh-version-capability-and-chunks", async () => {
    const { page, frame, errors } = await openPage();
    try {
      for (const corrupt of ["offset", "bytes", "capabilities"]) {
        await frame.evaluate((mode) => { fixture.corrupt = mode; fixture.chunkSize = 512; fixture.records.event_records[0].body.notes = "带有完整中文和长正文的记录。".repeat(400); }, corrupt);
        await frame.locator("[data-record-detail]").first().click();
        await waitText(frame, "[data-detail-body]", "未能读取完整记录");
        assert.equal(await frame.locator("[data-detail-edit]").isVisible(), false);
        await frame.locator("[data-detail-close]").click();
      }
      await frame.evaluate(() => { fixture.corrupt = ""; });
      const valid = await openFirst(frame);
      assert((await valid.innerText()).includes("带有完整中文和长正文的记录"));
      await valid.locator("[data-detail-close]").click();
      await frame.evaluate(() => { fixture.corrupt = ""; fixture.records.event_records[0].modified_at = "2026-11-02T10:00:02Z"; });
      await frame.locator("[data-record-detail]").first().click();
      await waitText(frame, "[data-detail-body]", "business_record_not_found");
      await frame.locator("[data-detail-close]").click();
      assert.equal(await frame.evaluate(() => fixture.calls.filter((call) => call.action === "business_save").length), 0);
      assert.deepEqual(errors, []);
    } finally { await page.close(); }
  });

  await runCase("unknown-capability-and-restore-error-readonly", async () => {
    const { page, frame } = await openPage();
    try {
      for (const mode of ["missing", "future", "restore_error"]) {
        await frame.evaluate((value) => { fixture.capMode = value === "restore_error" ? "normal" : value; if (value === "restore_error") fixture.records.event_records[0].body.restore_error = { kind: "owner_recovery_required" }; }, mode);
        await frame.locator("[data-refresh-now]").click();
        await frame.waitForFunction(() => document.querySelector("[data-record-select]")?.disabled === true);
        const dialog = await openFirst(frame);
        assert.equal(await dialog.locator("[data-detail-edit]").isDisabled(), true);
        assert.equal(await dialog.locator("[data-detail-remove]").isDisabled(), true);
        await dialog.locator("[data-detail-close]").click();
      }
      assert.equal(await frame.evaluate(() => fixture.calls.filter((call) => call.action === "business_save").length), 0);
    } finally { await page.close(); }
  });

  await runCase("actor-hint-failure-cancel-and-scope", async () => {
    const { page, frame } = await openPage();
    try {
      const dialog = await openFirst(frame);
      await dialog.locator("[data-detail-edit]").click(); await dialog.locator("[data-field=summary]").fill("未保存的人工草稿");
      for (const mode of ["missing", "not_ready", "failure"]) {
        await frame.evaluate((value) => { fixture.currentActor = value === "missing" ? null : "PID_current_core"; fixture.reauthAvailable = value !== "not_ready"; fixture.hintFailure = value === "failure"; }, mode);
        await dialog.locator("[data-detail-save]").click();
        await waitText(frame, "[data-save-state]", "不能准备超限验证");
        assert.equal(await frame.locator("[data-save-confirm]").isDisabled(), true);
        await frame.locator("[data-save-cancel]").click();
        await waitText(frame, "[data-detail-state]", "已取消验证");
      }
      await frame.evaluate(() => { fixture.currentActor = "PID_current_core"; fixture.reauthAvailable = true; fixture.hintFailure = false; });
      await dialog.locator("[data-detail-save]").click();
      await frame.waitForFunction(() => !document.querySelector("[data-save-confirm]")?.disabled);
      await frame.locator("[data-save-confirm]").click(); await waitText(frame, "[data-save-state]", "请填写密码");
      await page.screenshot({ path: path.join(output, "protected-actor-password.png") });
      await frame.evaluate(() => { xingshiFormalDisplayScope = { ...xingshiFormalDisplayScope, identity_epoch: 2 }; window.dispatchEvent(new Event("xingshi-formal-display-scope")); });
      await frame.locator(".xingshiProtectedSave").waitFor({ state: "detached" });
      await waitText(frame, "[data-detail-state]", "已取消验证");
      await dialog.locator("[data-detail-save]").click(); await waitText(frame, "[data-detail-state]", "身份或来源已变化");
      assert.equal(await dialog.locator("[data-field=summary]").inputValue(), "未保存的人工草稿");
      assert.equal(await frame.evaluate(() => fixture.calls.filter((call) => call.action === "business_save").length), 0);
    } finally { await page.close(); }
  });

  await runCase("fresh-body-compare-and-known-password-rejection", async () => {
    const { page, frame } = await openPage();
    try {
      const dialog = await openFirst(frame);
      await dialog.locator("[data-detail-edit]").click(); await dialog.locator("[data-field=summary]").fill("应保留的修改");
      await frame.evaluate(() => { fixture.beforeHint = () => { fixture.records.event_records[0].body.notes = "同token关联正文发生变化"; }; });
      await dialog.locator("[data-detail-save]").click(); await authorize(frame);
      await waitText(frame, "[data-detail-state]", "记录或操作能力在验证期间发生变化");
      assert.equal(await frame.evaluate(() => fixture.calls.filter((call) => call.action === "business_save").length), 0);
      assert.equal(await dialog.locator("[data-field=summary]").inputValue(), "应保留的修改");
    } finally { await page.close(); }
    const other = await openPage();
    try {
      const dialog = await openFirst(other.frame); await dialog.locator("[data-detail-edit]").click();
      await dialog.locator("[data-field=summary]").fill("密码失败后保留草稿");
      await dialog.locator("[data-detail-save]").click(); await authorize(other.frame, "wrong-password");
      await waitText(other.frame, "[data-detail-state]", "reauth_failed");
      assert.equal(await dialog.locator("[data-detail-save]").isDisabled(), false);
      await dialog.locator("[data-detail-save]").click(); await authorize(other.frame);
      await waitText(other.frame, "[data-detail-state]", "已保存并精确回读确认");
      const writes = await other.frame.evaluate(() => fixture.calls.filter((call) => call.action === "business_save"));
      assert.equal(writes.length, 2); assert.notEqual(writes[0].payload.mutation_id, writes[1].payload.mutation_id);
    } finally { await other.page.close(); }
  });

  await runCase("explicit-batch-partial-and-no-unknown-retry", async () => {
    const { page, frame } = await openPage();
    try {
      await frame.evaluate(() => { fixture.failures = { "event-b": "reject", "event-c": "timeout_after" }; });
      for (let index = 0; index < 4; index++) await frame.locator(`[data-record-select="${index}"]`).check();
      await frame.locator("#xingshiBatchRemove").click(); await frame.locator("[data-batch-start]").click();
      for (let index = 0; index < 3; index++) await authorize(frame);
      await waitText(frame, "[data-batch-state]", "已确认 1 条，未执行 1 条，结果未确认 1 条，已取消 0 条，未处理 1 条");
      const writes = await frame.evaluate(() => fixture.calls.filter((call) => call.action === "business_save"));
      assert.deepEqual(writes.map((call) => call.payload.mutation.record_id), ["event-a", "event-b", "event-c"]);
      assert.equal(new Set(writes.map((call) => call.payload.mutation_id)).size, 3);
      assert(writes.every((call) => call.payload.mutation.payload === null && call.payload.mutation.action === "delete"));
      assert.equal(await frame.locator("[data-batch-start]").isDisabled(), true);
      await page.screenshot({ path: path.join(output, "batch-partial-results.png") });
      await frame.locator("[data-batch-close]").click();
      assert.equal(await frame.evaluate(() => fixture.records.event_records.some((row) => row.record_id === "event-d")), true);
    } finally { await page.close(); }
    const other = await openPage();
    try {
      const dialog = await openFirst(other.frame); await dialog.locator("[data-detail-edit]").click(); await dialog.locator("[data-field=summary]").fill("回执丢失后的候选");
      await other.frame.evaluate(() => { fixture.failures["event-a"] = "timeout_after"; });
      await dialog.locator("[data-detail-save]").click(); await authorize(other.frame);
      await waitText(other.frame, "[data-detail-state]", "提交结果未确认");
      assert.equal(await dialog.locator("[data-detail-save]").isDisabled(), true);
      await dialog.locator("[data-detail-close]").click(); await other.frame.locator("[data-detail-discard]").click();
      const reopened = await openFirst(other.frame);
      await waitText(other.frame, "[data-detail-state]", "尚未确认的候选");
      assert.equal(await reopened.locator("[data-detail-edit]").isDisabled(), true);
      assert.equal(await other.frame.evaluate(() => fixture.calls.filter((call) => call.action === "business_save").length), 1);
    } finally { await other.page.close(); }
  });

  await runCase("batch-cancel-and-live-organizer-lock", async () => {
    const { page, frame } = await openPage();
    try {
      await frame.locator('[data-record-select="0"]').check(); await frame.locator('[data-record-select="1"]').check();
      await frame.locator("#xingshiBatchRemove").click(); await frame.locator("[data-batch-start]").click();
      await frame.locator("[data-save-cancel]").click(); await waitText(frame, "[data-batch-state]", "已取消 1 条，未处理 1 条");
      await frame.locator("[data-batch-close]").click();
      const dialog = await openFirst(frame); await dialog.locator("[data-detail-edit]").click();
      await dialog.locator("[data-field=summary]").fill("整理期间保留草稿");
      await frame.evaluate(async () => { fixture.accessState = "locked"; await xingshiExternalAccess.observe(); });
      assert.equal(await dialog.locator("[data-detail-save]").isDisabled(), true);
      assert.equal(await dialog.locator("[data-field=summary]").isDisabled(), true);
      assert.equal(await dialog.locator("[data-detail-close]").isDisabled(), false);
      await frame.evaluate(async () => { fixture.accessState = "available"; fixture.accessToken = "after-organizer"; await xingshiExternalAccess.observe(); });
      assert.equal(await dialog.locator("[data-field=summary]").inputValue(), "整理期间保留草稿");
      assert.equal(await dialog.locator("[data-detail-save]").isDisabled(), false);
      await dialog.locator("[data-detail-save]").click();
      await frame.waitForFunction(() => document.querySelector("[data-save-confirm]")?.disabled === false);
      await frame.evaluate(async () => { fixture.accessState = "locked"; await xingshiExternalAccess.observe(); });
      assert.equal(await frame.locator("[data-save-confirm]").isDisabled(), true);
      await frame.locator("[data-save-cancel]").click();
      assert.equal(await frame.evaluate(() => fixture.calls.filter((call) => call.action === "business_save").length), 0);
    } finally { await page.close(); }
  });

  await runCase("cognition-retire-and-person-note-clear", async () => {
    const first = await openPage("xingshi-cognition-long");
    try {
      await first.frame.locator("[data-record-select]").check(); await first.frame.locator("#xingshiBatchRemove").click(); await first.frame.locator("[data-batch-start]").click(); await authorize(first.frame);
      await waitText(first.frame, "[data-batch-state]", "已确认 1 条");
      assert.equal(await first.frame.evaluate(() => fixture.calls.find((call) => call.action === "business_save").payload.mutation.action), "retire");
    } finally { await first.page.close(); }
    const second = await openPage("xingshi-social-people");
    try {
      const dialog = await openFirst(second.frame); await dialog.locator("[data-detail-edit]").click(); await dialog.locator("[data-field=temporary_notes]").fill("");
      await dialog.locator("[data-detail-save]").click(); await authorize(second.frame); await waitText(second.frame, "[data-detail-state]", "已保存并精确回读确认");
      const payload = await second.frame.evaluate(() => fixture.calls.find((call) => call.action === "business_save").payload.mutation.payload);
      assert.equal(payload.clear_temporary_notes, true); assert.equal(Object.hasOwn(payload, "temporary_notes"), false);
    } finally { await second.page.close(); }
  });

  await runCase("organization-membership-org-cas-and-no-cascade", async () => {
    const { page, frame } = await openPage("xingshi-social-relationships");
    try {
      const dialog = await openFirst(frame);
      assert.equal(await dialog.locator("[data-detail-remove]").isDisabled(), true);
      await frame.locator("[data-member-edit]").click();
      await frame.locator("[data-member-notes]").fill(""); await frame.locator("[data-member-save]").click();
      await waitText(frame, "[data-member-state]", "不支持清空此字段");
      assert.equal(await frame.locator(".xingshiProtectedSave").count(), 0);
      await frame.locator("[data-member-notes]").fill("新关联备注"); await frame.locator("[data-member-save]").click(); await authorize(frame);
      await waitText(frame, "[data-detail-state]", "成员关联已保存并精确回读确认");
      await frame.locator("[data-member-edit]").click(); await frame.locator("[data-member-detach]").click(); await authorize(frame);
      await waitText(frame, "[data-detail-state]", "成员关联已保存并精确回读确认");
      const writes = await frame.evaluate(() => fixture.calls.filter((call) => call.action === "business_save"));
      assert.deepEqual(writes.map((call) => call.payload.mutation.action), ["membership_update", "membership_detach"]);
      assert(writes.every((call) => call.payload.mutation.record_id === "organization-a" && call.payload.mutation.person_id === null));
      assert.notEqual(writes[0].payload.mutation.expected_modified_at, writes[1].payload.mutation.expected_modified_at);
      assert.deepEqual(writes[1].payload.mutation.payload, { person_record_id: "person-a" });
      assert.equal(await frame.evaluate(() => fixture.records.relationship_records.length), 1);
      assert.equal(await dialog.locator("[data-detail-remove]").isDisabled(), false);
    } finally { await page.close(); }
  });

  await runCase("new-record-real-source-picker", async () => {
    const { page, frame } = await openPage();
    try {
      await frame.locator("#xingshiAddRecord").click();
      await frame.locator("[data-field=summary]").fill("有明确来源的新事件"); await frame.locator("[data-field=occurred_week]").fill("2026-W45");
      await frame.locator("[data-pick-source]").click(); await frame.locator("[data-picker-index]").check(); await frame.locator("[data-picker-use]").click();
      await frame.locator("[data-detail-save]").click(); await authorize(frame); await waitText(frame, "[data-detail-state]", "已保存并精确回读确认");
      const mutation = await frame.evaluate(() => fixture.calls.find((call) => call.action === "business_save").payload.mutation);
      assert.equal(mutation.action, "create"); assert.equal(mutation.record_id, null); assert.equal(mutation.expected_modified_at, null);
      assert.deepEqual(mutation.source_refs, ["20260827-010203004+0800-000000001A"]);
      assert.equal(mutation.payload.notes, null); assert.equal(mutation.payload.score, null);
    } finally { await page.close(); }
  });

  await runCase("active-notebook-modal-fresh-version-and-readback", async () => {
    const { page, frame, errors } = await openPage("xingshi-notes", { width: 390, height: 720 });
    try {
      assert.equal(await frame.locator(".xingshiSummaryTable textarea").count(), 0);
      assert.equal(await frame.locator("[data-note-open]").count(), 6);
      await frame.locator("[data-note-open]").last().click();
      await frame.locator("[data-note-content]").fill(" 完成核对后的平静 "); await frame.locator("[data-note-reason]").fill(" 人工确认原因 ");
      await inBounds(frame.locator(".xingshiRecordDialog[open]"), 390, 720);
      await page.screenshot({ path: path.join(output, "active-notebook-editor-390.png") });
      await frame.locator("[data-note-save]").click(); await authorize(frame); await waitText(frame, "[data-note-state]", "已保存并回读确认");
      assert.equal(await frame.locator("[data-note-content]").inputValue(), "完成核对后的平静");
      assert.equal(await frame.locator("[data-note-reason]").inputValue(), "人工确认原因");
      assert((await frame.locator("[data-note-metadata]").innerText()).includes("2"));
      assert.equal(await frame.evaluate(() => fixture.calls.filter((call) => call.action === "notebook_read").length), 2);
      assert.deepEqual(errors, []);
    } finally { await page.close(); }
  });

  await runCase("formal-memory-both-views-and-seven-zones", async () => {
    const { page, frame, errors } = await openPage("xingshi-memory-formal");
    try {
      await frame.getByRole("tab", { name: "全量记忆" }).click();
      await frame.getByRole("tab", { name: "对话记忆" }).click();
      await frame.locator("[data-memory-index]").click(); await frame.locator("[data-x-memory-type]").waitFor();
      const dialog = frame.locator(".formalMemoryDialog[open]");
      for (const label of ["固定标识", "路径", "来源身份", "正文分块", "关系", "状态报告"]) assert((await dialog.innerText()).includes(label));
      assert.equal(await dialog.locator("[data-x-memory-type]").count(), 1);
      assert.equal(await dialog.locator("[data-memory-update]").isDisabled(), false);
      await page.screenshot({ path: path.join(output, "formal-memory-seven-zones-desktop.png") });
      await page.setViewportSize({ width: 390, height: 720 }); await inBounds(dialog, 390, 720);
      assert.equal(await frame.evaluate(() => fixture.calls.filter((call) => ["business_save", "memory_maintain"].includes(call.action)).length), 0);
      assert.deepEqual(errors, []);
    } finally { await page.close(); }
  });

  await runCase("governance-remains-with-existing-owner", async () => {
    for (const view of ["xingshi-social-permissions", "xingshi-social-members", "xingshi-social-admins", "xingshi-social-governance"]) {
      const { page, frame } = await openPage(view);
      try { assert.equal(await frame.evaluate(() => fixture.governanceDelegated), true); assert.equal(await frame.evaluate(() => fixture.calls.filter((call) => call.action.startsWith("business_")).length), 0); }
      finally { await page.close(); }
    }
  });
} finally {
  await browser.close(); await new Promise((resolve) => server.close(resolve));
  await writeFile(path.join(output, "report.json"), JSON.stringify({ schema_version: 1, evidence: "isolated actual native-ui components, sampled host DTOs; no PostgreSQL/native password/real app/model/A writes", results }, null, 2));
}
process.stdout.write(`${results.filter((item) => item.passed).length} passed, ${results.filter((item) => !item.passed).length} failed; ${output}\n`);
if (results.some((item) => !item.passed)) process.exitCode = 1;
