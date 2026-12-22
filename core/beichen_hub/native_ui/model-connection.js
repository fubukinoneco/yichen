/* RefreshCw icon: Lucide, ISC License, Copyright (c) 2026 Lucide Icons and Contributors.
 * Permission to use, copy, modify, and/or distribute this software for any
 * purpose with or without fee is hereby granted, provided that the above
 * copyright notice and this permission notice appear in all copies.
 * THE SOFTWARE IS PROVIDED "AS IS" AND THE AUTHOR DISCLAIMS ALL WARRANTIES
 * WITH REGARD TO THIS SOFTWARE INCLUDING ALL IMPLIED WARRANTIES OF
 * MERCHANTABILITY AND FITNESS. IN NO EVENT SHALL THE AUTHOR BE LIABLE FOR
 * ANY SPECIAL, DIRECT, INDIRECT, OR CONSEQUENTIAL DAMAGES OR ANY DAMAGES
 * WHATSOEVER RESULTING FROM LOSS OF USE, DATA OR PROFITS, WHETHER IN AN
 * ACTION OF CONTRACT, NEGLIGENCE OR OTHER TORTIOUS ACTION, ARISING OUT OF
 * OR IN CONNECTION WITH THE USE OR PERFORMANCE OF THIS SOFTWARE.
 */
function modelConnectionTestHtml(channel, model) {
  const saved = Boolean(channel.channel_id && model.model_id);
  return `<span class="modelConnectionTest"><button class="secondary testModelConnection" type="button"
    data-model-id="${escapeHtml(model.model_id || "")}" ${saved ? "" : "disabled"}
    aria-label="测试模型连接" title="测试已保存模型的连接（可能产生费用）">
    <svg width="16" height="16" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="M3 12a9 9 0 0 1 9-9 9.75 9.75 0 0 1 6.74 2.74L21 8"/><path d="M21 3v5h-5"/><path d="M21 12a9 9 0 0 1-9 9 9.75 9.75 0 0 1-6.74-2.74L3 16"/><path d="M8 16H3v5"/></svg>
    </button><small class="modelConnectionTestState" role="status" aria-live="polite"></small></span>`;
}

function bindModelConnectionTests(host, channel, saved = true) {
  host.modelConnectionTestCleanup?.();
  const buttons = host.querySelectorAll(".testModelConnection");
  const labels = {
    image_sample_required: "缺少测试图片，尚未测试视觉输入",
    audio_sample_required: "缺少测试音频，尚未测试语音识别",
    bounded_local_test_unavailable: "本地模型缺少有界连接测试接口",
    operation_unsupported: "当前适配器尚无此类型的安全连接测试",
    credential_missing: "尚未配置密钥", model_not_found: "模型不存在，请重新载入",
    channel_unavailable: "服务连接配置当前无法使用", response_invalid: "响应不完整，连接未通过",
    test_in_flight: "已有连接测试正在执行", test_timeout: "连接测试超时",
  };
  buttons.forEach(button => {
    button.dataset.testDirty = "false";
    button.disabled = !saved;
    button.title = saved ? "测试已保存模型的连接（可能产生费用）" : "请先保存服务连接";
    button.onclick = async () => {
      if (button.disabled) return;
      button.disabled = true;
      button.setAttribute("aria-busy", "true");
      const state = button.parentElement.querySelector(".modelConnectionTestState");
      state.textContent = "正在测试连接";
      let timer;
      try {
        const timeout = new Promise(resolve => { timer = setTimeout(() => resolve({ status: "timeout", code: "test_timeout" }), 35000); });
        const result = await Promise.race([api("/api/llm/models/test", jsonBody({ channel_id: channel.channel_id, model_id: button.dataset.modelId })), timeout]);
        if (!state.isConnected || button.dataset.testDirty === "true") return;
        state.textContent = result.status === "success" ? `连接成功 · ${result.operation} · ${result.elapsed_ms} ms`
          : labels[result.code] || "连接测试失败，请核对服务连接";
      } catch {
        if (state.isConnected && button.dataset.testDirty !== "true") state.textContent = "连接测试失败，请核对服务连接";
      } finally {
        clearTimeout(timer);
        if (button.isConnected) {
          button.disabled = button.dataset.testDirty === "true";
          button.setAttribute("aria-busy", "false");
        }
      }
    };
  });
  const markDirty = event => {
    if (event?.target?.type === "file" || event?.target?.closest?.("#sovitsPreparePanel")) return;
    buttons.forEach(button => {
      button.dataset.testDirty = "true";
      button.disabled = true;
      button.title = "请先保存服务连接";
      const state = button.parentElement.querySelector(".modelConnectionTestState");
      if (state) state.textContent = "";
    });
  };
  host.addEventListener?.("input", markDirty);
  host.addEventListener?.("change", markDirty);
  host.modelConnectionTestCleanup = () => {
    host.removeEventListener?.("input", markDirty);
    host.removeEventListener?.("change", markDirty);
  };
}
