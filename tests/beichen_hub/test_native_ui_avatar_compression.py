import asyncio
import os
from pathlib import Path
import sys

import pytest


sync_playwright = pytest.importorskip("playwright.sync_api").sync_playwright
ROOT = Path(__file__).resolve().parents[2]
UI = ROOT / "core/beichen_hub/native_ui/persona.js"
CROP = UI.with_name("avatar-crop.js")
CSS = UI.with_name("avatar-crop.css")


@pytest.fixture(autouse=True)
def browser_subprocess_loop(monkeypatch: pytest.MonkeyPatch) -> None:
    if sys.platform == "win32":
        monkeypatch.setattr(asyncio, "new_event_loop", asyncio.ProactorEventLoop)


def launch_browser(playwright):
    executable = os.environ.get("YICHEN_TEST_BROWSER_EXECUTABLE")
    return playwright.chromium.launch(headless=True, **({"executable_path": executable} if executable else {}))


def install_crop(page) -> None:
    page.set_content('<html><body><button id="previous">原焦点</button></body></html>')
    page.add_style_tag(content=CSS.read_text(encoding="utf-8"))
    page.add_script_tag(content=CROP.read_text(encoding="utf-8"))
    page.add_script_tag(content=UI.read_text(encoding="utf-8"))
    page.evaluate(r"""() => {
      window.png = async (width, height, noise = false) => {
        const canvas = document.createElement('canvas'); canvas.width = width; canvas.height = height;
        const context = canvas.getContext('2d');
        if (noise) {
          const pixels = context.createImageData(width, height); let seed = 17;
          for (let i = 0; i < pixels.data.length; i++) {
            seed ^= seed << 13; seed ^= seed >>> 17; seed ^= seed << 5; pixels.data[i] = seed & 255;
          }
          context.putImageData(pixels, 0, 0);
        } else {
          context.fillStyle = 'red'; context.fillRect(0, height * 0.4, width / 2, height);
          context.fillStyle = 'blue'; context.fillRect(width / 2, height * 0.4, width / 2, height);
        }
        const blob = await new Promise(resolve => canvas.toBlob(resolve, 'image/png'));
        return new File([blob], 'synthetic.png', {type: 'image/png'});
      };
      window.decode = async blob => {
        const bitmap = await createImageBitmap(blob);
        const canvas = document.createElement('canvas'); canvas.width = bitmap.width; canvas.height = bitmap.height;
        const context = canvas.getContext('2d'); context.drawImage(bitmap, 0, 0); bitmap.close();
        return {canvas, context};
      };
      window.confirmCrop = async (source, options = {}) => {
        const shown = new Promise((resolve, reject) => {
          const observer = new MutationObserver(() => {
            const dialog = document.querySelector('.y-avatar-crop[open]');
            if (dialog) { clearTimeout(timer); observer.disconnect(); resolve(dialog); }
          });
          const timer = setTimeout(() => { observer.disconnect(); reject(Error('crop dialog did not open')); }, 5000);
          observer.observe(document.body, {subtree: true, childList: true, attributes: true});
        });
        const pending = YichenAvatarCrop.open(source, options);
        const dialog = await shown; dialog.querySelector('.y-avatar-crop__confirm').click();
        return pending;
      };
    }""")


