from pathlib import Path
import json
import subprocess

from core.beichen_hub import native_frontend


def test_forge_defaults_to_basic_persona_and_preserves_legacy_links(tmp_path: Path) -> None:
    source = Path(native_frontend.__file__).with_name("native_ui").joinpath(
        "navigation.js"
    ).read_text(encoding="utf-8")
    primitives = Path(native_frontend.__file__).with_name("native_ui").joinpath(
        "settings-primitives.js"
    ).read_text(encoding="utf-8")
    harness = tmp_path / "persona-navigation.cjs"
    harness.write_text(
        "const navigationSource=" + json.dumps(primitives + "\n" + source) + ";\n" + r"""
const assert = require('node:assert/strict');
const vm = require('node:vm');
for (const view of ['', 'persona-main', 'persona-work-state', 'persona-prompts']) {
  const header = {remove() {}};
  const context = {
    URLSearchParams, path: '/hub', embedded: true, accessToken: 'test token',
    location: {search: view ? '?v3=' + view : '', assign() {throw Error('unexpected reload');}},
    document: {querySelector: () => header, body: {classList: {add() {}}}},
    escapeHtml: value => String(value),
  };
  vm.createContext(context);
  const result = vm.runInContext(navigationSource + `
    initV3Navigation();
    ({view:v3View, category:v3Category(), forge:v3Sections.forge,
      oldWork:v3Href('persona-work-state'), oldPrompt:v3Href('persona-prompts'), directory:v3DirectoryMarkup('forge')});
  `, context);
  assert.equal(result.view, 'persona-main');
  assert.equal(result.category, 'forge');
  assert.equal(result.forge.defaultView, 'persona-main');
  assert.deepEqual(Array.from(result.forge.groups[0].items, item => Array.from(item)), [
    ['persona-main', '基础人格', 3], ['persona-runtime', '运行参数', 3],
    ['persona-memes', '表情包库', 3],
  ]);
  const target = '/hub?v3=persona-main#access_token=test%20token';
  assert.equal(result.oldWork, target);
  assert.equal(result.oldPrompt, target);
  assert.ok(result.directory.includes('href="' + target + '" class="settings-nav-item" data-settings-view="persona-main" aria-current="page"'));
}
""",
        encoding="utf-8",
    )
    result = subprocess.run(["node", str(harness)], capture_output=True, text=True)
    assert result.returncode == 0, result.stdout + result.stderr


