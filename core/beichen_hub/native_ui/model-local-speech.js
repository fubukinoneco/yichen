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
    const health = modelState.channels.runtime?.channels?.[channel.channel_id] || {};
    const available = health.models?.vits_aishell3_zh_int8?.available === true;
    box.innerHTML = `<header class="sectionHeader"><h2>vits_aishell3_zh_int8</h2>
      ${modelConnectionTestHtml(channel, channel.models[0])}</header>
      <div class="sectionBody"><div class="status" role="status">${available ? "模型资源可用" : "模型资源尚未就绪"}</div>
      <div class="fieldGrid"><div class="field"><span>默认音色</span><strong id="vitsCurrentVoice"></strong></div>
      <label class="field"><span>CPU 线程</span><input id="vitsThreads" type="number" min="1" max="4" step="1" value="${escapeHtml(options.num_threads ?? 1)}"></label>
      <label class="field"><span>空闲卸载（秒）</span><input id="vitsIdle" type="number" min="30" max="3600" step="1" value="${escapeHtml(options.idle_unload_seconds ?? 300)}"></label></div>
      <details id="vitsVoiceSelector" class="advancedFields"><summary>选择音色</summary>
        <div class="fieldGrid"><label class="field"><span>音色编号（0–173）</span><input id="vitsVoiceNumber" type="number" min="0" max="173" step="1"></label>
        <div class="formActions"><button id="vitsVoiceLocate" class="secondary" type="button">定位编号</button><button id="vitsVoiceRetry" class="secondary" type="button">重新加载</button></div></div>
        <div id="vitsVoiceState" class="status" role="status"></div><div id="vitsVoiceList" class="fieldGrid"></div><div id="vitsVoicePager"></div>
      </details><div class="formActions"><button id="vitsSave" type="button">保存并热重载</button><span id="vitsState" class="status" role="status"></span></div></div>`;
    bindModelConnectionTests(box, channel);
    const selector = byId("vitsVoiceSelector");
    const voicePage = { page: 1, pageSize: DEFAULT_PAGE_SIZE };
    let loaded = false, loadGeneration = 0, saving = false;
    const currentEditor = () => modelState.isCurrent?.() !== false && byId("vitsVoiceSelector") === selector && selector.isConnected;
    const leaveGuard = () => currentEditor() && saving ? { kind: "block", message: "正在保存并核对音色设置，请等待结果。" } : null;
    modelState.onBeforeLeave?.(leaveGuard); modelState.setLeaveGuard?.(leaveGuard);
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
    box.innerHTML = `<header class="sectionHeader"><div><h2>GPT-SoVITS</h2><p>Minimal Native</p></div>
      <fieldset id="sovitsTestControls" class="managedEditor formActions" aria-label="模型连接测试" disabled>${channel.models.map(model => modelConnectionTestHtml(channel, model)).join("")}</fieldset></header>
      <div class="sectionBody sovitsEditor"><section class="settingsFormGroup sovitsCurrentSettings" aria-labelledby="sovitsCurrentTitle">
      <header><div><h3 id="sovitsCurrentTitle">音色与推理</h3><p id="sovitsSavedVoice">当前已保存音色：${escapeHtml(selected)}</p></div>
      <button id="sovitsDependencyCheck" class="secondary" type="button" aria-describedby="sovitsRuntimeState">检查依赖</button></header>
      <div class="fieldGrid"><label class="field"><span>音色</span><select id="sovitsVoice">${voiceOptions(selected)}</select></label>
      <div class="formActions"><button id="sovitsRefresh" class="secondary" type="button" title="刷新音色列表" aria-label="刷新音色列表"><svg width="18" height="18" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="M3 12a9 9 0 0 1 9-9 9.75 9.75 0 0 1 6.74 2.74L21 8"/><path d="M21 3v5h-5"/><path d="M21 12a9 9 0 0 1-9 9 9.75 9.75 0 0 1-6.74-2.74L3 16"/><path d="M8 16H3v5"/></svg></button><button id="sovitsImport" class="secondary" type="button">打开模型目录</button></div>
      <label class="field"><span>推理方式</span><select id="sovitsMode" aria-describedby="sovitsModeNote">${modeOptions(options.mode)}</select><small id="sovitsModeNote"></small></label></div>
      <div class="sovitsReadiness"><div><span>推理环境</span><div id="sovitsRuntimeState" class="status" role="status"></div></div>
      <div><span>所选声库</span><div id="sovitsAvailability" class="status" role="status"></div><div id="sovitsWeightsState" class="muted"></div></div>
      <div><span>参考音频</span><div id="sovitsReferenceState" class="status" role="status"></div></div></div>
      <p id="sovitsDependencyIssue" class="status bad" role="alert" hidden></p></section>
      <details id="sovitsReferenceOverride" class="advancedFields"><summary id="sovitsReferenceSummary">设置参考音频与文本</summary>
        <label id="sovitsCustomReferenceOption" class="toggleOption"><input id="sovitsUseCustomReference" type="checkbox">替换声库自带参考</label>
        <div id="sovitsReferenceFields" class="fieldGrid"><input id="sovitsReferenceAudio" type="hidden"><span id="sovitsReferenceFileName" class="status"></span>
        <div class="formActions"><button id="sovitsChooseReference" class="secondary" type="button" disabled>选择 PCM WAV 文件</button><input id="sovitsReferenceFile" type="file" accept=".wav,audio/wav,audio/x-wav" hidden></div>
        <label class="field"><span>参考文本</span><textarea id="sovitsReferenceText" maxlength="2000"></textarea></label>
        <label class="field"><span>参考语言</span><select id="sovitsReferenceLanguage"><option value="zh">中文</option><option value="en">英文</option></select></label></div>
        <div id="sovitsReferenceImportState" class="status" role="status"></div>
      </details><details id="sovitsPreparePanel" class="advancedFields sovitsImportSection"><summary id="sovitsPrepareSummary">导入个人双权重</summary>
        <div class="fieldGrid"><label class="field"><span>GPT（.ckpt，最大 1 GiB）</span><input id="sovitsGptFile" type="file" accept=".ckpt"></label>
        <label class="field"><span>SoVITS（.pth，最大 1 GiB）</span><input id="sovitsWeightFile" type="file" accept=".pth"></label></div>
        <details class="advancedFields"><summary>随权重保存参考（可选）</summary><div class="fieldGrid">
          <label class="field"><span>参考音频（PCM WAV）</span><input id="sovitsImportReferenceFile" type="file" accept=".wav,audio/wav,audio/x-wav"></label>
          <label class="field"><span>对应文本</span><textarea id="sovitsImportReferenceText" maxlength="2000"></textarea></label>
          <label class="field"><span>参考语言</span><select id="sovitsImportReferenceLanguage"><option value="zh">中文</option><option value="en">英文</option></select></label>
        </div></details>
        <div id="sovitsPendingFilesState" class="status" role="status"></div>
        <div id="sovitsPrepareAvailability" class="status" role="status"></div>
        <div id="sovitsPrepareState" class="status" role="status" aria-live="polite"></div>
        <details id="sovitsPrepareDiagnostics" class="importDiagnostics" hidden><summary>诊断信息</summary><pre id="sovitsPrepareDiagnosticText"></pre></details>
        <div class="formActions"><button id="sovitsPrepareStart" type="button" disabled>导入声库</button><button id="sovitsPrepareCancel" class="secondary" type="button" disabled>取消导入</button><button id="sovitsPrepareRefresh" class="secondary" type="button" title="刷新导入状态" aria-label="刷新导入状态"></button></div>
      </details>
      <details class="advancedFields"><summary>推理参数</summary><div class="fieldGrid">
      ${numeric.map(([key,label,min,max,step]) => `<label class="field"><span>${label}</span><input id="sovits-${key}" type="number" min="${min}" max="${max}" step="${step}" value="${escapeHtml(options[key])}"></label>`).join("")}
      <label class="field"><span>文本语言</span><select id="sovitsTextLanguage">${[["zh","中文"],["en","英文"],["auto","自动"]].map(([id,label]) => `<option value="${id}" ${id === options.text_language ? "selected" : ""}>${label}</option>`).join("")}</select></label>
      </div></details><footer class="formActions settingsSaveBar"><button id="sovitsSave" type="button" disabled>保存推理设置</button><span id="sovitsState" class="status" role="status" aria-live="polite"></span></footer></div>`;
    bindModelConnectionTests(box, channel);
    const references = clone(options.references || {});
    const referencePanel = byId("sovitsReferenceOverride");
    const currentEditor = () => modelState.isCurrent?.() !== false && byId("sovitsReferenceOverride") === referencePanel && referencePanel.isConnected;
    let shownVoice = selected, referenceImporting = false;
    const preparePanel = byId("sovitsPreparePanel");
    let prepareCapabilities = null, prepareTask = null, prepareUploading = false, prepareCancelled = false,
      prepareRecovery = false, prepareTimer = null, observedActiveTask = null, taskFiles = null, rejectedFiles = null,
      prepareRead = null, settingsSaving = false;
    const currentFiles = () => ["sovitsGptFile", "sovitsWeightFile"].map(id => byId(id).files?.[0]);
    const sameFiles = selection => selection && currentFiles().every((file, index) => file === selection[index]);
    modelState.onCleanup?.(() => { if (prepareTimer !== null) clearTimeout(prepareTimer); });
    const leaveGuard = () => !currentEditor() ? null : prepareUploading || referenceImporting || settingsSaving
      ? { kind: "block", message: "正在上传文件或保存设置，请等待结果后再切换页面。" }
      : currentFiles().some(Boolean) || byId("sovitsImportReferenceFile").files?.length
        ? { kind: "confirm", message: "离开将清除本页待导入文件的选择；已提交的声库任务会继续，是否离开？" } : null;
    modelState.onBeforeLeave?.(leaveGuard);
    modelState.setLeaveGuard?.(leaveGuard);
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
      "model.inference_runtime_missing": "推理环境未安装或不可用。运行 update-deps.bat 补全并重启后，请复查依赖。",
      "model.import_path_invalid": "受管运行时或准备路径异常，未改用其他解释器。",
      "model.inference_runtime_incompatible": "需要独立的原生推理环境；原 ONNX 环境不可用于当前路线。",
      "model.native_weights_rejected": "权重未通过受限安全读取，没有执行模型内的程序。",
      "model.native_pair_incompatible": "两权重不是当前支持的 v2ProPlus 配对，未安装音色。",
      "model.weights_required": "请选择 GPT .ckpt 与 SoVITS .pth 两个文件。",
      "model.reference_text_required": "请为参考音频填写逐字对应的文本。",
      "model.selection_unavailable": "权重已安装，但目标渠道不可用；未确认选中，请刷新模型设置。",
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
      const capability = prepareCapabilities?.native_pair, busy = prepareUploading || (prepareTask && !["succeeded", "failed", "cancelled"].includes(prepareTask.state));
      if (prepareTask?.state === "failed" && observedActiveTask === prepareTask.task_id && sameFiles(taskFiles)
        && ["model.native_weights_rejected", "model.native_pair_incompatible"].includes(prepareTask.error)) rejectedFiles = taskFiles;
      const chosen = currentFiles().filter(Boolean);
      const rejected = sameFiles(rejectedFiles);
      const failedSelection = prepareTask?.state === "failed" && sameFiles(taskFiles);
      byId("sovitsPendingFilesState").textContent = chosen.length
        ? busy ? "所选权重正在导入。" : failedSelection ? "本次所选文件导入失败；文件选择已保留，当前已保存音色未改变。"
          : `已选择 ${chosen.length}/2 个权重文件，尚未导入；保存推理设置不会安装声库。`
        : "请选择 GPT 与 SoVITS 两个原始权重文件。";
      if (busy && prepareTask) observedActiveTask = prepareTask.task_id;
      byId("sovitsPrepareStart").disabled = Boolean(busy || referenceImporting || settingsSaving || prepareRecovery || !dependenciesReady() || !capability?.available || chosen.length !== 2 || rejected);
      byId("sovitsPrepareStart").title = rejected ? "这组文件未通过验证，请更换文件后再导入" : "";
      byId("sovitsPrepareCancel").disabled = !busy;
      byId("sovitsSave").disabled = Boolean(busy) || referenceImporting || settingsSaving || !dependenciesReady() || modeUnavailable(byId("sovitsMode").value);
      byId("sovitsRefresh").disabled = Boolean(busy) || referenceImporting;
      for (const id of ["sovitsGptFile", "sovitsWeightFile", "sovitsImportReferenceFile", "sovitsImportReferenceText", "sovitsImportReferenceLanguage"])
        byId(id).disabled = Boolean(busy);
      byId("sovitsPrepareAvailability").textContent = prepareRecovery ? prepareError("model.prepare_recovery_required")
        : !dependenciesReady() ? dependencyChecking ? "正在检查依赖。" : "请先检查 SoVITS 依赖。"
        : !capability ? "正在确认导入任务状态。" : capability.available
        ? "独立环境已发现，可安全检查两权重；导入不代表已通过实际合成。"
        : prepareError(capability.code);
      if (!prepareTask || prepareUploading) return;
      const state = byId("sovitsPrepareState");
      const phases = { checking_weights: "检查两权重", publishing: "安装音色", selecting_voice: "保存并回读当前音色" };
      state.className = "status" + (prepareTask.state === "failed" ? " bad" : "");
      state.setAttribute?.("role", prepareTask.state === "failed" ? "alert" : "status");
      state.textContent = prepareTask.state === "succeeded" && prepareTask.selected ? "导入结束时已安装并保存选中 · 实际推理待验证"
        : prepareTask.state === "succeeded" ? "权重安装结果未确认选中，请刷新设置。"
        : prepareTask.state === "cancelled" ? "已取消导入，未安装声库。"
        : prepareTask.state === "failed" ? "最近导入失败：" + prepareError(prepareTask.error) + (rejected ? "请更换这组权重后再导入。" : "")
        : prepareTask.state === "stopping" ? (prepareTask.error === "model.prepare_cleanup_failed" ? prepareError(prepareTask.error) : "正在停止，等待导入进程退出确认。")
        : prepareTask.state === "uploading" ? "文件上传尚未完成，可取消后重新选择。"
        : (phases[prepareTask.phase] || "正在验证声库") + "；离开页面不会停止已提交的导入。";
      byId("sovitsPrepareDiagnostics").hidden = prepareTask.state !== "failed";
      byId("sovitsPrepareSummary").textContent = "导入个人双权重" + (prepareTask.state === "failed" ? " · 最近导入失败" : busy ? " · 任务进行中" : "");
      byId("sovitsPrepareDiagnosticText").textContent = [
        "任务：" + prepareTask.task_id,
        "阶段：" + (phases[prepareTask.phase] || prepareTask.phase || "未返回"),
        "错误：" + (prepareTask.error || "未返回分类"),
        ...(prepareTask.files || []).map(file => `${file.slot === "gpt" ? "GPT" : file.slot === "sovits" ? "SoVITS" : "参考"}：${file.file_name}`),
      ].join("\n");
    };
    const refreshPrepare = async () => {
      if (!currentEditor() || prepareUploading) return;
      if (prepareRead) return prepareRead;
      const button = byId("sovitsPrepareRefresh"), state = byId("sovitsPrepareState");
      button.disabled = true;
      const observedDependencyGeneration = dependencyGeneration;
      prepareRead = (async () => {
      try {
        const result = await api("/api/llm/sovits/imports");
        if (!currentEditor()) return;
        if (observedDependencyGeneration === dependencyGeneration) prepareCapabilities = result.capabilities;
        prepareRecovery = result.recovery_required === true;
        prepareTask = result.tasks?.find(task => !["succeeded", "failed", "cancelled"].includes(task.state)) || result.tasks?.at(-1) || null;
        showPrepare();
        if (prepareTask?.state === "succeeded" && prepareTask.selected && observedActiveTask === prepareTask.task_id && shownVoice !== prepareTask.voice_id) {
          const channels = await api("/api/llm/channels");
          if (!currentEditor()) return;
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
      } catch (error) { if (currentEditor()) { state.textContent = "导入状态读取失败：" + error.message; state.className = "status bad"; } }
      finally { prepareRead = null; if (currentEditor()) button.disabled = false; }
      })();
      return prepareRead;
    };
    const schedulePrepare = () => {
      if (prepareTimer !== null) clearTimeout(prepareTimer);
      prepareTimer = null;
      if (currentEditor() && preparePanel.open && prepareTask && ["preparing", "stopping"].includes(prepareTask.state))
        prepareTimer = setTimeout(refreshPrepare, 1000);
    };
    preparePanel.ontoggle = () => {
      if (!preparePanel.open) { if (prepareTimer !== null) clearTimeout(prepareTimer); prepareTimer = null; return; }
      return refreshPrepare();
    };
    if (!voices.some(voice => voice.voice_id === selected && voice.status === "not_verified")) preparePanel.open = true;
    byId("sovitsPrepareRefresh").onclick = refreshPrepare;
    for (const id of ["sovitsGptFile", "sovitsWeightFile"]) byId(id).onchange = () => { rejectedFiles = taskFiles = null; showPrepare(); };
    byId("sovitsPrepareCancel").onclick = async () => {
      prepareCancelled = true;
      if (!prepareTask) return;
      try {
        const result = await api("/api/llm/sovits/imports/cancel", jsonBody({ task_id: prepareTask.task_id }));
        if (currentEditor()) { prepareTask = result; showPrepare(); }
      } catch (error) { if (currentEditor()) { byId("sovitsPrepareState").textContent = "取消尚未确认：" + error.message; byId("sovitsPrepareState").className = "status bad"; } }
    };
    byId("sovitsPrepareStart").onclick = async () => {
      const selectedFiles = [["gpt", byId("sovitsGptFile").files?.[0]], ["sovits", byId("sovitsWeightFile").files?.[0]]];
      const referenceFile = byId("sovitsImportReferenceFile").files?.[0];
      if (referenceFile) selectedFiles.push(["reference", referenceFile]);
      const state = byId("sovitsPrepareState");
      let taskId = null, prepareSubmitted = false;
      try {
        if (!currentEditor() || !dependenciesReady() || prepareUploading || sameFiles(rejectedFiles)) return;
        if (!prepareCapabilities?.native_pair?.available) throw new Error("推理环境未就绪，当前不能验证或导入声库。");
        for (const [slot, file] of selectedFiles) {
          const suffix = { gpt: ".ckpt", sovits: ".pth", reference: ".wav" }[slot];
          const limit = slot === "reference" ? prepareCapabilities.max_reference_bytes : prepareCapabilities.max_weight_bytes;
          if (!file || !file.name.toLowerCase().endsWith(suffix) || file.size <= 0 || file.size > limit) throw new Error("请选择完整的 " + suffix + " 文件，并确认未超过大小限制。");
        }
        const payload = { kind: "native_pair", channel_id: channel.channel_id,
          files: selectedFiles.map(([slot, file]) => ({ slot, file_name: file.name, size_bytes: file.size })) };
        if (referenceFile) {
          const text = byId("sovitsImportReferenceText").value.trim();
          if (!text) throw new Error("请填写参考音频对应的文本，或暂不随权重保存参考。");
          payload.reference = { text, language: byId("sovitsImportReferenceLanguage").value };
        }
        taskFiles = currentFiles();
        prepareUploading = true; prepareCancelled = false; showPrepare();
        state.className = "status"; state.textContent = "正在创建本机声库导入任务...";
        prepareTask = await api("/api/llm/sovits/imports", jsonBody(payload));
        taskId = prepareTask.task_id;
        if (currentEditor()) showPrepare();
        const total = selectedFiles.reduce((sum, [, file]) => sum + file.size, 0);
        let received = 0;
        for (const [slot, file] of selectedFiles) for (let offset = 0; offset < file.size; offset += prepareCapabilities.chunk_bytes) {
          if (prepareCancelled) throw new Error("已取消文件上传。");
          const content = await new Promise((resolve, reject) => {
            const reader = new FileReader(); reader.onerror = () => reject(new Error("文件读取失败，请重新选择。"));
            reader.onabort = () => reject(new Error("已取消文件读取。"));
            reader.onload = () => { const encoded = String(reader.result || "").split(",", 2); encoded.length === 2 ? resolve(encoded[1]) : reject(new Error("文件内容读取失败。")); };
            reader.readAsDataURL(file.slice(offset, offset + prepareCapabilities.chunk_bytes));
          });
          if (prepareCancelled) throw new Error("已取消文件上传。");
          prepareTask = await api("/api/llm/sovits/imports/chunk", jsonBody({ task_id: taskId, slot, offset, content_base64: content }));
          received += Math.min(prepareCapabilities.chunk_bytes, file.size - offset);
          if (currentEditor()) state.textContent = "已上传 " + Math.floor(received / total * 100) + "%";
        }
        if (prepareCancelled) throw new Error("已取消文件上传。");
        prepareSubmitted = true;
        prepareTask = await api("/api/llm/sovits/imports/complete", jsonBody({ task_id: taskId }));
      } catch (error) {
        if (taskId && !prepareSubmitted && prepareTask?.state === "uploading") {
          try { prepareTask = await api("/api/llm/sovits/imports/cancel", jsonBody({ task_id: taskId })); } catch (_) { /* Keep the task visible for explicit cancellation after readback. */ }
        }
        if (currentEditor()) { state.textContent = "导入未确认：" + error.message; state.className = "status bad"; }
      } finally {
        prepareUploading = false;
        if (currentEditor()) {
          const failedMessage = state.className === "status bad" ? state.textContent : null;
          showPrepare();
          schedulePrepare();
          if (failedMessage) { state.textContent = failedMessage; state.className = "status bad"; }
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
        ? "请用对应版本的安装程序修复随包文件；update-deps.bat 只补运行依赖。"
        : "请运行安装目录中的 update-deps.bat，完成后重启易辰并手动复查。";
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
      // Keep the file inputs alive: a refresh or settings save is not an import.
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
        if (!found) throw new Error("渠道已不存在");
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