def install_wheel_clock(page) -> None:
    page.evaluate("""() => {
      const clock = window.wheelClock = {now: 0, next: 0, frames: new Map(), draws: 0,
        elapse(ms) { this.now += ms; },
        flush(ms = 16) {
          this.now += ms;
          const frames = [...this.frames.values()]; this.frames.clear();
          for (const callback of frames) callback(this.now);
        }};
      performance.now = () => clock.now;
      window.requestAnimationFrame = callback => { const id = ++clock.next; clock.frames.set(id, callback); return id; };
      window.cancelAnimationFrame = id => clock.frames.delete(id);
      const drawImage = CanvasRenderingContext2D.prototype.drawImage;
      CanvasRenderingContext2D.prototype.drawImage = function(...args) {
        if (this.canvas.matches('.y-avatar-crop__canvas, .y-avatar-crop__preview')) clock.draws++;
        return drawImage.apply(this, args);
      };
      window.wheel = (target, deltaY, deltaMode = 0) => {
        const event = new WheelEvent('wheel', {deltaY, deltaMode, bubbles: true, cancelable: true});
        target.dispatchEvent(event); return event.defaultPrevented;
      };
      window.openWheelCrop = async (options = {}, width = 800, height = 400) => {
        const source = await png(width, height);
        const shown = new Promise((resolve, reject) => {
          const observer = new MutationObserver(() => {
            const dialog = document.querySelector('.y-avatar-crop[open]');
            if (dialog) { clearTimeout(timer); observer.disconnect(); resolve(dialog); }
          });
          const timer = setTimeout(() => { observer.disconnect(); reject(Error('crop dialog did not open')); }, 5000);
          observer.observe(document.body, {childList: true, subtree: true, attributes: true});
        });
        const pending = YichenAvatarCrop.open(source, options), dialog = await shown;
        const range = dialog.querySelector('.y-avatar-crop__zoom');
        return {dialog, pending, range, stage: dialog.querySelector('.y-avatar-crop__stage'),
          canvas: dialog.querySelector('.y-avatar-crop__canvas'),
          plus: dialog.querySelector('[aria-label="放大"]'), minus: dialog.querySelector('[aria-label="缩小"]'),
          reset: dialog.querySelector('[aria-label="重置裁剪"]'), cancel: dialog.querySelector('.y-avatar-crop__cancel'),
          confirm: dialog.querySelector('.y-avatar-crop__confirm'), zoom: () => Number(range.value),
          setZoom(value) { range.value = String(value); range.dispatchEvent(new Event('input', {bubbles: true})); }};
      };
    }""")


@pytest.mark.parametrize("viewport", [{"width": 1280, "height": 900}, {"width": 320, "height": 680}])
def test_shared_avatar_crop_drag_zoom_reset_keyboard_pixels_and_layout(tmp_path: Path, viewport) -> None:
    with sync_playwright() as playwright:
        browser = launch_browser(playwright)
        try:
            page = browser.new_page(viewport=viewport)
            install_crop(page)
            page.locator("#previous").focus()
            page.evaluate("""async () => {
              window.finished = false;
              window.pending = YichenAvatarCrop.open(await png(800, 400), {encode: true});
              pending.then(value => { window.result = value; window.finished = true; });
            }""")
            dialog = page.locator(".y-avatar-crop")
            dialog.wait_for(state="visible")
            assert page.evaluate("document.activeElement.className") == "y-avatar-crop__stage"
            stage = page.locator(".y-avatar-crop__stage")
            stage.hover()
            page.mouse.wheel(0, -120)
            page.wait_for_function("document.querySelector('.y-avatar-crop__percent').textContent === '110%'", polling=25)
            page.get_by_role("button", name="重置裁剪", exact=True).click()
            page.get_by_role("button", name="放大", exact=True).click()
            assert page.locator(".y-avatar-crop__percent").inner_text() == "110%"
            slider = page.get_by_role("slider", name="缩放")
            slider.evaluate("element => { element.value = '2'; element.dispatchEvent(new Event('input')); }")
            bounds = stage.bounding_box()
            assert bounds is not None
            x, y = bounds["x"] + bounds["width"] / 2, bounds["y"] + bounds["height"] / 2
            page.mouse.move(x, y)
            page.mouse.down()
            page.mouse.move(x + bounds["width"] / 4, y, steps=5)
            page.mouse.up()
            stage.press("ArrowRight")
            page.get_by_role("button", name="重置裁剪", exact=True).click()
            assert page.locator(".y-avatar-crop__percent").inner_text() == "100%"
            slider.evaluate("element => { element.value = '2'; element.dispatchEvent(new Event('input')); }")
            page.mouse.move(x, y)
            page.mouse.down()
            page.mouse.move(x + bounds["width"] / 4, y, steps=5)
            page.mouse.up()
            stage.press("ArrowRight")
            assert page.evaluate("document.documentElement.scrollWidth <= innerWidth")
            assert dialog.evaluate("element => element.scrollWidth <= element.clientWidth")
            page.screenshot(path=str(tmp_path / f"avatar-crop-{viewport['width']}.png"))
            page.get_by_role("button", name="确认裁剪", exact=True).click()
            page.wait_for_function("window.finished")
            result = page.evaluate("""async () => {
              const {crop, blob} = result;
              const {canvas, context} = await decode(blob);
              return {crop, bytes:blob.size, mime:blob.type, width:canvas.width, height:canvas.height,
                corner:[...context.getImageData(0,0,1,1).data], center:[...context.getImageData(256,256,1,1).data]};
            }""")
            assert result["crop"] == {"source_width": 800, "source_height": 400, "x": 248, "y": 100, "size": 200}
            assert result["width"] == result["height"] == 512
            assert result["mime"] == "image/png" and result["bytes"] <= 1024 * 1024
            assert result["corner"][3] == 0
            assert result["center"][0] > 240 and result["center"][2] < 10
            assert page.evaluate("document.activeElement.id") == "previous"
            assert page.locator(".y-avatar-crop").count() == 0
        finally:
            browser.close()


