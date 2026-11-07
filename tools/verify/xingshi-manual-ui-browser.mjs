import assert from "node:assert/strict";
import { mkdir, readFile, writeFile } from "node:fs/promises";
import { createRequire } from "node:module";
import { resolve } from "node:path";
import { root } from "../frontend/config.mjs";

const require = createRequire(import.meta.url);
const { chromium } = require(process.env.YICHEN_PLAYWRIGHT_PACKAGE ?? "playwright");
const uiRoot = resolve(root, "core/beichen_hub/native_ui");
const output = resolve(root, process.env.YICHEN_XINGSHI_MANUAL_VISUAL_OUTPUT ?? ".tmp/xingshi-manual-ui");
const modes = process.env.YICHEN_XINGSHI_MANUAL_VISUAL_MODES?.split(",")
  ?? ["eligibility", "reading_failure", "progress", "first_memory"];
assert.ok(modes.length > 0 && modes.every(mode => ["eligibility", "reading_failure", "progress", "first_memory"].includes(mode)));
const progressPhases = [
  ["xingshi.formal.daily_event", "整理事件"],
  ["xingshi.formal.daily_cognition_and_temporary_knowledge", "整理认知与临时知识"],
  ["xingshi.formal.daily_relationship_and_organization", "整理关系与组织"],
  ["xingshi.formal.weekly_journal_write", "填写周记"],
  ["xingshi.formal.monthly_journal_write", "填写月记"],
  ["xingshi.formal.yearly_journal_write", "填写年记"],
];
const source = await readFile(resolve(uiRoot, "xingshi-manual.js"), "utf8");
const fixture = await readFile(resolve(root, "tests/fixtures/xingshi_manual_ui_fixture.js"), "utf8");
const styles = [];
for (const name of ["shell.css", "components.css", "xingshi.css", "responsive.css", "v3.css", "xingshi-manual.css"]) {
  styles.push(await readFile(resolve(uiRoot, name), "utf8"));
}
const browser = await chromium.launch({ headless: true,
  ...(process.env.YICHEN_CHROMIUM_PATH ? { executablePath: process.env.YICHEN_CHROMIUM_PATH } : {}),
});
const receipts = [];
try {
  await mkdir(output, { recursive: true });
  for (const mode of modes) {
    for (const width of [1280, 760]) {
      const page = await browser.newPage({ viewport: { width, height: 900 } });
      const errors = [];
      page.on("pageerror", error => errors.push(error.message));
      await page.route("**/*", route => route.abort());
      await page.setContent('<iframe id="fixture" title="Isolated native UI fixture" style="border:0;width:100%;display:block" srcdoc="<main><div id=app></div></main>"></iframe>');
      await page.addStyleTag({ content: "html,body{margin:0;}" });
      const frame = page.frames().find(candidate => candidate.parentFrame());
      assert.ok(frame);
      await frame.addStyleTag({ content: styles.join("\n") });
      await frame.addScriptTag({ content: `${fixture}
        const app=document.getElementById('app'),embedded=true;
        const byId=id=>document.getElementById(id);
        const escapeHtml=value=>String(value??'').replace(/[&<>"]/g,ch=>({'&':'&amp;','<':'&lt;','>':'&gt;','"':'&quot;'})[ch]);
        const refreshToolbarMarkup=()=>'<button id="fixtureRefresh" class="secondary">刷新状态</button>';
        const v3Href=view=>'#'+view;
        const mountV3PageFrame=()=>{};
        const createRefreshController=options=>({bind(){document.getElementById('fixtureRefresh').onclick=()=>options.refresh()}});
        const renderXingshiDesktopHostRequired=()=>{throw new Error('unexpected missing desktop')};
        const xingshiFormalDisplayScope={person_id:'fixture-owner',personal_workspace_id:'fixture-workspace',identity_epoch:1,worker_generation:1};
        const xingshiFormalWaitForReady=async()=> 'fixture';
        window.fixture=createXingshiManualFixture(${JSON.stringify(["progress", "first_memory"].includes(mode) ? "all_ready" : mode)});
        if (${JSON.stringify(mode)} === 'first_memory') {
          Object.assign(window.fixture.tasks[3],{can_start:false,disabled_reason:'no_memory_yet',earliest_available_at_unix_ms:null});
          Object.assign(window.fixture.tasks[4],{can_start:false,disabled_reason:'before_first_memory_period',
            earliest_available_at_unix_ms:Date.parse('2026-11-01T00:00:00+08:00')});
        }
        if (${JSON.stringify(mode)} === 'progress') {
          const phases=${JSON.stringify(progressPhases)};
          phases.forEach(([phase],index)=>{
            const state=index===4?'failed':index===1?'queued':'running';
            const run={...window.fixture.makeRun(index,state),phase,
              phase_state:index===4?'failed':index===1?'pending':'running',
              phase_attempt:index===4?3:index===1?2:1,phase_max_attempts:3,
              created_at_unix_ms:window.fixture.now-60000,
              phase_started_at_unix_ms:index===1?null:window.fixture.now-40000,
              updated_at_unix_ms:window.fixture.now-1000,
              retry_at_unix_ms:index===1?window.fixture.now+3000:null,
              error_code:index===4?'xingshi.formal.analysis_failed':null,
              error_cause_code:index===4?'HUB-AGENT-TOOL-FAILURE-LIMIT':null};
            Object.assign(window.fixture.tasks[index],{active_run:run.in_flight?run:null,last_attempt:run,
              can_start:!run.in_flight,disabled_reason:run.in_flight?'in_flight':null});
          });
          const original=window.fixture.hostRequest;
          window.fixture.hostRequest=(action,payload)=>{
            if(action==='manual_status'&&payload.run_id==='xrun_fixture_2') {
              window.fixture.calls.push({action,payload:structuredClone(payload)});
              return Promise.reject(new Error('fixture_observation_unavailable'));
            }
            return original(action,payload);
          };
        }
        const xingshiFormalHostRequest=(action,payload)=>window.fixture.hostRequest(action,payload);
        ${source}
        loadXingshiManualOverview().then(()=>{window.fixtureReady=true});
      ` });
      await frame.waitForFunction(() => window.fixtureReady === true);
      assert.equal(await frame.locator(".xingshiManualRow").count(), 6);
      assert.equal(await frame.locator('[data-manual-start="monthly_backup"]').count(), 1);
      if (mode === "eligibility") {
        assert.ok((await frame.locator(".xingshiManualIdentity").allTextContents()).some(text => text.includes("回顾2025年")));
        assert.equal(await frame.locator('[data-manual-start="daily_event"]').isEnabled(), true);
        assert.equal(await frame.locator('[data-manual-start="daily_cognition_and_temporary_knowledge"]').isDisabled(), true);
        assert.equal(await frame.locator('[data-manual-start="daily_relationship_and_organization"]').isEnabled(), true);
        assert.equal(await frame.locator('[data-manual-start="daily_relationship_and_organization"]').textContent(), "取消整理");
        assert.equal(await frame.locator('[data-manual-start="weekly_journal"]').isDisabled(), true);
        assert.equal(await frame.locator('[data-manual-start="monthly_backup"]').isEnabled(), true);
      } else if (mode === "reading_failure") {
        assert.equal(await frame.locator("[data-manual-start]:enabled").count(), 0);
      } else if (mode === "first_memory") {
        assert.equal(await frame.locator('[data-manual-start="weekly_journal"]').isDisabled(), true);
        assert.equal(await frame.locator('[data-manual-start="monthly_journal"]').isDisabled(), true);
        assert.equal(await frame.locator('[data-manual-start="yearly_journal"]').isEnabled(), true);
        assert.equal(await frame.locator('[data-manual-start="daily_event"]').isEnabled(), true);
        assert.ok((await frame.locator('[data-manual-row="weekly_journal"]').textContent()).includes("尚无记忆"));
        assert.ok((await frame.locator('[data-manual-row="monthly_journal"]').textContent()).includes("起可整理首期月记"));
      } else {
        await frame.waitForFunction(() => document.querySelector(
          '[data-manual-row="daily_relationship_and_organization"] [data-manual-run-state="observation_unavailable"]')
          && window.fixture.calls.filter(call => call.action === "manual_status" && call.payload.run_id).length === 5);
        await frame.evaluate(() => window.dispatchEvent(new Event("pagehide")));
        for (const [index, [, label]] of progressPhases.entries()) {
          const row = frame.locator(".xingshiManualRow").nth(index);
          assert.ok((await row.locator(".xingshiManualRunMeta").textContent()).includes(label));
          if (index !== 4) {
            assert.equal(await row.locator(".xingshiManualStart").isEnabled(), true);
            assert.equal(await row.locator(".xingshiManualStart").textContent(), "取消整理");
          }
        }
        const retry = frame.locator('[data-manual-row="daily_cognition_and_temporary_knowledge"]');
        assert.equal(await retry.locator(".xingshiManualRun").getAttribute("data-manual-run-state"), "retrying");
        assert.equal(await retry.locator(".xingshiManualRunStatus").textContent(), "等待重试");
        assert.ok((await retry.locator(".xingshiManualRunMeta").textContent()).includes("2 / 3 次"));
        assert.ok((await retry.locator(".xingshiManualRunMeta").textContent()).includes("重试安排"));
        const unavailable = frame.locator('[data-manual-row="daily_relationship_and_organization"]');
        assert.equal(await unavailable.locator(".xingshiManualRunStatus").textContent(), "正在整理关系与组织");
        assert.ok((await unavailable.locator(".xingshiManualObservation").textContent()).includes("保留上次已确认状态"));
        const failed = frame.locator('[data-manual-row="monthly_journal"]');
        assert.ok((await failed.locator(".xingshiManualRunStatus").textContent()).includes("工具调用连续失败"));
        assert.equal((await failed.locator(".xingshiManualRunStatus").textContent()).includes("HUB-AGENT"), false);
        await failed.locator(".xingshiManualRunDetails").evaluate(detail => { detail.open = true; });
        assert.ok((await failed.locator(".xingshiManualRunDetails").textContent()).includes("HUB-AGENT-TOOL-FAILURE-LIMIT"));
        assert.equal(await frame.locator("progress").count(), 0);
      }
      const observation = await frame.evaluate(() => ({
        overview_reads: window.fixture.calls.filter(call => call.action === "manual_status" && !call.payload.run_id).length,
        run_reads: window.fixture.calls.filter(call => call.action === "manual_status" && call.payload.run_id).length,
        execution_commands: window.fixture.calls.filter(call => !["manual_status", "settings_get", "health"].includes(call.action)),
      }));
      assert.deepEqual(observation.execution_commands, []);
      if (mode === "progress") {
        assert.equal(observation.overview_reads, 1);
        assert.equal(observation.run_reads, 5, "one existing bounded probe per active run, no extra validation reads");
      }
      const layout = await frame.evaluate(() => {
        const elements = [...document.querySelectorAll(".xingshiManualRow, .xingshiManualIdentity h4, .xingshiManualStart, .xingshiManualRun, .xingshiManualRunMeta, .xingshiManualRunDetails dd")];
        const overflow = elements.filter(element => element.scrollWidth > element.clientWidth + 1).map(element => element.className || element.tagName);
        const overlap = [...document.querySelectorAll(".xingshiManualRow")].filter(row => {
          const button = row.querySelector("button").getBoundingClientRect();
          return [...row.querySelectorAll(".xingshiManualIdentity,.xingshiManualState")].some(element => {
            const box = element.getBoundingClientRect();
            return Math.min(button.right, box.right) - Math.max(button.left, box.left) > 1
              && Math.min(button.bottom, box.bottom) - Math.max(button.top, box.top) > 1;
          });
        }).length;
        return { overflow, overlap, documentOverflow: document.documentElement.scrollWidth > document.documentElement.clientWidth + 1,
          height: document.documentElement.scrollHeight };
      });
      assert.deepEqual(layout.overflow, []);
      assert.equal(layout.overlap, 0);
      assert.equal(layout.documentOverflow, false);
      await page.locator("#fixture").evaluate((iframe, height) => { iframe.style.height = `${height}px`; }, layout.height);
      const screenshot = resolve(output, `${mode}-${width}.png`);
      await page.screenshot({ path: screenshot, fullPage: true });
      await frame.evaluate(() => window.dispatchEvent(new Event("pagehide")));
      assert.deepEqual(errors, []);
      receipts.push({ mode, width, screenshot, rows: 6, backup_entries: 1, observation, layout });
      await page.close();
    }
  }
  await writeFile(resolve(output, "receipt.json"), JSON.stringify({ fixture_only: true, paid_model_calls: 0,
    external_network: "blocked", captures: receipts }, null, 2));
  console.log(`PASS: isolated native markup and CSS; modes=${modes.join(",")}; 1280/760 layouts; no execution commands or external network.`);
} finally {
  await browser.close();
}