def test_v3_frame_precedes_data_and_keeps_loader_refresh_and_error_ownership(
    tmp_path: Path,
) -> None:
    root = Path(native_frontend.__file__).with_name("native_ui")
    sources = {
        name: (root / name).read_text(encoding="utf-8")
        for name in ("settings-primitives.js", "navigation.js", "pagination.js", "bootstrap.js")
    }
    harness = tmp_path / "v3-frame-lifecycle.cjs"
    harness.write_text(
        "const sources=" + json.dumps(sources) + ";\n" + r"""
const assert = require('node:assert/strict');
const vm = require('node:vm');
class Element extends EventTarget {
  constructor(tagName) {
    super();
    this.tagName = tagName;
    this.children = [];
    this.parentElement = null;
    this.className = '';
    this.attributes = {};
    this.dataset = {};
    this.classList = {
      contains: value => this.className.split(/\s+/).includes(value),
      add: (...values) => {
        this.className = [...new Set([...this.className.split(/\s+/).filter(Boolean), ...values])].join(' ');
      },
      toggle: (value, force) => {
        const enabled = force === undefined ? !this.classList.contains(value) : force;
        this.className = this.className.split(/\s+/).filter(item => item && item !== value).join(' ');
        if (enabled) this.classList.add(value);
        return enabled;
      },
    };
  }
  remove() {
    if (!this.parentElement) return;
    const parent = this.parentElement;
    parent.children.splice(parent.children.indexOf(this), 1);
    this.parentElement = null;
  }
  append(...nodes) {
    for (const node of nodes) {
      node.remove();
      this.children.push(node);
      node.parentElement = this;
    }
  }
  replaceChild(next, previous) {
    const index = this.children.indexOf(previous);
    assert.notEqual(index, -1);
    next.remove();
    this.children.splice(index, 1, next);
    previous.parentElement = null;
    next.parentElement = this;
  }
  replaceChildren(...nodes) {
    for (const child of this.children) child.parentElement = null;
    this.children = [];
    this.append(...nodes);
  }
  setAttribute(name, value) { this.attributes[name] = String(value); }
  removeAttribute(name) { delete this.attributes[name]; }
  get firstElementChild() { return this.children[0] || null; }
  get innerHTML() { return this.markup || ''; }
  set innerHTML(value) {
    this.replaceChildren();
    this.markup = String(value);
    if (this.markup.includes('v3DirectoryToggle')) {
      const toggle = new Element('button');
      toggle.className = 'v3DirectoryToggle secondary';
      toggle.setAttribute('aria-expanded', 'false');
      this.append(toggle);
    } else if (this.markup.includes('class="pageShell"')) {
      const shell = new Element('div'), header = new Element('header'), toolbar = new Element('div');
      shell.className = 'pageShell';
      header.className = 'pageIntro';
      toolbar.className = 'v3RefreshToolbar';
      for (const name of ['data-refresh-now', 'data-auto-refresh', 'data-refresh-seconds', 'data-refresh-state']) {
        const control = new Element(name === 'data-refresh-now' ? 'button' : 'input');
        control.setAttribute(name, '');
        toolbar.append(control);
      }
      header.append(toolbar);
      shell.append(header);
      this.append(shell);
    }
  }
  querySelectorAll(selector) {
    const matches = node => selector.split(',').some(part => {
      if (part.startsWith('.')) return node.classList.contains(part.slice(1));
      if (part.startsWith('[')) return Object.hasOwn(node.attributes, part.slice(1, -1));
      return false;
    });
    const visit = node => node.children.flatMap(child => [
      ...(matches(child) ? [child] : []), ...visit(child),
    ]);
    return visit(this);
  }
  querySelector(selector) { return this.querySelectorAll(selector)[0] || null; }
}
const loaderNames = [
  'loadStatusOverview', 'loadDebugControls', 'loadErrorLog', 'loadPersonaV3', 'loadForgeChannels', 'loadSearchChannels',
  'loadSequence', 'loadXingshiV2', 'loadXingshiData', 'loadExternalFrameworkV3',
  'loadQQV3', 'loadAutomation', 'loadChat', 'loadSettings', 'loadGovernance',
];
function expectedLoader(view, path) {
  if (view === 'basic-status') return 'loadStatusOverview';
  if (view === 'basic-debug') return 'loadDebugControls';
  if (view === 'basic-errors') return 'loadErrorLog';
  if (view === 'model-search') return 'loadSearchChannels';
  for (const [prefix, loader] of [
    ['persona-', 'loadPersonaV3'], ['model-', 'loadForgeChannels'],
    ['sequence-', 'loadSequence'], ['qq-', 'loadQQV3'], ['automation-', 'loadAutomation'],
  ]) if (view.startsWith(prefix)) return loader;
  if (view === 'xingshi-overview' || view === 'xingshi-canvas') return 'loadXingshiV2';
  if (view.startsWith('xingshi-')) return 'loadXingshiData';
  if (view === 'external-framework') return 'loadExternalFrameworkV3';
  return path === '/chat' ? 'loadChat' : 'loadSettings';
}
async function scenario(view, path, {fail = false, initialContent = false} = {}) {
  const main = new Element('main'), appRoot = new Element('div');
  const nav = new Element('nav'), body = new Element('body');
  appRoot.id = 'app';
  main.append(appRoot);
  if (initialContent) appRoot.append(new Element('section'), new Element('footer'));
  const originalChildren = [...appRoot.children], originalClick = () => 'app event';
  appRoot.onclick = originalClick;
  let release, renderCount = 0;
  const pendingData = new Promise(resolve => { release = resolve; });
  const calls = [];
  const location = new URL(path + (view ? '?v3=' + view : ''), 'http://127.0.0.1');
  const context = {
    Event, URL, URLSearchParams, path, embedded: true, accessToken: '', appRoot, location,
    history: {
      state: null,
      replaceState(state, _, href) { this.state = state; location.href = href; },
    },
    document: Object.assign(new EventTarget(), {
      body, hidden: false,
      querySelector: selector => selector === 'body>header' ? nav : appRoot,
      createElement: tag => new Element(tag),
    }),
    window: new EventTarget(),
    setInterval: () => assert.fail('layout must not depend on a timer'),
    clearInterval() {},
    initFloatingChat: () => assert.fail('embedded pages must not initialize floating chat'),
    escapeHtml: value => String(value).replaceAll('&', '&amp;').replaceAll('<', '&lt;').replaceAll('>', '&gt;'),
  };
  vm.createContext(context);
  vm.runInContext('const app = appRoot;\n' + sources['settings-primitives.js'] + '\n' + sources['navigation.js'] + '\n' + sources['pagination.js'], context);
  const state = vm.runInContext('({view:v3View, category:v3Category()})', context);
  const framed = Boolean(state.view && state.category);
  let frame, directory, loadingStatus;
  const checkHost = () => {
    assert.equal(appRoot.onclick, originalClick);
    assert.equal(vm.runInContext('app', context), appRoot);
    if (framed) {
      assert.equal(main.firstElementChild, frame);
      assert.deepEqual(frame.children, [directory, appRoot, loadingStatus]);
      assert.equal(appRoot.parentElement, frame);
      assert.ok(appRoot.classList.contains('v3PageContent'));
    } else {
      assert.deepEqual(main.children, [appRoot]);
      assert.ok(!appRoot.classList.contains('v3PageContent'));
    }
  };
  const render = () => {
    checkHost();
    renderCount++;
    appRoot.innerHTML = '<div class="pageShell"><header class="pageIntro">' +
      vm.runInContext('refreshToolbarMarkup()', context) + '</header></div>';
    vm.runInContext('createRefreshController({refresh: fixtureRead}).bind(app)', context);
  };
  context.fixtureRead = async () => render();
  for (const name of loaderNames) context[name] = async (...args) => {
    calls.push({name, args});
    frame = framed ? main.firstElementChild : null;
    directory = framed ? frame.querySelector('.v3Directory') : null;
    loadingStatus = framed ? frame.querySelector('.settingsNavigationLoading') : null;
    if (framed) {
      assert.ok(frame.classList.contains('v3PageFrame'), 'frame must exist before the first data request');
      assert.ok(directory, 'directory must exist before the first data request');
      assert.equal(loadingStatus?.attributes.role, 'status');
    }
    checkHost();
    assert.deepEqual(appRoot.children, originalChildren, 'mount must preserve all existing app children');
    await pendingData;
    if (fail) throw Error('fixture <failed>');
    render();
  };
  const boot = vm.runInContext(sources['bootstrap.js'], context);
  assert.equal(calls.length, 1);
  assert.equal(calls[0].name, expectedLoader(state.view, path));
  assert.equal(context.history.state?.beichenSettingsNavigationIndex, 0);
  assert.equal(appRoot.attributes['aria-busy'], 'true');
  checkHost();
  vm.runInContext('mountV3PageFrame()', context);
  checkHost();
  let toggle;
  if (framed) {
    toggle = directory.querySelector('.v3DirectoryToggle');
    toggle.onclick({currentTarget: toggle});
    assert.equal(toggle.attributes['aria-expanded'], 'true');
  }
  release();
  await boot;
  checkHost();
  assert.ok(!Object.hasOwn(appRoot.attributes, 'aria-busy'));
  if (fail) {
    assert.equal(renderCount, 0);
    assert.ok(appRoot.innerHTML.includes('fixture &lt;failed&gt;'));
  } else {
    assert.equal(renderCount, 1);
    await appRoot.querySelector('[data-refresh-now]').onclick();
    assert.equal(renderCount, 2, 'bound manual refresh must still render into the same content host');
    checkHost();
  }
  if (framed) {
    assert.ok(directory.classList.contains('open'), 'data and refresh must preserve directory state');
    assert.equal(directory.querySelector('.v3DirectoryToggle'), toggle);
  }
}
(async () => {
  const routes = vm.runInNewContext(sources['navigation.js'] + '\nObject.entries(v3Routes)', {
    URLSearchParams, path: '/settings', location: {search: ''},
  });
  for (const [view, path] of routes) await scenario(view, path);
  await scenario('', '/settings');
  await scenario('', '/hub');
  await scenario('', '/chat');
  await scenario('', '/not-a-v3-page');
  await scenario('persona-main', '/hub', {initialContent: true});
  await scenario('basic-status', '/settings', {fail: true});
})().catch(error => {console.error(error); process.exitCode = 1;});
""",
        encoding="utf-8",
    )
    result = subprocess.run(
        ["node", str(harness)], capture_output=True, text=True, timeout=30
    )
    assert result.returncode == 0, result.stdout + result.stderr