def test_shared_avatar_crop_wheel_steps_throttle_modes_scope_and_bounds() -> None:
    with sync_playwright() as playwright:
        browser = launch_browser(playwright)
        try:
            page = browser.new_page()
            install_crop(page)
            install_wheel_clock(page)
            assert page.evaluate("""async () => {
              const check = (ok, message) => { if (!ok) throw Error(message); };
              const clock = wheelClock, f = await openWheelCrop();
              let draws = clock.draws;
              check(!wheel(document.body, -120) && !wheel(f.dialog, -120) && !wheel(f.range, -120), 'wheel stays inside the crop stage');
              check(!wheel(f.stage, 0) && clock.frames.size === 0 && clock.draws === draws, 'zero/horizontal wheel does not redraw');
              const invalid = new Event('wheel', {bubbles: true, cancelable: true});
              Object.defineProperty(invalid, 'deltaY', {value: NaN}); f.stage.dispatchEvent(invalid);
              check(!invalid.defaultPrevented && clock.frames.size === 0, 'invalid wheel delta is ignored');
              check(wheel(f.canvas, -120), 'stage descendant wheel prevents page scrolling');
              for (let i = 0; i < 1000; i++) wheel(f.stage, -120);
              check(f.zoom() === 1 && clock.frames.size === 1 && clock.draws === draws, 'one pending frame, no per-event render');
              clock.flush();
              check(f.zoom() === 1.1 && clock.draws === draws + 2, 'upward burst is exactly one 0.1 step and one pair of draws');
              draws = clock.draws;
              for (let i = 0; i < 1000; i++) wheel(f.stage, -120);
              clock.flush(79);
              check(f.zoom() === 1.1 && clock.frames.size === 0 && clock.draws === draws, 'cooldown rejects high-frequency redraws');
              clock.elapse(1); wheel(f.stage, -120); clock.flush(0);
              check(f.zoom() === 1.2 && clock.draws === draws + 2, 'at most one more step after 80ms');
              clock.flush(1000);
              check(f.zoom() === 1.2 && clock.frames.size === 0, 'no deferred backlog replay');

              f.setZoom(2); draws = clock.draws;
              for (let i = 0; i < 39; i++) wheel(f.stage, -1);
              check(clock.frames.size === 0 && clock.draws === draws, 'fine trackpad deltas accumulate without redrawing');
              wheel(f.stage, -1); clock.flush();
              check(f.zoom() === 2.1 && clock.draws === draws + 2, 'trackpad threshold commits a discrete step');
              clock.elapse(80); wheel(f.stage, 3, 1); clock.flush(0);
              check(f.zoom() === 2, 'line-mode downward wheel shrinks by one step');
              clock.elapse(80); wheel(f.stage, -1, 2); clock.flush(0);
              check(f.zoom() === 2.1, 'page-mode upward wheel grows by one step');
              f.setZoom(2); wheel(f.stage, -39); clock.elapse(201); wheel(f.stage, -1);
              check(clock.frames.size === 0, 'idle gesture does not retain a partial step');
              wheel(f.stage, 30); wheel(f.stage, 10); clock.flush();
              check(f.zoom() === 1.9, 'direction reversal discards the opposite residual');

              f.setZoom(8); draws = clock.draws;
              for (let i = 0; i < 100; i++) wheel(f.stage, -120);
              check(f.zoom() === 8 && clock.frames.size === 0 && clock.draws === draws, 'upper bound does not redraw');
              wheel(f.stage, 120); clock.flush(); check(f.zoom() === 7.9, 'reverse direction leaves upper bound immediately');
              f.setZoom(1.02); wheel(f.stage, 120); clock.flush();
              check(f.zoom() === 1, 'wheel clamps a partial step to the lower bound');
              draws = clock.draws;
              for (let i = 0; i < 100; i++) wheel(f.stage, 120);
              check(f.zoom() === 1 && clock.frames.size === 0 && clock.draws === draws, 'lower bound does not redraw');
              wheel(f.stage, -120); clock.flush(0);
              check(f.zoom() === 1 && clock.draws === draws, 'boundary events cannot bypass the cooldown');
              clock.elapse(80); wheel(f.stage, -120); clock.flush(0);
              check(f.zoom() === 1.1, 'reverse direction leaves the lower bound after the bounded interval');
              f.cancel.click(); check(await f.pending === null, 'main test closes without a crop');
              const tiny = await openWheelCrop({}, 2, 2);
              tiny.setZoom(2); draws = clock.draws; wheel(tiny.stage, -120);
              check(tiny.range.max === '2' && clock.frames.size === 0 && clock.draws === draws, 'wheel honors the source-specific upper bound');
              tiny.cancel.click(); await tiny.pending;
              const single = await openWheelCrop({}, 1, 1);
              draws = clock.draws; wheel(single.stage, -120); wheel(single.stage, 120); clock.flush();
              check(single.zoom() === 1 && clock.draws === draws && clock.frames.size === 0, 'one-pixel source cannot zoom or redraw');
              single.cancel.click(); await single.pending;
              return true;
            }""")
        finally:
            browser.close()


