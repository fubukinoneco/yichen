(function (root) {
  "use strict";
  const MAX_SOURCE_BYTES = 64 * 1024 * 1024;
  const MAX_SIDE = 8192, MAX_PIXELS = 32_000_000, MAX_OUTPUT_BYTES = 1024 * 1024;
  const WHEEL_THRESHOLD = 40, WHEEL_INTERVAL_MS = 80, WHEEL_IDLE_MS = 200;
  let sequence = 0, activeCancel = null;

  // Inspect bounded container metadata before allocating decoded pixels.
  function imageHeader(buffer) {
    const bytes = new Uint8Array(buffer), view = new DataView(buffer);
    const text = (offset, length) => String.fromCharCode(...bytes.slice(offset, offset + length));
    if (bytes.length >= 24 && text(1, 3) === "PNG" && view.getUint32(0) === 0x89504e47
        && view.getUint32(4) === 0x0d0a1a0a && text(12, 4) === "IHDR")
      return { type: "image/png", width: view.getUint32(16), height: view.getUint32(20) };
    if (bytes.length >= 10 && ["GIF87a", "GIF89a"].includes(text(0, 6)))
      return { type: "image/gif", width: view.getUint16(6, true), height: view.getUint16(8, true) };
    if (bytes.length >= 12 && text(0, 4) === "RIFF" && text(8, 4) === "WEBP") {
      for (let offset = 12; offset + 8 <= bytes.length;) {
        const kind = text(offset, 4), size = view.getUint32(offset + 4, true), data = offset + 8;
        if (kind === "VP8X" && size >= 10 && data + 10 <= bytes.length) {
          const u24 = start => bytes[start] + (bytes[start + 1] << 8) + (bytes[start + 2] << 16);
          return { type: "image/webp", width: u24(data + 4) + 1, height: u24(data + 7) + 1 };
        }
        if (kind === "VP8 " && size >= 10 && data + 10 <= bytes.length
            && bytes[data + 3] === 0x9d && bytes[data + 4] === 1 && bytes[data + 5] === 0x2a)
          return { type: "image/webp", width: view.getUint16(data + 6, true) & 0x3fff,
            height: view.getUint16(data + 8, true) & 0x3fff };
        if (kind === "VP8L" && size >= 5 && data + 5 <= bytes.length && bytes[data] === 0x2f) {
          const bits = view.getUint32(data + 1, true);
          return { type: "image/webp", width: (bits & 0x3fff) + 1, height: ((bits >>> 14) & 0x3fff) + 1 };
        }
        offset = data + size + (size & 1);
      }
    }
    if (bytes.length >= 4 && bytes[0] === 0xff && bytes[1] === 0xd8) {
      for (let offset = 2; offset + 4 <= bytes.length;) {
        if (bytes[offset++] !== 0xff) break;
        while (bytes[offset] === 0xff) offset++;
        const marker = bytes[offset++];
        if (marker === 0xda || marker === 0xd9) break;
        if (marker === 0x01 || (marker >= 0xd0 && marker <= 0xd7)) continue;
        if (offset + 2 > bytes.length) break;
        const length = view.getUint16(offset);
        if (length < 2 || offset + length > bytes.length) break;
        if ([0xc0, 0xc1, 0xc2, 0xc3, 0xc5, 0xc6, 0xc7, 0xc9, 0xca, 0xcb, 0xcd, 0xce, 0xcf].includes(marker)
            && length >= 7)
          return { type: "image/jpeg", width: view.getUint16(offset + 5), height: view.getUint16(offset + 3) };
        offset += length;
      }
    }
    throw new Error("头像图片头无效，无法安全读取。请换一张图片。");
  }

  function validDimensions(width, height) {
    return Number.isSafeInteger(width) && Number.isSafeInteger(height) && width > 0 && height > 0
      && width <= MAX_SIDE && height <= MAX_SIDE && width * height <= MAX_PIXELS;
  }

  function squareCrop(width, height, zoom = 1, centerX = width / 2, centerY = height / 2) {
    if (!validDimensions(width, height) || ![zoom, centerX, centerY].every(Number.isFinite) || zoom < 1)
      throw new Error("头像裁剪范围无效。");
    const size = Math.max(1, Math.floor(Math.min(width, height) / Math.min(zoom, 8)));
    return Object.freeze({ source_width: width, source_height: height,
      x: Math.max(0, Math.min(width - size, Math.round(centerX - size / 2))),
      y: Math.max(0, Math.min(height - size, Math.round(centerY - size / 2))), size });
  }

  async function encodeSquare(bitmap, crop, live) {
    const canvas = document.createElement("canvas"), context = canvas.getContext("2d");
    if (!context) throw new Error("头像裁剪暂不可用。");
    try {
      for (let step = 0, side = 512; step < 8; step++, side = Math.max(1, Math.floor(side * 0.75))) {
        if (!live()) return null;
        canvas.width = canvas.height = side;
        context.clearRect(0, 0, side, side);
        context.drawImage(bitmap, crop.x, crop.y, crop.size, crop.size, 0, 0, side, side);
        const blob = await new Promise(resolve => canvas.toBlob(resolve, "image/png"));
        if (!live()) return null;
        if (blob && blob.type === "image/png" && blob.size > 0 && blob.size <= MAX_OUTPUT_BYTES) return blob;
      }
      throw new Error("头像裁剪编码失败，请换一张图片。");
    } finally { canvas.width = canvas.height = 0; }
  }

  async function open(source, options = {}) {
    const token = ++sequence;
    activeCancel?.();
    const current = () => token === sequence && !options.signal?.aborted && (options.isCurrent?.() ?? true);
    if (!current()) return null;
    if (!(source instanceof Blob) || !source.size || source.size > MAX_SOURCE_BYTES)
      throw new Error("头像原图须小于等于 64MB。");
    const header = imageHeader(await source.slice(0, 256 * 1024).arrayBuffer());
    if (source.type && source.type !== header.type) throw new Error("头像图片格式与内容不符。");
    if (!validDimensions(header.width, header.height))
      throw new Error("头像尺寸过大（最多 8192 边长、3200 万像素）。");
    if (!current()) return null;
    let bitmap;
    try { bitmap = await createImageBitmap(new Blob([source], { type: header.type }), { imageOrientation: "from-image" }); }
    catch (_) { throw new Error("头像图片损坏或无法解码。"); }
    if (!validDimensions(bitmap.width, bitmap.height)) {
      bitmap.close();
      throw new Error("头像解码尺寸超出安全范围。");
    }
    if (!current()) { bitmap.close(); return null; }
    return new Promise((resolve, reject) => {
      let settled = false, busy = false, drag = null, observer;
      let zoom = 1, centerX = bitmap.width / 2, centerY = bitmap.height / 2;
      let wheelDelta = 0, wheelFrame = null, wheelLastAt = -Infinity, wheelInputAt = -Infinity;
      const previousFocus = document.activeElement;
      const node = (tag, className, text) => {
        const element = document.createElement(tag);
        if (className) element.className = className;
        if (text) element.textContent = text;
        return element;
      };
      const dialog = node("dialog", "y-avatar-crop");
      const title = node("h2", "y-avatar-crop__title", options.title || "裁剪头像");
      title.id = `y-avatar-crop-title-${token}`;
      dialog.setAttribute("aria-labelledby", title.id);
      const headerBar = node("header", "y-avatar-crop__header");
      const button = (name, label, className = "y-avatar-crop__tool") => {
        const element = node("button", className);
        element.type = "button";
        element.title = label;
        element.setAttribute("aria-label", label);
        if (options.icon && name) options.icon(name, element);
        else element.textContent = ({ minus: "−", plus: "+", reset: "↺", close: "×" })[name] || label;
        return element;
      };
      const close = button("close", "取消裁剪");
      headerBar.append(title, close);
      const stage = node("div", "y-avatar-crop__stage");
      stage.tabIndex = 0;
      stage.setAttribute("role", "group");
      stage.setAttribute("aria-label", "头像裁剪区域");
      const canvas = node("canvas", "y-avatar-crop__canvas");
      canvas.width = canvas.height = 512;
      canvas.setAttribute("aria-hidden", "true");
      const frame = node("div", "y-avatar-crop__frame");
      stage.append(canvas, frame);
      const body = node("div", "y-avatar-crop__body");
      body.append(stage);
      const tools = node("div", "y-avatar-crop__tools");
      const minus = button("minus", "缩小"), plus = button("plus", "放大"), reset = button("reset", "重置裁剪");
      const range = node("input", "y-avatar-crop__zoom");
      range.type = "range"; range.min = "1"; range.max = String(Math.min(8, Math.min(bitmap.width, bitmap.height)));
      range.step = "0.01"; range.value = "1";
      range.setAttribute("aria-label", "缩放");
      const percent = node("output", "y-avatar-crop__percent", "100%");
      tools.append(minus, range, plus, percent, reset);
      const footer = node("footer", "y-avatar-crop__footer");
      const preview = node("canvas", "y-avatar-crop__preview");
      preview.width = preview.height = 72;
      preview.setAttribute("role", "img"); preview.setAttribute("aria-label", "圆形头像预览");
      const actions = node("div", "y-avatar-crop__actions");
      const cancel = button(null, "取消", "y-avatar-crop__cancel");
      const confirm = button(null, "确认裁剪", "y-avatar-crop__confirm");
      actions.append(cancel, confirm); footer.append(preview, actions);
      const error = node("div", "y-avatar-crop__error");
      error.setAttribute("role", "alert"); error.hidden = true;
      dialog.append(headerBar, body, tools, error, footer);
      const live = () => !settled && current();
      const crop = () => squareCrop(bitmap.width, bitmap.height, zoom, centerX, centerY);
      const clearWheel = (resetTiming = true) => {
        if (wheelFrame !== null) cancelAnimationFrame(wheelFrame);
        wheelFrame = null; wheelDelta = 0; wheelInputAt = -Infinity;
        if (resetTiming) wheelLastAt = -Infinity;
      };
      const finish = (result, failure) => {
        if (settled) return;
        settled = true;
        clearWheel();
        stage.removeEventListener("wheel", onWheel);
        options.signal?.removeEventListener("abort", abort);
        observer?.disconnect();
        if (activeCancel === abort) activeCancel = null;
        if (dialog.open) dialog.close();
        dialog.remove();
        canvas.width = canvas.height = preview.width = preview.height = 0;
        bitmap.close();
        if (previousFocus?.isConnected && typeof previousFocus.focus === "function") previousFocus.focus({ preventScroll: true });
        if (failure) reject(failure); else resolve(result);
      };
      const abort = () => finish(null);
      activeCancel = abort;
      const render = () => {
        if (!live()) { abort(); return; }
        const value = crop();
        centerX = value.x + value.size / 2; centerY = value.y + value.size / 2;
        for (const target of [canvas, preview]) {
          const context = target.getContext("2d");
          if (!context) throw new Error("头像裁剪暂不可用。");
          context.clearRect(0, 0, target.width, target.height);
          context.drawImage(bitmap, value.x, value.y, value.size, value.size, 0, 0, target.width, target.height);
        }
        range.value = String(zoom);
        percent.textContent = `${Math.round(zoom * 100)}%`;
        minus.disabled = busy || zoom <= 1;
        plus.disabled = busy || zoom >= Number(range.max);
        range.disabled = reset.disabled = confirm.disabled = busy;
      };
      const setZoom = value => {
        clearWheel();
        if (!busy) { zoom = Math.max(1, Math.min(Number(range.max), value)); render(); }
      };
      minus.onclick = () => setZoom(zoom - 0.1);
      plus.onclick = () => setZoom(zoom + 0.1);
      range.oninput = () => setZoom(Number(range.value));
      reset.onclick = () => { clearWheel(); zoom = 1; centerX = bitmap.width / 2; centerY = bitmap.height / 2; render(); };
      close.onclick = cancel.onclick = abort;
      dialog.oncancel = event => { event.preventDefault(); abort(); };
      dialog.onclose = abort;
      const onWheel = event => {
        if (!live()) { abort(); return; }
        if (busy || !Number.isFinite(event.deltaY) || event.deltaY === 0) return;
        event.preventDefault();
        const direction = Math.sign(event.deltaY);
        if ((direction > 0 && zoom <= 1) || (direction < 0 && zoom >= Number(range.max))) {
          clearWheel(false); return;
        }
        const now = performance.now();
        if (now - wheelInputAt > WHEEL_IDLE_MS || Math.sign(wheelDelta) !== direction) wheelDelta = 0;
        wheelInputAt = now;
        const unit = event.deltaMode === 1 ? 16 : event.deltaMode === 2 ? WHEEL_THRESHOLD : 1;
        wheelDelta = Math.max(-WHEEL_THRESHOLD, Math.min(WHEEL_THRESHOLD, wheelDelta + event.deltaY * unit));
        if (wheelFrame !== null || Math.abs(wheelDelta) < WHEEL_THRESHOLD || now - wheelLastAt < WHEEL_INTERVAL_MS) return;
        // Coalesce a burst into one bounded step; never replay a backlog of wheel events.
        wheelFrame = requestAnimationFrame(() => {
          wheelFrame = null;
          if (!live()) { abort(); return; }
          if (busy || Math.abs(wheelDelta) < WHEEL_THRESHOLD) { clearWheel(false); return; }
          setZoom(Math.round((zoom - Math.sign(wheelDelta) * 0.1) * 100) / 100);
          wheelLastAt = performance.now();
        });
      };
      stage.addEventListener("wheel", onWheel, { passive: false });
      stage.onpointerdown = event => {
        if (busy || (event.pointerType === "mouse" && event.button !== 0)) return;
        event.preventDefault(); stage.focus();
        drag = { id: event.pointerId, x: event.clientX, y: event.clientY };
        stage.setPointerCapture(event.pointerId);
      };
      stage.onpointermove = event => {
        if (!drag || drag.id !== event.pointerId || busy) return;
        const scale = crop().size / stage.getBoundingClientRect().width;
        centerX -= (event.clientX - drag.x) * scale;
        centerY -= (event.clientY - drag.y) * scale;
        drag.x = event.clientX; drag.y = event.clientY; render();
      };
      stage.onpointerup = event => {
        if (drag?.id === event.pointerId) {
          drag = null;
          if (stage.hasPointerCapture(event.pointerId)) stage.releasePointerCapture(event.pointerId);
        }
      };
      stage.onlostpointercapture = stage.onpointercancel = () => { drag = null; };
      stage.onkeydown = event => {
        if (busy || !["ArrowLeft", "ArrowRight", "ArrowUp", "ArrowDown"].includes(event.key)) return;
        event.preventDefault();
        const step = Math.max(1, Math.round(crop().size / (event.shiftKey ? 10 : 100)));
        if (event.key === "ArrowLeft") centerX += step;
        if (event.key === "ArrowRight") centerX -= step;
        if (event.key === "ArrowUp") centerY += step;
        if (event.key === "ArrowDown") centerY -= step;
        render();
      };
      confirm.onclick = async () => {
        if (!live()) { abort(); return; }
        if (busy) return;
        clearWheel();
        busy = true; error.hidden = true; render();
        try {
          const value = crop();
          const blob = options.encode ? await encodeSquare(bitmap, value, live) : undefined;
          if (!live()) { abort(); return; }
          finish(Object.freeze({ crop: value, ...(blob ? { blob } : {}), staticFrame: ["image/gif", "image/webp"].includes(header.type) }));
        } catch (failure) {
          if (!live()) return;
          busy = false; error.textContent = failure.message || "头像裁剪失败。"; error.hidden = false; render();
        }
      };
      try {
        options.signal?.addEventListener("abort", abort, { once: true });
        document.body.append(dialog);
        if (options.isCurrent) {
          observer = new MutationObserver(() => { if (!current()) abort(); });
          observer.observe(document.body, { childList: true, subtree: true });
        }
        if (!current()) { abort(); return; }
        render(); dialog.showModal(); stage.focus();
      } catch (failure) { finish(null, failure); }
    });
  }

  root.YichenAvatarCrop = Object.freeze({ open, squareCrop, imageHeader });
})(globalThis);
