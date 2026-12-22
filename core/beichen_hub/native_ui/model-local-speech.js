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
function createLocalSpeechEditors(modelState, renderRoleChannelList) {
  const clone = value => JSON.parse(JSON.stringify(value));
  const renderVitsEditor = (box, channel) => {
    const options = clone(channel.options || {});
    let voice = options.voice || channel.models[0].default_parameters?.voice || "speaker-66";
    if (/^(speaker-)?\d+$/.test(voice)) voice = "speaker-" + Number(voice.replace("speaker-", ""));
    const originalVoice = voice;
    const health = modelState.channels.runtime?.channels?.[channel.channel_id] || {};
    const available = health.models?.vits_aishell3_zh_int8?.available === true;
    box.innerHTML = `<header class="settings-group-head"><h2>vits_aishell3_zh_int8</h2>
      ${modelConnectionTestHtml(channel, channel.models[0])}</header>
      <div class="settings-group-body"><div class="status" role="status">${available ? "模型资源可用" : "模型资源尚未就绪"}</div>
      <div class="settings-field-grid"><div class="settings-field"><span>默认音色</span><strong id="vitsCurrentVoice"></strong></div>
      <label class="settings-field"><span>CPU 线程</span><input id="vitsThreads" type="number" min="1" max="4" step="1" value="${escapeHtml(options.num_threads ?? 1)}"></label>
      <label class="settings-field"><span>空闲卸载（秒）</span><input id="vitsIdle" type="number" min="30" max="3600" step="1" value="${escapeHtml(options.idle_unload_seconds ?? 300)}"></label></div>
      <details id="vitsVoiceSelector" class="advancedFields"><summary>选择音色</summary>
        <div class="settings-field-grid"><label class="settings-field"><span>音色编号（0–173）</span><input id="vitsVoiceNumber" type="number" min="0" max="173" step="1"></label>
        <div class="settings-actions"><button id="vitsVoiceLocate" class="secondary" type="button">定位编号</button><button id="vitsVoiceRetry" class="secondary" type="button">重新加载</button></div></div>
        <div id="vitsVoiceState" class="status" role="status"></div><div id="vitsVoiceList" class="settings-field-grid"></div><div id="vitsVoicePager"></div>
      </details><div class="settings-actions"><button id="vitsSave" type="button">保存并重新加载配置（热重载）</button><span id="vitsState" class="status" role="status"></span></div></div>`;
    bindModelConnectionTests(box, channel);
    const selector = byId("vitsVoiceSelector");
    const voicePage = { page: 1, pageSize: DEFAULT_PAGE_SIZE };
    let loaded = false, loadGeneration = 0, saving = false;
    const currentEditor = () => modelState.isCurrent?.() !== false && byId("vitsVoiceSelector") === selector && selector.isConnected;
    const leaveGuard = () => currentEditor() && saving ? { kind: "block", message: "正在保存并核对音色设置，请等待结果。" } : null;
    modelState.onBeforeLeave?.(leaveGuard); modelState.setLeaveGuard?.(leaveGuard);
    modelState.setHostLeaveGuard?.(() => currentEditor() && voice !== originalVoice
      ? { kind: "confirm", message: "音色选择尚未保存。" } : null);
    const showVoice = () => {
      byId("vitsCurrentVoice").textContent = voice;
      byId("vitsVoiceNumber").value = voice.replace("speaker-", "");
    };
    showVoice();
    const loadVoices = async (next = voicePage) => {
      const generation = ++loadGeneration;
      const state = byId("vitsVoiceState");
      state.textContent = "正在加载音色...";
      state.className = "status";
      const query = new URLSearchParams({ channel_id: channel.channel_id, model_id: "vits_aishell3_zh_int8",
        page: String(next.page), page_size: String(next.pageSize) });
      try {
        const result = await api("/api/llm/local-speech/voices?" + query);
        if (!currentEditor() || generation !== loadGeneration) return;
        if (result.channel_id !== channel.channel_id || result.model_id !== "vits_aishell3_zh_int8" || !Array.isArray(result.voices))
          throw new Error("音色列表与当前模型不一致");
        Object.assign(voicePage, { page: result.page, pageSize: result.page_size });
        loaded = true;
        const list = byId("vitsVoiceList");
        list.innerHTML = result.voices.map(item => `<label class="toggleOption"><input type="radio" name="vitsVoice" data-vits-voice="${escapeHtml(item.voice_id)}" ${item.voice_id === voice ? "checked" : ""}>音色 ${escapeHtml(item.speaker_id)}</label>`).join("");
        list.querySelectorAll("[data-vits-voice]").forEach(input => {
          input.onchange = () => { if (input.checked) { voice = input.dataset.vitsVoice; showVoice(); } };
        });
        state.textContent = result.voices.length ? "" : "没有可用音色";
        renderPager(byId("vitsVoicePager"), voicePage, result.total, loadVoices,
          { label: "音色编号", pageSizeOptions: [5, 10, 20, 50] });
      } catch (error) {
        if (currentEditor() && generation === loadGeneration) {
          state.textContent = "音色加载失败，可重新加载：" + error.message;
          state.className = "status bad";
        }
        throw error;
      }
    };
    selector.ontoggle = () => {
      if (selector.open && !loaded) return loadVoices().catch(() => {});
    };
    byId("vitsVoiceRetry").onclick = () => loadVoices().catch(() => {});
    byId("vitsVoiceLocate").onclick = () => {
      const input = byId("vitsVoiceNumber").value.trim(), number = Number(input);
      if (!input || !Number.isInteger(number) || number < 0 || number > 173) {
        byId("vitsVoiceState").textContent = "音色编号必须为 0–173 的整数";
        return;
      }
      voice = "speaker-" + number;
      showVoice();
      return loadVoices({ page: Math.floor(number / voicePage.pageSize) + 1, pageSize: voicePage.pageSize }).catch(() => {});
    };
    byId("vitsSave").onclick = async () => {
      if (saving || !currentEditor()) return;
      const button = byId("vitsSave"), state = byId("vitsState");
      let submitted = false;
      try {
        const numThreads = Number(byId("vitsThreads").value), idle = Number(byId("vitsIdle").value);
        const speaker = Number(voice.replace("speaker-", ""));
        if (!/^speaker-\d+$/.test(voice) || !Number.isInteger(speaker) || speaker < 0 || speaker > 173)
          throw new Error("请选择有效音色");
        if (!Number.isInteger(numThreads) || numThreads < 1 || numThreads > 4 || !Number.isFinite(idle) || idle < 30 || idle > 3600)
          throw new Error("CPU 线程须为 1–4，空闲卸载须为 30–3600 秒");
        const nextOptions = { ...options, voice, num_threads: numThreads, idle_unload_seconds: idle };
        const enabled = true;
        button.disabled = true;
        saving = true;
        state.className = "status";
        state.textContent = "正在保存并核对...";
        await api("/api/llm/channels", jsonBody({ ...channel, original_channel_id: channel.channel_id, api_key: "", options: nextOptions, enabled }));
        submitted = true;
        const confirmed = await api("/api/llm/channels");
        const saved = confirmed.channels.find(item => item.channel_id === channel.channel_id);
        if (!saved || saved.enabled !== enabled || saved.options.voice !== nextOptions.voice || saved.options.num_threads !== numThreads || saved.options.idle_unload_seconds !== idle)
          throw new Error("提交已完成，但设置回读不一致");
        if (!currentEditor()) return;
        modelState.channels = confirmed; modelState.selectedChannel = saved;
        modelState.markSaved?.();
        renderVitsEditor(box, saved); renderRoleChannelList();
        byId("vitsState").textContent = "模型设置已保存并回读确认";
      } catch (error) {
        if (currentEditor()) {
          state.textContent = (submitted ? "保存未确认：" : "保存失败：") + error.message;
          state.className = "status bad";
          button.disabled = false;
        }
      } finally { saving = false; }
    };
  };
  const renderSovitsEditor = (box, channel) => {
    const options = { mode: "cpu_fp32", speed: 1, temperature: 1, top_k: 5, top_p: 1,
      pause_length: 0.3, num_threads: 4, idle_unload_seconds: 300, text_language: "zh", ...clone(channel.options || {}) };
    delete options.noise_scale;
    let voices = channel.local_voice_catalog || [];
    const selected = options.voice || "official-base";
    const voiceOptions = selection => `${!voices.some(v => v.voice_id === selection) ? `<option value="${escapeHtml(selection)}">${escapeHtml(selection)} · 未安装</option>` : ""}
      ${voices.map(v => `<option value="${escapeHtml(v.voice_id)}" ${v.voice_id === selection ? "selected" : ""} ${v.status === "not_verified" ? "" : "disabled"}>${escapeHtml(v.label)}${v.status === "not_verified" ? "" : " · 尚未准备完成"}</option>`).join("")}`;
    const labels = {
      cpu_fp32: "CPU FP32",
      gpu_fp32: "GPU FP32（NVIDIA CUDA）",
      gpu_fp16: "GPU FP16（NVIDIA CUDA）",
    };
    const readDependencyCheck = value => value?.schema_version === 1 && typeof value.available === "boolean"
      && Array.isArray(value.modes) && Array.isArray(value.missing) ? value : null;
    let dependencyCheck = readDependencyCheck(modelState.channels.sovits_dependencies);
    let dependencyChecking = false, dependencyGeneration = 0, dependencyError = "";
    const dependenciesReady = () => dependencyCheck?.available === true && !dependencyChecking;
    const runtimeModes = () => dependencyCheck?.available ? dependencyCheck.modes : null;
    const modeUnavailable = mode => Boolean(runtimeModes() && !runtimeModes().includes(mode));
    const applyCatalog = (catalog, observedDependencyGeneration) => {
      // A delayed catalog read must not overwrite the result of a newer explicit check.
      if (observedDependencyGeneration === dependencyGeneration && !dependencyChecking)
        dependencyCheck = readDependencyCheck(catalog.sovits_dependencies);
      modelState.channels = { ...catalog, sovits_dependencies: dependencyCheck };
    };
    const modeOptions = mode => `${!labels[mode] ? `<option value="${escapeHtml(mode)}" selected disabled>旧推理档位不支持，请重新选择</option>` : ""}${Object.entries(labels).map(([key, label]) => `<option value="${key}" ${key === mode ? "selected" : ""} ${modeUnavailable(key) ? "disabled" : ""}>${escapeHtml(label)}${modeUnavailable(key) ? " · 当前环境不可用" : ""}</option>`).join("")}`;
    const numeric = [
      ["speed", "语速", 0.5, 2, 0.05], ["temperature", "采样温度", 0.1, 2, 0.05],
      ["top_k", "候选数量", 1, 100, 1], ["top_p", "累计概率", 0.01, 1, 0.01],
      ["pause_length", "句间停顿（秒）", 0, 2, 0.1],
      ["num_threads", "CPU 线程", 1, 32, 1], ["idle_unload_seconds", "空闲卸载（秒）", 30, 3600, 30],
    ];
    box.innerHTML = `<header class="settings-group-head"><div><h2>GPT-SoVITS</h2><p>Minimal Native</p></div>
      <fieldset id="sovitsTestControls" class="managedEditor settings-actions" aria-label="模型连接测试" disabled>${channel.models.map(model => modelConnectionTestHtml(channel, model)).join("")}</fieldset></header>
      <div class="settings-group-body sovitsEditor"><section class="settings-group sovitsCurrentSettings" aria-labelledby="sovitsCurrentTitle">
      <header><div><h3 id="sovitsCurrentTitle">音色与推理</h3><p id="sovitsSavedVoice">当前已保存音色：${escapeHtml(selected)}</p></div>
      <button id="sovitsDependencyCheck" class="secondary" type="button" aria-describedby="sovitsRuntimeState">检查依赖</button></header>
      <div class="settings-field-grid"><label class="settings-field"><span>音色</span><select id="sovitsVoice">${voiceOptions(selected)}</select></label>
      <div class="settings-actions"><button id="sovitsRefresh" class="secondary" type="button" title="刷新音色列表" aria-label="刷新音色列表"><svg width="18" height="18" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="M3 12a9 9 0 0 1 9-9 9.75 9.75 0 0 1 6.74 2.74L21 8"/><path d="M21 3v5h-5"/><path d="M21 12a9 9 0 0 1-9 9 9.75 9.75 0 0 1-6.74-2.74L3 16"/><path d="M8 16H3v5"/></svg></button><button id="sovitsImport" class="secondary" type="button">打开模型目录</button></div>
      <label class="settings-field"><span>推理方式</span><select id="sovitsMode" aria-describedby="sovitsModeNote">${modeOptions(options.mode)}</select><small id="sovitsModeNote"></small></label></div>
      <div class="sovitsReadiness"><div><span>推理环境</span><div id="sovitsRuntimeState" class="status" role="status"></div></div>
      <div><span>所选声库</span><div id="sovitsAvailability" class="status" role="status"></div><div id="sovitsWeightsState" class="muted"></div></div>
      <div><span>参考音频</span><div id="sovitsReferenceState" class="status" role="status"></div></div></div>
      <p id="sovitsDependencyIssue" class="status bad" role="alert" hidden></p></section>
      <details id="sovitsReferenceOverride" class="advancedFields"><summary id="sovitsReferenceSummary">设置参考音频与文本</summary>
        <label id="sovitsCustomReferenceOption" class="toggleOption"><input id="sovitsUseCustomReference" type="checkbox">替换声库自带参考</label>
        <div id="sovitsReferenceFields" class="settings-field-grid"><input id="sovitsReferenceAudio" type="hidden"><span id="sovitsReferenceFileName" class="status"></span>
        <div class="settings-actions"><button id="sovitsChooseReference" class="secondary" type="button" disabled>选择 PCM WAV 文件</button><input id="sovitsReferenceFile" type="file" accept=".wav,audio/wav,audio/x-wav" hidden></div>
        <label class="settings-field"><span>参考文本</span><textarea id="sovitsReferenceText" maxlength="2000"></textarea></label>
        <label class="settings-field"><span>参考语言</span><select id="sovitsReferenceLanguage"><option value="zh">中文</option><option value="en">英文</option></select></label></div>
        <div id="sovitsReferenceImportState" class="status" role="status"></div>
      </details><details id="sovitsPreparePanel" class="advancedFields sovitsImportSection"><summary id="sovitsPrepareSummary">导入个人双权重</summary>
        <div class="settings-field-grid"><div class="settings-field"><span>GPT（.ckpt，最大 1 GiB）</span><button id="sovitsGptFile" class="secondary" type="button">选择 GPT 权重</button><small id="sovitsGptFileName" class="sovitsImportFileName"></small></div>
        <div class="settings-field"><span>SoVITS（.pth，最大 1 GiB）</span><button id="sovitsWeightFile" class="secondary" type="button">选择 SoVITS 权重</button><small id="sovitsWeightFileName" class="sovitsImportFileName"></small></div></div>
        <details class="advancedFields"><summary>随权重保存参考（可选）</summary><div class="settings-field-grid">
          <div class="settings-field"><span>参考音频（PCM WAV）</span><div class="settings-actions"><button id="sovitsImportReferenceFile" class="secondary" type="button">选择参考音频</button><button id="sovitsClearImportReference" class="secondary" type="button" hidden>移除参考音频</button></div><small id="sovitsImportReferenceFileName" class="sovitsImportFileName"></small></div>
          <label class="settings-field"><span>对应文本</span><textarea id="sovitsImportReferenceText" maxlength="2000"></textarea></label>
          <label class="settings-field"><span>参考语言</span><select id="sovitsImportReferenceLanguage"><option value="zh">中文</option><option value="en">英文</option></select></label>
        </div></details>
        <div id="sovitsPendingFilesState" class="status" role="status"></div>
        <div id="sovitsPrepareAvailability" class="status" role="status"></div>
        <div id="sovitsPrepareState" class="status" role="status" aria-live="polite"></div>
        <details id="sovitsPrepareDiagnostics" class="importDiagnostics" hidden><summary>诊断信息</summary><pre id="sovitsPrepareDiagnosticText"></pre></details>
        <div class="settings-actions"><button id="sovitsPrepareStart" type="button" disabled>导入声库</button><button id="sovitsPrepareCancel" class="secondary" type="button" disabled>取消导入</button><button id="sovitsPrepareRefresh" class="secondary" type="button" title="刷新导入状态" aria-label="刷新导入状态"></button></div>
      </details>
      <details class="advancedFields"><summary>推理参数</summary><div class="settings-field-grid">
      ${numeric.map(([key,label,min,max,step]) => `<label class="settings-field"><span>${label}</span><input id="sovits-${key}" type="number" min="${min}" max="${max}" step="${step}" value="${escapeHtml(options[key])}"></label>`).join("")}
      <label class="settings-field"><span>文本语言</span><select id="sovitsTextLanguage">${[["zh","中文"],["en","英文"],["auto","自动"]].map(([id,label]) => `<option value="${id}" ${id === options.text_language ? "selected" : ""}>${label}</option>`).join("")}</select></label>
      </div></details><footer class="settings-actions settings-savebar"><button id="sovitsSave" type="button" disabled>保存推理设置</button><span id="sovitsState" class="status" role="status" aria-live="polite"></span></footer></div>`;
    bindModelConnectionTests(box, channel);
    const references = clone(options.references || {});
    const referencePanel = byId("sovitsReferenceOverride");
    const currentEditor = () => modelState.isCurrent?.() !== false && byId("sovitsReferenceOverride") === referencePanel && referencePanel.isConnected;
    let shownVoice = selected, referenceImporting = false;
    const preparePanel = byId("sovitsPreparePanel");
    let prepareCapabilities = null, prepareTask = null, prepareSubmitting = false, preparePicking = false, prepareCancelling = false, prepareReconciling = false,
      prepareRecovery = false, prepareTimer = null, observedActiveTask = null, taskFiles = null, rejectedFiles = null,
      prepareRead = null, prepareRevision = 0, settingsSaving = false;
    const pickerAvailable = typeof beichenSettingsLocalPickerAvailable === "function" && beichenSettingsLocalPickerAvailable();
    const pickButtons = { gpt: "sovitsGptFile", sovits: "sovitsWeightFile", reference: "sovitsImportReferenceFile" };
    const selectedFiles = {};
    const currentFiles = () => Object.keys(pickButtons).map(slot => selectedFiles[slot]);
    const sameFiles = selection => selection && currentFiles().every((file, index) => file === selection[index]);
    const isActiveTask = task => Boolean(task && !["succeeded", "failed", "cancelled"].includes(task.state));
    modelState.onCleanup?.(() => { if (prepareTimer !== null) clearTimeout(prepareTimer); });
    const leaveGuard = () => !currentEditor() ? null : prepareSubmitting || preparePicking || referenceImporting || settingsSaving
      ? { kind: "block", message: "正在选择文件、提交导入或保存设置，请等待结果后再切换页面。" }
      : currentFiles().some(Boolean)
        ? { kind: "confirm", message: "离开将清除本页待导入文件的选择；已提交的声库任务会继续，是否离开？" } : null;
    modelState.onBeforeLeave?.(leaveGuard);
    modelState.setLeaveGuard?.(leaveGuard);
    modelState.setHostLeaveGuard?.(() => currentEditor() && (prepareCancelling || prepareReconciling)
      ? { kind: "block", message: "正在核对声库导入操作。" } : null);
    byId("sovitsPrepareRefresh").innerHTML = byId("sovitsRefresh").innerHTML;
    const showModeAvailability = () => {
      const mode = byId("sovitsMode").value;
      const modes = runtimeModes();
      byId("sovitsMode").innerHTML = modeOptions(mode);
      byId("sovitsMode").value = mode;
      byId("sovitsModeNote").textContent = modeUnavailable(mode)
        ? "所选 " + (labels[mode] || mode) + " 在当前独立环境中不可用；请选择已声明档位或安装匹配环境。"
        : modes === null ? "运行档位尚未核实。"
        : modes.every(item => item === "cpu_fp32") ? "已检查的环境仅支持 CPU FP32；导入验证使用 CPU。"
        : "已检查的环境包含 GPU 运行库；CUDA 设备与实际合成尚未验证。导入验证使用 CPU。";
    };
    showModeAvailability();
    const prepareMessages = {
      "model.dependency_check_required": "请先检查 SoVITS 依赖。",
      "model.inference_runtime_missing": "推理环境未安装或当前无法使用。请在易辰设置的“运行环境（依赖）”页安装缺少的组件，重启后复查。",
      "model.import_path_invalid": "受管运行时或准备路径异常，未改用其他解释器。",
      "model.local_desktop_required": "请在本机易辰桌面设置中选择并导入双权重。",
      "model.import_file_invalid": "请选择符合格式和大小限制的完整文件。",
      "model.import_source_invalid": "只能导入本机普通文件，不能通过链接或重解析路径导入。",
      "model.import_source_unavailable": "所选文件无法读取，请重新选择。",
      "model.import_source_changed": "所选文件在导入前或复制时发生变化，请重新选择。",
      "model.import_selection_expired": "本机文件选择已失效，请重新选择文件。",
      "model.import_copy_failed": "未能将所选文件完整复制到声库准备目录，原文件未修改。",
      "model.prepare_busy": "已有导入任务，请等待完成或取消后再试。",
      "beichen.settings.sovits_picker_busy": "已有文件选择窗口，请先完成当前选择。",
      "beichen.settings.bridge.unsupported_action": "当前桌面版本不支持本机文件导入。",
      "model.inference_runtime_incompatible": "需要独立的原生推理环境；原 ONNX 环境不可用于当前路线。",
      "model.native_weights_rejected": "权重未通过受限安全读取，没有执行模型内的程序。",
      "model.native_pair_incompatible": "两权重不是当前支持的 v2ProPlus 配对，未安装音色。",
      "model.weights_required": "请选择 GPT .ckpt 与 SoVITS .pth 两个文件。",
      "model.reference_text_required": "请为参考音频填写逐字对应的文本。",
      "model.selection_unavailable": "权重已安装，但目标服务连接当前无法使用，尚不能确认是否选中。请刷新模型设置。",
      "model.selection_readback_failed": "权重已安装，但选中回读未确认；请刷新模型设置。",
      "model.import_space_insufficient": "本机可用空间不足；没有安装或替换声库。",
      "model.prepare_recovery_required": "上次导入被中断，需要先恢复本机导入任务；未擦除旧文件或启动新任务。",
      "model.prepare_cleanup_failed": "导入进程已结束，但临时文件清理未确认。可再次取消以重试清理。",
      "model.import_platform_unsupported": "当前声库导入配置仅支持 Windows。",
      "model.voice_duplicate": "音色 ID 已存在，原声库未被覆盖。",
    };
    const prepareError = code => prepareMessages[code] || "声库导入未成功；原声库和当前音色保持不变。";
    const showPrepare = () => {
      if (!currentEditor()) return;
      const capability = prepareCapabilities?.native_pair, taskActive = isActiveTask(prepareTask);
      const busy = preparePicking || prepareSubmitting || prepareCancelling || prepareReconciling || taskActive;
      if (prepareTask?.state === "failed" && observedActiveTask === prepareTask.task_id && sameFiles(taskFiles)
        && ["model.native_weights_rejected", "model.native_pair_incompatible", "model.import_source_changed",
          "model.import_source_invalid", "model.import_source_unavailable"].includes(prepareTask.error)) rejectedFiles = taskFiles;
      const chosen = currentFiles().slice(0, 2).filter(Boolean);
      const rejected = sameFiles(rejectedFiles);
      const failedSelection = prepareTask?.state === "failed" && sameFiles(taskFiles);
      byId("sovitsPendingFilesState").textContent = chosen.length
        ? taskActive ? "所选权重正在导入。" : failedSelection ? "本次所选文件导入失败；文件选择已保留。"
          : `已选择 ${chosen.length}/2 个权重文件，尚未导入；保存推理设置不会安装声库。`
        : "请选择 GPT 与 SoVITS 两个原始权重文件。";
      if (taskActive) observedActiveTask = prepareTask.task_id;
      byId("sovitsPrepareStart").disabled = Boolean(!pickerAvailable || busy || referenceImporting || settingsSaving || prepareRecovery || !dependenciesReady() || !capability?.available || chosen.length !== 2 || rejected);
      byId("sovitsPrepareStart").title = rejected ? "这组文件未通过验证，请更换文件后再导入" : "";
      byId("sovitsPrepareCancel").disabled = !taskActive || prepareCancelling;
      byId("sovitsSave").disabled = Boolean(busy) || referenceImporting || settingsSaving || !dependenciesReady() || modeUnavailable(byId("sovitsMode").value);
      byId("sovitsRefresh").disabled = Boolean(busy) || referenceImporting;
      for (const [slot, id] of Object.entries(pickButtons)) {
        byId(id).disabled = !pickerAvailable || busy;
        byId(id + "Name").textContent = selectedFiles[slot]?.file_name || "未选择文件";
      }
      byId("sovitsClearImportReference").hidden = !selectedFiles.reference;
      for (const id of ["sovitsClearImportReference", "sovitsImportReferenceText", "sovitsImportReferenceLanguage"])
        byId(id).disabled = busy;
      byId("sovitsPrepareAvailability").textContent = prepareRecovery ? prepareError("model.prepare_recovery_required")
        : !pickerAvailable ? prepareError("model.local_desktop_required")
        : !dependenciesReady() ? dependencyChecking ? "正在检查依赖。" : "请先检查 SoVITS 依赖。"
        : !capability ? "正在确认导入任务状态。" : capability.available
        ? "独立环境已发现，可安全检查两权重；导入不代表已通过实际合成。"
        : prepareError(capability.code);
      if (!prepareTask || prepareSubmitting || preparePicking) return;
      const state = byId("sovitsPrepareState");
      const phases = { copying: "复制本机文件", checking_weights: "检查两权重", publishing: "安装音色", selecting_voice: "保存并回读当前音色" };
      const files = prepareTask.files || [];
      const bytes = files.reduce((sum, file) => sum + file.size_bytes, 0);
      const copied = files.reduce((sum, file) => sum + file.received_bytes, 0);
      state.className = "status" + (prepareTask.state === "failed" ? " bad" : "");
      state.setAttribute?.("role", prepareTask.state === "failed" ? "alert" : "status");
      state.textContent = prepareTask.state === "succeeded" && prepareTask.selected ? "导入结束时已安装并保存选中 · 实际推理待验证"
        : prepareTask.state === "succeeded" ? "权重安装结果未确认选中，请刷新设置。"
        : prepareTask.state === "cancelled" ? "已取消导入，未安装声库。"
        : prepareTask.state === "failed" ? "最近导入失败：" + prepareError(prepareTask.error) + (rejected ? "请更换这组权重后再导入。" : "")
        : prepareTask.state === "stopping" ? (prepareTask.error === "model.prepare_cleanup_failed" ? prepareError(prepareTask.error) : "正在停止，等待导入进程退出确认。")
        : prepareTask.state === "copying" ? "正在复制本机文件" + (bytes > 0 ? " " + Math.floor(copied / bytes * 100) + "%" : "") + "；离开页面不会停止已提交的导入。"
        : prepareTask.state === "uploading" ? "文件上传尚未完成，可取消后重新选择。"
        : (phases[prepareTask.phase] || "正在验证声库") + "；离开页面不会停止已提交的导入。";
      byId("sovitsPrepareDiagnostics").hidden = prepareTask.state !== "failed";
      byId("sovitsPrepareSummary").textContent = "导入个人双权重" + (prepareTask.state === "failed" ? " · 最近导入失败" : busy ? " · 任务进行中" : "");
      byId("sovitsPrepareDiagnosticText").textContent = [
        "任务：" + prepareTask.task_id,
        "阶段：" + (phases[prepareTask.phase] || prepareTask.phase || "未返回"),
        "错误：" + (prepareTask.error || "未返回分类"),
        ...files.map(file => `${file.slot === "gpt" ? "GPT" : file.slot === "sovits" ? "SoVITS" : "参考"}：${file.file_name}`),
      ].join("\n");
    };
    const refreshPrepare = async () => {
      if (!currentEditor() || prepareSubmitting || prepareCancelling) return;
      if (prepareRead) return prepareRead;
      const button = byId("sovitsPrepareRefresh"), state = byId("sovitsPrepareState");
      button.disabled = true;
      const observedDependencyGeneration = dependencyGeneration;
      const observedPrepareRevision = prepareRevision;
      prepareRead = (async () => {
      try {
        const result = await api("/api/llm/sovits/imports");
        if (!currentEditor() || observedPrepareRevision !== prepareRevision) return;
        if (observedDependencyGeneration === dependencyGeneration) prepareCapabilities = result.capabilities;
        prepareRecovery = result.recovery_required === true;
        prepareTask = result.tasks?.find(isActiveTask) || result.tasks?.at(-1) || null;
        showPrepare();
        if (prepareTask?.state === "succeeded" && prepareTask.selected && observedActiveTask === prepareTask.task_id && shownVoice !== prepareTask.voice_id) {
          const channels = await api("/api/llm/channels");
          if (!currentEditor() || observedPrepareRevision !== prepareRevision) return;
          const updated = channels.channels?.find(item => item.channel_id === channel.channel_id);
          if (updated?.options?.voice !== prepareTask.voice_id) throw new Error("当前音色回读与导入结果不一致，请刷新模型设置。");
          applyCatalog(channels, observedDependencyGeneration);
          modelState.selectedChannel = updated;
          renderSovitsEditor(box, updated);
          renderRoleChannelList();
          byId("sovitsState").textContent = "两权重已安装并持久选中；参考与实际合成仍需就绪。";
          return;
        }
        schedulePrepare();
      } catch (error) { if (currentEditor() && observedPrepareRevision === prepareRevision) { state.textContent = "导入状态读取失败：" + error.message; state.className = "status bad"; } }
      finally { prepareRead = null; if (currentEditor()) button.disabled = false; }
      })();
      return prepareRead;
    };
    const schedulePrepare = () => {
      if (prepareTimer !== null) clearTimeout(prepareTimer);
      prepareTimer = null;
      if (currentEditor() && preparePanel.open && prepareTask && ["copying", "preparing", "stopping"].includes(prepareTask.state))
        prepareTimer = setTimeout(refreshPrepare, 1000);
    };
    preparePanel.ontoggle = () => {
      if (!preparePanel.open) { if (prepareTimer !== null) clearTimeout(prepareTimer); prepareTimer = null; return; }
      return refreshPrepare();
    };
    if (!voices.some(voice => voice.voice_id === selected && voice.status === "not_verified")) preparePanel.open = true;
    byId("sovitsPrepareRefresh").onclick = refreshPrepare;
    const showPrepareIssue = (label, error) => {
      const state = byId("sovitsPrepareState");
      state.textContent = label + (prepareMessages[error.code || error.message] || error.message);
      state.className = "status bad";
      state.setAttribute?.("role", "alert");
    };
    for (const [slot, id] of Object.entries(pickButtons)) byId(id).onclick = async () => {
      if (!currentEditor() || byId(id).disabled) return;
      preparePicking = true;
      showPrepare();
      const state = byId("sovitsPrepareState");
      state.className = "status";
      state.textContent = "等待本机文件选择…";
      state.setAttribute?.("role", "status");
      let failure = null;
      try {
        const result = await beichenSettingsHostRequest("sovits_import", { action: "pick", slot });
        if (!currentEditor() || result === null) return;
        if (result?.slot !== slot || !/^[a-f0-9]{32}$/.test(result.selection_ref) || typeof result.file_name !== "string")
          throw new Error("model.import_file_invalid");
        selectedFiles[slot] = result;
        rejectedFiles = taskFiles = null;
      } catch (error) { failure = error; }
      finally {
        preparePicking = false;
        if (currentEditor()) {
          state.textContent = "";
          showPrepare();
          if (failure) showPrepareIssue("选择文件失败：", failure);
        }
      }
    };
    byId("sovitsClearImportReference").onclick = () => {
      if (!currentEditor() || byId("sovitsClearImportReference").disabled) return;
      delete selectedFiles.reference;
      rejectedFiles = taskFiles = null;
      showPrepare();
    };
    byId("sovitsPrepareCancel").onclick = async () => {
      if (!currentEditor() || !isActiveTask(prepareTask) || prepareCancelling) return;
      prepareCancelling = true;
      prepareRevision++;
      showPrepare();
      let failure = null;
      try {
        const result = await api("/api/llm/sovits/imports/cancel", jsonBody({ task_id: prepareTask.task_id }));
        if (currentEditor()) prepareTask = result;
      } catch (error) { failure = error; }
      finally {
        prepareCancelling = false;
        if (currentEditor()) {
          showPrepare();
          schedulePrepare();
          if (failure) showPrepareIssue("取消尚未确认：", failure);
        }
      }
    };
    byId("sovitsPrepareStart").onclick = async () => {
      if (!currentEditor() || byId("sovitsPrepareStart").disabled) return;
      const payload = { action: "start", channel_id: channel.channel_id,
        selections: Object.fromEntries(Object.entries(selectedFiles).map(([slot, item]) => [slot, item.selection_ref])) };
      if (selectedFiles.reference) {
        const text = byId("sovitsImportReferenceText").value.trim();
        if (!text) { showPrepareIssue("导入未开始：", new Error("model.reference_text_required")); return; }
        payload.reference = { text, language: byId("sovitsImportReferenceLanguage").value };
      }
      const state = byId("sovitsPrepareState");
      let failure = null;
      taskFiles = currentFiles();
      prepareSubmitting = true;
      prepareRevision++;
      showPrepare();
      state.className = "status";
      state.textContent = "正在创建本机声库导入任务…";
      state.setAttribute?.("role", "status");
      try {
        const task = await beichenSettingsHostRequest("sovits_import", payload);
        if (!task?.task_id) throw new Error("model.prepare_failed");
        prepareTask = task;
        observedActiveTask = task.task_id;
      } catch (error) {
        failure = error;
        if ((error.code || error.message) === "model.import_selection_expired") {
          for (const slot of Object.keys(selectedFiles)) delete selectedFiles[slot];
          taskFiles = null;
        }
      } finally {
        prepareSubmitting = false;
        prepareReconciling = failure !== null;
        if (currentEditor()) {
          showPrepare();
          schedulePrepare();
          if (failure) {
            // Read back an uncertain submission; do not cancel or replay it blindly.
            if (prepareRead) await prepareRead;
            await refreshPrepare();
            prepareReconciling = false;
            if (currentEditor()) {
              showPrepare();
              if (!isActiveTask(prepareTask)) showPrepareIssue("导入未确认：", failure);
            }
          }
        }
      }
    };
    showPrepare();
    const rememberReference = () => {
      const audio = byId("sovitsReferenceAudio").value.trim(), text = byId("sovitsReferenceText").value.trim();
      if (byId("sovitsUseCustomReference").checked && (audio || text)) references[shownVoice] = { audio, text, language: byId("sovitsReferenceLanguage").value };
      else delete references[shownVoice];
    };
    const showReferenceState = () => {
      const voice = voices.find(item => item.voice_id === shownVoice);
      const audio = byId("sovitsReferenceAudio").value.trim();
      byId("sovitsReferenceFileName").textContent = audio ? audio.split("/").at(-1) : "未选择参考音频";
      byId("sovitsReferenceState").textContent = voice?.status !== "not_verified" ? "参考：选择已安装的声库后配置"
        : !byId("sovitsUseCustomReference").checked && voice?.reference?.audio && voice.reference.text
        ? "使用声库自带参考：音频与文本已配置"
        : "参考：音频" + (audio ? "已选择" : "未选择") + "，对应文本" + (byId("sovitsReferenceText").value.trim() ? "已填写" : "未填写");
    };
    const canChooseReference = () => dependenciesReady() && !referenceImporting
      && byId("sovitsUseCustomReference").checked && voices.some(voice => voice.voice_id === shownVoice && voice.status === "not_verified");
    const showVoiceAvailability = () => {
      const voice = voices.find(v => v.voice_id === shownVoice);
      const modelAvailable = voice?.status === "not_verified";
      const available = modelAvailable && voice.modes?.includes(byId("sovitsMode").value) && !modeUnavailable(byId("sovitsMode").value);
      byId("sovitsAvailability").textContent = !voice ? "双权重未安装，请选择官方底模或导入个人权重"
        : !modelAvailable ? "双权重不完整、旧声库不支持或音色 ID 重复"
        : !available ? "两权重已安装，所选推理档位不可用"
        : "两权重已安装；实际合成仍待验证";
      byId("sovitsWeightsState").textContent = modelAvailable
        ? "GPT：" + (voice.weights?.gpt || "未确认") + " · SoVITS：" + (voice.weights?.sovits || "未确认") : "";
    };
    const showReference = () => {
      const voice = voices.find(v => v.voice_id === shownVoice);
      const reference = references[shownVoice] || {};
      const modelAvailable = voice?.status === "not_verified";
      const embeddedReference = Boolean(voice?.reference?.audio && voice.reference.text);
      byId("sovitsReferenceAudio").value = reference.audio || "";
      byId("sovitsReferenceText").value = reference.text || "";
      byId("sovitsReferenceLanguage").value = reference.language || voice?.reference?.language || "zh";
      const custom = Boolean(references[shownVoice]) || (modelAvailable && !embeddedReference);
      byId("sovitsUseCustomReference").checked = custom;
      byId("sovitsUseCustomReference").disabled = !modelAvailable;
      byId("sovitsCustomReferenceOption").hidden = !embeddedReference;
      byId("sovitsReferenceFields").hidden = !custom || !modelAvailable;
      referencePanel.open = custom && modelAvailable;
      byId("sovitsReferenceSummary").textContent = embeddedReference ? "替换参考（可选）" : modelAvailable ? "添加参考音频与对应文本" : "参考音频与文本";
      showReferenceState();
      byId("sovitsReferenceImportState").textContent = "PCM WAV，最大 8 MiB；导入后仍需保存当前设置。";
      byId("sovitsChooseReference").disabled = !canChooseReference();
      showVoiceAvailability();
    };
    byId("sovitsVoice").onchange = () => { rememberReference(); shownVoice = byId("sovitsVoice").value; showReference(); };
    byId("sovitsMode").onchange = () => { rememberReference(); showReference(); showModeAvailability(); showPrepare(); };
    showReference();
    byId("sovitsUseCustomReference").onchange = () => {
      if (byId("sovitsUseCustomReference").checked) {
        references[shownVoice] ||= { audio: "", text: "", language: byId("sovitsReferenceLanguage").value };
      } else delete references[shownVoice];
      showReference();
    };
    for (const id of ["sovitsReferenceText", "sovitsReferenceLanguage"])
      byId(id).oninput = () => { byId("sovitsUseCustomReference").checked = true; showReferenceState(); };
    byId("sovitsChooseReference").onclick = () => {
      if (!currentEditor() || !canChooseReference()) return;
      byId("sovitsReferenceFile").value = "";
      byId("sovitsReferenceFile").click();
    };
    byId("sovitsReferenceFile").oncancel = () => {
      byId("sovitsReferenceImportState").textContent = "已取消选择，未写入参考文件。";
    };
    byId("sovitsReferenceFile").onchange = async event => {
      const file = event.target.files?.[0];
      const state = byId("sovitsReferenceImportState"), button = byId("sovitsChooseReference");
      if (!file) { state.textContent = "已取消选择，未写入参考文件。"; return; }
      if (!currentEditor() || !canChooseReference()) return;
      const targetVoice = shownVoice;
      try {
        if (!/\.wav$/i.test(file.name)) throw new Error("请选择未压缩 PCM WAV 文件，不支持 MP3 等格式");
        if (!file.size || file.size > 8 * 1024 * 1024) throw new Error("参考文件须大于 0 且不超过 8 MiB");
        referenceImporting = true;
        button.disabled = true;
        byId("sovitsSave").disabled = true;
        byId("sovitsRefresh").disabled = true;
        state.textContent = "正在保存参考文件...";
        state.className = "status";
        const content = await new Promise((resolve, reject) => {
          const reader = new FileReader();
          reader.onload = () => resolve(String(reader.result).split(",")[1]);
          reader.onerror = () => reject(new Error("文件读取失败，请重新选择"));
          reader.onabort = () => reject(new Error("文件读取已取消，未写入参考文件"));
          reader.readAsDataURL(file);
        });
        if (!currentEditor()) return;
        const imported = await api("/api/llm/sovits/references/import", jsonBody({ voice_id: targetVoice, file_name: file.name, content_base64: content }));
        if (imported.voice_id !== targetVoice || !/^references\/reference-[a-f0-9]{32}\.wav$/.test(imported.audio))
          throw new Error("参考文件保存结果与所选声库不一致");
        if (!currentEditor()) return;
        if (shownVoice === targetVoice) {
          byId("sovitsReferenceAudio").value = imported.audio;
          byId("sovitsUseCustomReference").checked = true;
          rememberReference();
          showReferenceState();
          state.textContent = "已导入 " + imported.file_name + "；保存设置后生效。";
        } else {
          references[targetVoice] = { ...(references[targetVoice] || { text: "", language: "zh" }), audio: imported.audio };
          state.textContent = "已导入 " + targetVoice + " 的参考文件；当前音色未更改。";
        }
        modelState.markDirty?.();
        bindModelConnectionTests(box, channel, false);
      } catch (error) {
        if (currentEditor()) { state.textContent = "参考文件未确认：" + error.message; state.className = "status bad"; }
      } finally {
        referenceImporting = false;
        if (currentEditor()) {
          button.disabled = !canChooseReference();
          byId("sovitsRefresh").disabled = false;
          showPrepare();
        }
      }
    };
    byId("sovitsImport").onclick = async () => {
      const button = byId("sovitsImport"), state = byId("sovitsState");
      button.disabled = true;
      try {
        const result = await api("/api/llm/sovits/open-model-directory", jsonBody({}));
        if (result.opened !== true) throw new Error("系统未接受打开目录请求");
        if (currentEditor()) { state.textContent = "已请求打开模型目录；此操作不导入或转换权重。"; state.className = "status"; }
      } catch (error) { if (currentEditor()) { state.textContent = "无法打开模型目录，可重试：" + error.message; state.className = "status bad"; } }
      finally { if (currentEditor()) button.disabled = false; }
    };
    const showDependencies = () => {
      const button = byId("sovitsDependencyCheck"), issue = byId("sovitsDependencyIssue");
      const health = modelState.channels.runtime?.channels?.[channel.channel_id];
      button.disabled = dependencyChecking;
      button.textContent = dependencyChecking ? "正在检查…" : dependencyCheck ? "依赖复查" : "检查依赖";
      byId("sovitsRuntimeState").textContent = dependencyChecking ? "正在检查 SoVITS 依赖。"
        : !dependencyCheck ? "请检查依赖。"
        : !dependencyCheck.available ? "依赖检查未通过。"
        : health?.verified_inference === true ? "依赖检查通过 · 实际推理已验证"
        : "依赖检查通过 · 实际合成待验证";
      const names = { "sovits-environment": "SoVITS 独立运行环境", "sovits-program": "随包推理程序", "nltk-data": "NLTK 语言资源" };
      const missing = dependencyCheck?.missing.map(item => Object.hasOwn(names, item) ? names[item] : item).join("、");
      const remedy = dependencyCheck?.code === "runtime_program_invalid"
        ? "请用对应版本的安装程序修复随包文件；设置页的补全操作只处理推理环境。"
        : "请在易辰设置的“运行环境（依赖）”页安装缺少的组件，完成后重启易辰并手动复查。";
      issue.textContent = [dependencyError, !dependencyChecking && missing ? `缺少或不可用：${missing}。${remedy}` : ""].filter(Boolean).join(" ");
      issue.hidden = !issue.textContent;
      byId("sovitsTestControls").disabled = !dependenciesReady();
      byId("sovitsChooseReference").disabled = !canChooseReference();
      showModeAvailability();
      showVoiceAvailability();
      showPrepare();
    };
    byId("sovitsDependencyCheck").onclick = async () => {
      if (!currentEditor() || dependencyChecking) return;
      dependencyChecking = true;
      dependencyError = "";
      showDependencies();
      let refreshImportCapabilities = false;
      try {
        const result = readDependencyCheck(await api("/api/llm/sovits/dependencies/check", { ...jsonBody({}), settingsViewOwned: false }));
        if (!currentEditor()) return;
        if (!result) throw new Error("model.dependency_check_failed");
        refreshImportCapabilities = result.available && !prepareCapabilities?.native_pair?.available;
        dependencyCheck = result;
        dependencyGeneration++;
        modelState.channels = { ...modelState.channels, sovits_dependencies: result };
      } catch (error) {
        if (!currentEditor()) return;
        const code = String(error.message).split(":", 1)[0];
        dependencyError = code === "model.dependency_check_busy" ? "已有依赖检查在进行，请稍后手动复查。"
          : code === "model.dependency_check_timeout" ? "依赖检查超时，保留上次已保存状态。"
          : code === "model.dependency_check_save_failed" ? "检查结果未能保存，保留上次已保存状态。"
          : "未能确认本次依赖检查，保留上次已保存状态。";
      } finally {
        dependencyChecking = false;
        if (currentEditor()) showDependencies();
      }
      if (refreshImportCapabilities && preparePanel.open) {
        if (prepareRead) await prepareRead;
        if (currentEditor()) await refreshPrepare();
      }
    };
    const updateCatalog = freshChannel => {
      // A refresh or settings save does not consume native file selections.
      const referenceOpen = referencePanel.open;
      rememberReference();
      voices = freshChannel.local_voice_catalog || [];
      byId("sovitsVoice").innerHTML = voiceOptions(shownVoice);
      byId("sovitsVoice").value = shownVoice;
      showReference();
      referencePanel.open = referenceOpen;
      showDependencies();
    };
    byId("sovitsRefresh").onclick = async () => {
      const button = byId("sovitsRefresh"); button.disabled = true;
      try {
        const observedDependencyGeneration = dependencyGeneration;
        const fresh = await api("/api/llm/channels");
        if (!currentEditor()) return;
        const found = fresh.channels.find(c => c.channel_id === channel.channel_id);
        if (!found) throw new Error("该服务连接已不存在");
        applyCatalog(fresh, observedDependencyGeneration);
        updateCatalog(found);
        if (preparePanel.open) await refreshPrepare();
        if (currentEditor()) { byId("sovitsState").textContent = "音色状态已刷新；未提交的文件与参数已保留。"; byId("sovitsState").className = "status"; }
      } catch (error) { if (currentEditor()) { byId("sovitsState").textContent = "刷新失败：" + error.message; button.disabled = false; } }
      finally { if (currentEditor()) showPrepare(); }
    };
    byId("sovitsSave").onclick = async () => {
      if (settingsSaving || !currentEditor() || !dependenciesReady()) return;
      const button = byId("sovitsSave"), state = byId("sovitsState"); button.disabled = true;
      let submittedRequest = false;
      try {
        if (referenceImporting) throw new Error("请等待参考文件保存完成");
        if (!labels[byId("sovitsMode").value]) throw new Error("旧推理档位不支持，请选择原生 CPU FP32、GPU FP32 或 GPU FP16。");
        if (modeUnavailable(byId("sovitsMode").value)) throw new Error("所选推理档位在当前独立环境中不可用，请手动选择已声明档位或安装匹配环境");
        rememberReference();
        if (byId("sovitsUseCustomReference").checked && (!byId("sovitsReferenceAudio").value.trim() || !byId("sovitsReferenceText").value.trim()))
          throw new Error("自定义参考必须同时选择音频并填写其对应文本");
        const submitted = { ...options, references, voice: shownVoice, mode: byId("sovitsMode").value, text_language: byId("sovitsTextLanguage").value };
        numeric.forEach(([key]) => { submitted[key] = Number(byId("sovits-" + key).value); });
        const enabled = true;
        settingsSaving = true;
        state.className = "status";
        state.textContent = "正在保存并核对推理设置...";
        await api("/api/llm/channels", jsonBody({ ...channel, original_channel_id: channel.channel_id, api_key: "", options: submitted, enabled }));
        submittedRequest = true;
        const observedDependencyGeneration = dependencyGeneration;
        const confirmed = await api("/api/llm/channels");
        const saved = confirmed.channels.find(c => c.channel_id === channel.channel_id);
        const equal = (a,b) => a && b && typeof a === "object" && typeof b === "object"
          ? Object.keys(a).length === Object.keys(b).length && Object.keys(a).every(k => equal(a[k], b[k])) : a === b;
        if (!saved || saved.enabled !== enabled || !equal(submitted, saved.options)) throw new Error("提交已完成，但参数回读不一致");
        if (!currentEditor()) return;
        applyCatalog(confirmed, observedDependencyGeneration); modelState.selectedChannel = saved;
        channel = saved;
        modelState.markSaved?.();
        bindModelConnectionTests(box, saved);
        updateCatalog(saved); renderRoleChannelList();
        byId("sovitsSavedVoice").textContent = "当前已保存音色：" + saved.options.voice;
        byId("sovitsState").textContent = "参数已保存并回读确认；推理可用性以实际运行结果为准";
      } catch (error) { if (currentEditor()) { state.textContent = (submittedRequest ? "设置已提交，但回读未确认：" : "保存失败：") + error.message + "；当前输入已保留。"; state.className = "status bad"; } }
      finally { settingsSaving = false; if (currentEditor()) showPrepare(); }
    };
    showDependencies();
  };
  return { renderVitsEditor, renderSovitsEditor };
}