def test_shared_avatar_crop_wheel_manual_controls_busy_and_lifecycle_cleanup() -> None:
    with sync_playwright() as playwright:
        browser = launch_browser(playwright)
        try:
            page = browser.new_page()
            install_crop(page)
            install_wheel_clock(page)
            assert page.evaluate("""async () => {
              const check = (ok, message) => { if (!ok) throw Error(message); };
              const clock = wheelClock, f = await openWheelCrop();
              wheel(f.stage, -120); f.plus.click(); clock.flush();
              check(f.zoom() === 1.1 && clock.frames.size === 0, 'button keeps its original step and cancels pending wheel');
              f.minus.click(); check(f.zoom() === 1, 'minus button keeps its original behavior');
              wheel(f.stage, -120); f.setZoom(1.37); clock.flush();
              check(f.zoom() === 1.37, 'slider retains its original precision and cancels pending wheel');
              f.plus.click(); check(f.zoom() === 1.47, 'plus still increments a fractional slider value');
              f.minus.click(); check(f.zoom() === 1.37, 'minus still decrements a fractional slider value');
              wheel(f.stage, -120); f.reset.click(); clock.flush();
              check(f.zoom() === 1 && clock.frames.size === 0, 'reset cannot be overwritten by a late wheel');
              wheel(f.stage, -120); f.cancel.click();
              check(await f.pending === null && clock.frames.size === 0 && f.canvas.width === 0, 'cancel clears pending frame and canvases');
              let draws = clock.draws;
              check(!wheel(f.stage, -120), 'closed stage no longer owns a wheel listener');
              clock.flush(100); check(clock.draws === draws, 'closed stage cannot render');

              for (const reason of ['close', 'escape', 'abort', 'stale', 'replacement']) {
                const controller = new AbortController(); let current = true;
                const old = await openWheelCrop({signal: controller.signal, isCurrent: () => current});
                wheel(old.stage, -120); draws = clock.draws;
                if (reason === 'close') old.dialog.close();
                if (reason === 'escape') old.dialog.dispatchEvent(new Event('cancel', {cancelable: true}));
                if (reason === 'abort') controller.abort();
                if (reason === 'stale') { current = false; clock.flush(); }
                if (reason === 'replacement') {
                  const next = await openWheelCrop(); next.cancel.click(); await next.pending;
                }
                check(await old.pending === null && clock.frames.size === 0, reason + ' cancels the queued wheel');
                check(old.canvas.width === 0 && !wheel(old.stage, -120), reason + ' releases the stage listener and canvas');
                if (reason !== 'replacement') check(clock.draws === draws, reason + ' prevents a late render');
              }

              const originalToBlob = HTMLCanvasElement.prototype.toBlob;
              try {
                for (const abortBusy of [false, true]) {
                  let encode;
                  const controller = new AbortController();
                  const busy = await openWheelCrop({encode: true, signal: controller.signal});
                  HTMLCanvasElement.prototype.toBlob = function(callback) { encode = callback; };
                  busy.setZoom(2); wheel(busy.stage, -120); busy.confirm.click();
                  check(busy.range.disabled && clock.frames.size === 0, 'confirm discards pending wheel before entering busy state');
                  draws = clock.draws; wheel(busy.stage, -120); clock.flush(100);
                  check(busy.zoom() === 2 && clock.frames.size === 0 && clock.draws === draws, 'busy crop ignores wheel without drawing');
                  if (abortBusy) controller.abort();
                  encode(new Blob(['encoded'], {type: 'image/png'}));
                  const result = await busy.pending;
                  HTMLCanvasElement.prototype.toBlob = originalToBlob;
                  check(abortBusy ? result === null : result.crop.size === 200, 'busy wheel does not change the confirmed crop or revive an abort');
                  check(clock.frames.size === 0 && busy.canvas.width === 0 && !wheel(busy.stage, -120), 'confirmation/abort releases wheel resources');
                }
              } finally { HTMLCanvasElement.prototype.toBlob = originalToBlob; }
              return true;
            }""")
        finally:
            browser.close()


