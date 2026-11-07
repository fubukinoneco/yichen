import assert from 'node:assert/strict';
import { readFile } from 'node:fs/promises';
import { resolve, join } from 'node:path';
import { pathToFileURL } from 'node:url';

const root = resolve(import.meta.dirname, '../..');
const modulePath = process.env.PLAYWRIGHT_MODULE || join(process.env.USERPROFILE,
  '.cache/codex-runtimes/codex-primary-runtime/dependencies/node/node_modules/playwright/index.mjs');
const { chromium } = await import(pathToFileURL(modulePath).href);
const browser = await chromium.launch({
  executablePath: process.env.YICHEN_TEST_BROWSER_EXECUTABLE || 'C:/Program Files/Google/Chrome/Application/chrome.exe',
  headless: true,
});
try {
  const page = await browser.newPage();
  const errors = [];
  page.on('pageerror', error => errors.push(error.message));
  await page.setContent('<main id="editor"></main>');
  await page.addScriptTag({ content: await readFile(join(root, 'core/beichen_hub/native_ui/model-local-speech.js'), 'utf8') });
  await page.evaluate(() => {
    window.byId = id => document.getElementById(id);
    window.escapeHtml = value => String(value ?? '').replace(/[&<>"']/g,
      c => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' })[c]);
    window.jsonBody = value => value;
    let saved = { channel_id: 'gpt_sovits_minimal', enabled: false,
      options: { voice: 'missing-voice', mode: 'cpu_fp32' }, local_voice_catalog: [] };
    window.calls = [];
    window.api = async (url, body) => {
      calls.push({ url, write: Boolean(body) });
      if (url === '/api/llm/channels') {
        if (body) saved = structuredClone(body);
        return { channels: [structuredClone(saved)], runtime: { channels: {
          gpt_sovits_minimal: { status: 'runtime_missing' },
        } } };
      }
      if (url === '/api/llm/sovits/imports' && !body) return {
        capabilities: { native_pair: { available: false, code: 'model.inference_runtime_missing' } }, tasks: [],
      };
      throw new Error('Unexpected request: ' + url);
    };
    createLocalSpeechEditors({ channels: { runtime: {} } }, () => {})
      .renderSovitsEditor(byId('editor'), saved);
  });
  await page.locator('#sovitsPreparePanel > summary').click();
  await page.waitForFunction(() => document.getElementById('sovitsPrepareAvailability').textContent.includes('推理环境未安装'));
  for (const [id, name] of [['sovitsGptFile', 'draft.ckpt'], ['sovitsWeightFile', 'draft.pth'], ['sovitsImportReferenceFile', 'draft.wav']]) {
    await page.locator(`#${id}`).setInputFiles({ name, mimeType: 'application/octet-stream', buffer: Buffer.from('synthetic') });
  }
  await page.evaluate(() => {
    window.originalInputs = ['sovitsGptFile', 'sovitsWeightFile', 'sovitsImportReferenceFile'].map(byId);
    byId('sovitsImportReferenceText').value = 'Pending reference';
    byId('sovits-speed').value = '1.25';
  });
  for (const action of ['sovitsRefresh', 'sovitsSave']) {
    await page.evaluate(async id => { await document.getElementById(id).onclick(); }, action);
    const result = await page.evaluate(() => ({
      sameInputs: originalInputs.every(input => input === byId(input.id)),
      files: originalInputs.map(input => input.files[0]?.name),
      reference: byId('sovitsImportReferenceText').value,
      speed: byId('sovits-speed').value,
      open: byId('sovitsPreparePanel').open,
      blocked: byId('sovitsPrepareStart').disabled,
      pending: byId('sovitsPendingFilesState').textContent,
      imports: calls.filter(call => call.url.includes('/imports') && call.write).length,
    }));
    assert.equal(result.sameInputs, true);
    assert.deepEqual(result.files, ['draft.ckpt', 'draft.pth', 'draft.wav']);
    assert.equal(result.reference, 'Pending reference');
    assert.equal(result.speed, '1.25');
    assert.equal(result.open, true);
    assert.equal(result.blocked, true);
    assert.match(result.pending, /尚未导入/);
    assert.equal(result.imports, 0);
  }
  assert.deepEqual(errors, []);
  console.log('SoVITS Chrome: refresh/save preserve actual File inputs and drafts; missing runtime prevents import.');
} finally {
  await browser.close();
}
