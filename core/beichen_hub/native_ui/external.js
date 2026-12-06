async function loadExternalFrameworkV3() {
  const viewScope = typeof captureSettingsView === "function" ? captureSettingsView() : { isCurrent: () => true, onCleanup: () => {}, onBeforeLeave: () => {} };
  let dirty = false, saving = false;
  viewScope.onBeforeLeave(() => saving ? { kind: "block", message: "正在保存并核对对话设置，请等待结果。" }
    : dirty ? { kind: "confirm", message: "离开将放弃未保存的对话设置，是否继续？" } : null);
  const [profile, settings] = await Promise.all([
    api("/api/framework/profile"),
    api("/api/framework/settings"),
  ]);
  if (!viewScope.isCurrent()) return;
  app.innerHTML = `<div class="pageShell">
    <header class="settings-page-actions">${refreshToolbarMarkup()}</header>
    <section class="settings-group"><header class="settings-group-head"><h3>${escapeHtml(profile.display_name)}</h3></header>
      <div class="settings-group-body">
        <div class="toggleGrid"><label class="toggleOption"><input id="frameworkJoinServers" type="checkbox" ${settings.join_connected_servers ? "checked" : ""}>让我的北辰加入已连接的服务器对话</label>
        <label class="toggleOption"><input id="frameworkRequireTrigger" type="checkbox" ${settings.group_require_trigger ? "checked" : ""}>群聊仅在被 @ 或正则命中时回复</label>
        <label class="toggleOption"><input id="frameworkMemeEnabled" type="checkbox" ${settings.meme_enabled !== false ? "checked" : ""}>可用表情包</label></div>
        <div class="settings-field-grid"><label class="settings-field"><span>群聊触发正则</span><textarea id="frameworkRegex" rows="6" maxlength="4111">${escapeHtml(settings.group_regex_triggers.join("\n"))}</textarea></label>
        <label class="settings-field" for="frameworkTtsReplyPolicy"><span>语音回复方式</span>
          <select id="frameworkTtsReplyPolicy" aria-describedby="frameworkTtsReplyNote">
            <option value="voice_input_only" ${settings.tts_reply_policy === "voice_input_only" ? "selected" : ""}>语音输入时使用语音回复</option>
            <option value="always_voice" ${settings.tts_reply_policy === "always_voice" ? "selected" : ""}>始终语音回复</option>
            <option value="always_text" ${settings.tts_reply_policy === "always_text" ? "selected" : ""}>始终文字回复</option>
            <option value="automatic" ${settings.tts_reply_policy === "automatic" ? "selected" : ""}>自动（暂按语音输入时使用语音回复）</option>
          </select>
          <small id="frameworkTtsReplyNote">仅用于本机个人对话；语音不可用时保留文字。</small>
        </label></div>
        <footer class="settings-savebar"><button id="frameworkSave" type="button">保存对话设置</button><div id="externalFrameworkState" class="status" role="status" aria-live="polite"></div></footer>
      </div>
    </section>
  </div>`;
  createRefreshController({ refresh: loadExternalFrameworkV3, hasDraft: () => dirty }).bind(app);
  byId("frameworkRequireTrigger").onchange = () => { dirty = true; };
  byId("frameworkJoinServers").onchange = () => { dirty = true; };
  byId("frameworkMemeEnabled").onchange = () => { dirty = true; };
  byId("frameworkRegex").oninput = () => { dirty = true; };
  byId("frameworkTtsReplyPolicy").onchange = () => { dirty = true; };
  byId("frameworkSave").onclick = async () => {
    if (saving || !viewScope.isCurrent()) return;
    const button = byId("frameworkSave");
    const status = byId("externalFrameworkState");
    button.disabled = true;
    let submitted = false;
    try {
      const candidate = {
        expected_revision: settings.revision,
        group_require_trigger: byId("frameworkRequireTrigger").checked,
        join_connected_servers: byId("frameworkJoinServers").checked,
        meme_enabled: byId("frameworkMemeEnabled").checked,
        group_regex_triggers: byId("frameworkRegex").value.split("\n").filter((value) => value.trim()),
        tts_reply_policy: byId("frameworkTtsReplyPolicy").value,
      };
      saving = true;
      status.className = "status";
      status.textContent = "正在保存并核对对话设置...";
      const saved = await api("/api/framework/settings", jsonBody(candidate));
      submitted = true;
      const confirmed = await api("/api/framework/settings");
      if (!viewScope.isCurrent()) return;
      if (confirmed.revision !== saved.revision ||
          confirmed.group_require_trigger !== candidate.group_require_trigger ||
          confirmed.join_connected_servers !== candidate.join_connected_servers ||
          confirmed.meme_enabled !== candidate.meme_enabled ||
          JSON.stringify(confirmed.group_regex_triggers) !== JSON.stringify(candidate.group_regex_triggers) ||
          confirmed.tts_reply_policy !== candidate.tts_reply_policy) {
        throw new Error("设置回读不一致，请刷新确认");
      }
      Object.assign(settings, confirmed);
      dirty = false;
      status.textContent = "已保存并回读确认";
      status.className = "status good";
    } catch (error) {
      if (!viewScope.isCurrent()) return;
      status.textContent = (submitted ? "设置已提交，但回读未确认：" : "保存失败：") + (error.message || "响应不可用") + "；当前输入已保留。";
      status.className = "status bad";
    } finally {
      saving = false;
      if (viewScope.isCurrent()) button.disabled = false;
    }
  };
  mountV3PageFrame();
}