def test_shared_avatar_crop_formats_orientation_safety_and_bounded_encoding() -> None:
    with sync_playwright() as playwright:
        browser = launch_browser(playwright)
        try:
            page = browser.new_page()
            install_crop(page)
            result = page.evaluate(r"""async () => {
              const check = (ok, message) => { if (!ok) throw Error(message); };
              const canvas = document.createElement('canvas'); canvas.width = 12; canvas.height = 8;
              const context = canvas.getContext('2d'); context.fillStyle = 'red'; context.fillRect(0, 0, 6, 8);
              context.fillStyle = 'blue'; context.fillRect(6, 0, 6, 8);
              const jpeg = new Uint8Array(await (await new Promise(resolve => canvas.toBlob(resolve, 'image/jpeg', .95))).arrayBuffer());
              const dimensions = [];
              for (let orientation = 1; orientation <= 8; orientation++) {
                const exif = new Uint8Array([69,120,105,102,0,0,73,73,42,0,8,0,0,0,1,0,18,1,3,0,1,0,0,0,orientation,0,0,0,0,0,0,0]);
                const source = new File([jpeg.slice(0,2), new Uint8Array([255,225,0,exif.length+2]), exif, jpeg.slice(2)], 'oriented.jpg', {type:'image/jpeg'});
                const output = await confirmCrop(source, {encode:true});
                check(output.crop.source_width === (orientation >= 5 ? 8 : 12), 'oriented source width');
                check(output.crop.source_height === (orientation >= 5 ? 12 : 8), 'oriented source height');
                const reference = await createImageBitmap(source, {imageOrientation:'from-image'});
                const expected = document.createElement('canvas'); expected.width = expected.height = 512;
                expected.getContext('2d').drawImage(reference, output.crop.x, output.crop.y, output.crop.size, output.crop.size, 0, 0, 512, 512);
                const actual = await decode(output.blob);
                for (const [x,y] of [[0,0],[511,0],[0,511],[511,511]])
                  check([...actual.context.getImageData(x,y,1,1).data].join() === [...expected.getContext('2d').getImageData(x,y,1,1).data].join(), 'EXIF pixel agreement');
                reference.close(); dimensions.push([output.crop.source_width, output.crop.source_height]);
              }
              const gif = Uint8Array.from(atob('R0lGODlhAQABAIAAAAAAAP///yH5BAEAAAAALAAAAAABAAEAAAIBRAA7'), v => v.charCodeAt(0));
              const webp = await new Promise(resolve => canvas.toBlob(resolve, 'image/webp'));
              for (const source of [new File([gif], 'frame.gif', {type:'image/gif'}), new File([webp], 'frame.webp', {type:'image/webp'})]) {
                const output = await confirmCrop(source, {encode:true});
                check(output.staticFrame && output.blob.type === 'image/png', 'new GIF/WebP crops are static PNG');
              }
              const normal = await png(24, 12);
              const bomb = new Uint8Array(await normal.slice(0,24).arrayBuffer());
              new DataView(bomb.buffer).setUint32(16,8193);
              const pixels = bomb.slice(); new DataView(pixels.buffer).setUint32(16,8192); new DataView(pixels.buffer).setUint32(20,4001);
              let rejected = 0;
              for (const bad of [new File([bomb], 'bomb.png', {type:'image/png'}), new File([pixels], 'pixels.png', {type:'image/png'}),
                new File([await normal.slice(0,24).arrayBuffer()], 'bad.png', {type:'image/png'}), new File([gif], 'wrong.png', {type:'image/png'}),
                new File([new Uint8Array(64*1024*1024+1)], 'huge.png', {type:'image/png'})]) {
                try { await YichenAvatarCrop.open(bad); } catch (_) { rejected++; }
              }
              check(rejected === 5, 'source bytes, MIME, dimensions, pixels and corrupt decode rejected');
              const source = await png(2400, 1800, true);
              const compact = await confirmCrop(source, {encode:true});
              check(compact.blob.size <= 1024*1024, 'actual encoded-byte budget');
              const originalToBlob = HTMLCanvasElement.prototype.toBlob;
              let attempts = 0;
              HTMLCanvasElement.prototype.toBlob = function(callback) { attempts++; callback(null); };
              window.failed = false;
              const failed = YichenAvatarCrop.open(normal, {encode:true});
              const wait = new MutationObserver(() => {
                const confirm = document.querySelector('.y-avatar-crop[open] .y-avatar-crop__confirm');
                if (confirm) { wait.disconnect(); confirm.click(); }
              });
              wait.observe(document.body, {childList:true, subtree:true, attributes:true});
              await new Promise((resolve,reject) => {
                const observer = new MutationObserver(() => {
                  const error = document.querySelector('.y-avatar-crop__error:not([hidden])');
                  if (error) { observer.disconnect(); clearTimeout(timer); resolve(); }
                });
                const timer = setTimeout(() => { observer.disconnect(); reject(Error('encode failure missing')); },5000);
                observer.observe(document.body,{childList:true, subtree:true, attributes:true});
              });
              check(attempts === 8, 'bounded encode attempts');
              HTMLCanvasElement.prototype.toBlob = originalToBlob;
              document.querySelector('.y-avatar-crop__cancel').click();
              check(await failed === null, 'failed encode never publishes a crop');
              return {rejected, attempts, bytes:compact.blob.size, dimensions};
            }""")
            assert result["rejected"] == 5 and result["attempts"] == 8
            assert result["bytes"] <= 1024 * 1024
        finally:
            browser.close()


def test_persona_crop_cancel_escape_and_unmodified_avatar_bytes() -> None:
    with sync_playwright() as playwright:
        browser = launch_browser(playwright)
        try:
            page = browser.new_page()
            install_crop(page)
            page.evaluate("""async () => {
              window.oldAvatar = 'data:image/gif;base64,old-animated-bytes'; window.currentAvatar = oldAvatar;
              window.pending = preparePersonaAvatar(await png(800,400));
              pending.then(value => { if (value) currentAvatar = value.dataUrl; });
            }""")
            page.locator(".y-avatar-crop").wait_for(state="visible")
            page.keyboard.press("Escape")
            assert page.evaluate("async () => await pending === null && currentAvatar === oldAvatar")
            page.evaluate("""async () => {
              window.pending = preparePersonaAvatar(await png(800,400));
              pending.then(value => { if (value) currentAvatar = value.dataUrl; });
            }""")
            page.locator(".y-avatar-crop").wait_for(state="visible")
            page.get_by_role("button", name="取消", exact=True).click()
            assert page.evaluate("async () => await pending === null && currentAvatar === oldAvatar")
        finally:
            browser.close()


def test_persona_avatar_failed_and_stale_selection_preserve_previous_value() -> None:
    source = UI.read_text(encoding="utf-8")
    start = source.index("  let currentAvatar = avatarDataUrl")
    end = source.index('  byId("saveBasicPersona").onclick', start)
    binding = source[start:end]
    with sync_playwright() as playwright:
        browser = launch_browser(playwright)
        try:
            page = browser.new_page()
            page.set_content('<div id="state"></div><img id="avatarPreview"><span id="avatarPlaceholder"></span><button id="clearAvatar"></button>')
            page.evaluate("""binding => {
              window.byId = id => id === 'avatarFile' ? window.fileInput : document.getElementById(id);
              window.fileInput = {files: [], value: ''}; window.pending = [];
              window.preparePersonaAvatar = file => new Promise((resolve, reject) => pending.push({resolve, reject}));
              window.active = true;
              window.installAvatarBindings = new Function('avatarDataUrl', 'isCurrent',
                'let dirty = false; const host = document.body, viewScope = {onCleanup() {}};' + binding + '; return () => currentAvatar;');
            }""", binding)
            result = page.evaluate("""async () => {
              const read = installAvatarBindings('old-animated-avatar-bytes', () => active);
              fileInput.files = [{}]; const first = fileInput.onchange();
              fileInput.files = [{}]; const second = fileInput.onchange();
              pending[1].resolve({dataUrl:'new-avatar',compressed:true,staticFrame:false}); await second;
              pending[0].resolve({dataUrl:'late-avatar',compressed:true,staticFrame:false}); await first;
              if (read() !== 'new-avatar') throw Error('old request overwrote latest selection');
              const cancelled = fileInput.onchange(); pending[2].resolve(null); await cancelled;
              if (read() !== 'new-avatar') throw Error('cancel changed draft');
              const failed = fileInput.onchange(); pending[3].reject(Error('corrupt')); await failed;
              if (read() !== 'new-avatar') throw Error('failed selection removed previous avatar');
              const cleared = fileInput.onchange(); byId('clearAvatar').onclick();
              pending[4].resolve({dataUrl:'late-after-clear'}); await cleared;
              if (read() !== null) throw Error('late request overwrote clear');
              const before = byId('state').textContent;
              const disposed = fileInput.onchange(); active = false; pending[5].reject(Error('disposed')); await disposed;
              if (byId('state').textContent !== before) throw Error('disposed view was updated');
              return true;
            }""")
            assert result
        finally:
            browser.close()


def test_native_page_loads_the_shared_crop_before_persona() -> None:
    from core.beichen_hub.native_frontend import _load_page_template

    page = _load_page_template()
    assert page.index('root.YichenAvatarCrop =') < page.index('async function preparePersonaAvatar(')
    assert page.count('function imageHeader(buffer)') == 1
    assert '.y-avatar-crop::backdrop' in page
