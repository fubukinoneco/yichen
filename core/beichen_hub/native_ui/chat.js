async function loadChat() {
  const settings = await api("/api/settings");
  const selected = settings.selected;
  app.innerHTML = `<div class="pageShell"><header class="pageIntro"><div><h2>原生对话</h2>
    <p>直接通过北辰当前主路由提交消息，并在本页领取结构化响应。</p></div></header>
    <section class="surface chatSurface"><div class="chatRouteGrid">
      <div><label>当前路由</label><div id="routeState" class="status"></div></div>
      <div><label>会话 ID</label><input id="session" value="native-session"></div></div>
      <div id="messages" class="messages" aria-live="polite"></div>
      <div class="chatComposer"><label for="text">当前消息</label>
        <textarea id="text" placeholder="输入发送给 ${escapeHtml(assistantName)} 的当前消息"></textarea>
        <div class="chatActions"><input id="chatFiles" type="file" multiple>
          <button id="recordAudio" type="button" class="secondary">开始录音</button>
          <button id="clearAttachments" type="button" class="secondary">清空附件</button></div>
        <div id="attachmentState" class="muted">未选择附件</div>
        <div class="chatActions"><button id="transcribeAudio" type="button" class="secondary" disabled>识别音频附件</button>
          <button id="synthesizeSpeech" type="button" class="secondary">生成语音</button></div>
        <div id="speechState" class="muted"></div>
        <audio id="speechPreview" class="hidden" controls></audio>
        <a id="speechDownload" class="hidden" download>下载生成的语音</a>
        <div id="interactionState" class="status hidden"></div>
        <div id="interactionActions" class="chatActions hidden">
          <button id="interactionAccept" type="button">同意</button>
          <button id="interactionReject" type="button" class="secondary">拒绝</button>
          <button id="interactionCancel" type="button" class="secondary">取消本次交互</button></div>
        <div class="chatActions"><button id="send">发送</button><button id="poll" class="secondary">手动领取响应</button>
          <span id="state" class="muted"></span></div></div></section></div>`;
  const routeState = byId("routeState"),
    session = byId("session"),
    messages = byId("messages");
  const text = byId("text"),
    send = byId("send"),
    poll = byId("poll"),
    state = byId("state");
  const chatFiles = byId("chatFiles"),
    recordAudio = byId("recordAudio");
  const clearAttachments = byId("clearAttachments"),
    attachmentState = byId("attachmentState");
  const transcribeAudio = byId("transcribeAudio"),
    synthesizeSpeech = byId("synthesizeSpeech");
  const speechState = byId("speechState"),
    speechPreview = byId("speechPreview");
  const speechDownload = byId("speechDownload");
  const interactionState = byId("interactionState"),
    interactionActions = byId("interactionActions");
  const interactionAccept = byId("interactionAccept"),
    interactionReject = byId("interactionReject");
  const interactionCancel = byId("interactionCancel");
  let attachments = [],
    mediaRecorder = null,
    recordedChunks = [],
    recordingStream = null;
  let speechObjectUrl = null,
    pendingInteraction = null;
  routeState.textContent = selected
    ? selected.channel_id + " / " + selected.model_id
    : "没有可用路由";
  const append = (kind, text, meta = "") => {
    const node = document.createElement("div");
    node.className = "message " + kind;
    node.textContent = (meta ? meta + "\\n" : "") + text;
    messages.appendChild(node);
    messages.scrollTop = messages.scrollHeight;
  };
  const renderPendingInteraction = () => {
    const pending = pendingInteraction;
    interactionState.classList.toggle("hidden", !pending);
    interactionActions.classList.toggle("hidden", !pending);
    interactionAccept.classList.toggle(
      "hidden",
      !pending || pending.kind !== "confirmation",
    );
    interactionReject.classList.toggle(
      "hidden",
      !pending || pending.kind !== "confirmation",
    );
    interactionCancel.classList.toggle("hidden", !pending);
    if (!pending) {
      interactionState.textContent = "";
      session.disabled = false;
      return;
    }
    interactionState.textContent =
      (pending.kind === "confirmation" ? "等待明确确认：" : "等待补充输入：") +
      pending.prompt;
    session.disabled = true;
  };
  const rememberInteraction = (response, item, responseSession) => {
    if (!item || !["input_request", "confirmation_request"].includes(item.kind))
      return;
    pendingInteraction = {
      run_id: response.run_id,
      interaction_id: item.interaction_id,
      kind: item.kind === "input_request" ? "input" : "confirmation",
      prompt: item.prompt || "",
      session_id: responseSession || session.value || "native-session",
    };
    renderPendingInteraction();
  };
  const receive = async (runId = null, tries = 1, responseSession = null) => {
    for (let index = 0; index < tries; index++) {
      const runQuery = runId ? "&run_id=" + encodeURIComponent(runId) : "";
      const value = await api(
        "/api/responses?consumer_id=native-ui&limit=20" + runQuery,
      );
      for (const delivery of value.deliveries) {
        const response = delivery.response;
        for (const item of response.items || [])
          rememberInteraction(response, item, responseSession);
        append(
          response.kind === "error" ? "error" : "assistant",
          responseText(response),
          `${response.kind} · run ${response.run_id}`,
        );
        await api(
          "/api/responses/ack",
          jsonBody({
            response_id: response.response_id,
            consumer_id: value.consumer_id,
            lease_id: delivery.lease_id,
          }),
        );
        if (!runId || response.run_id === runId) return true;
      }
      if (index + 1 < tries)
        await new Promise((resolve) => setTimeout(resolve, 1000));
    }
    return false;
  };
  const submitInteractionDecision = async (decision) => {
    const pending = pendingInteraction;
    if (!pending) return;
    interactionActions
      .querySelectorAll("button")
      .forEach((button) => (button.disabled = true));
    state.textContent = "正在续接 run " + pending.run_id + "...";
    try {
      const submitted = await api(
        "/api/chat",
        jsonBody({
          text: "",
          session_id: pending.session_id,
          interaction_response: {
            run_id: pending.run_id,
            interaction_id: pending.interaction_id,
            kind: pending.kind,
            decision,
          },
        }),
      );
      pendingInteraction = null;
      renderPendingInteraction();
      const received = await receive(submitted.run_id, 90, pending.session_id);
      state.textContent = received
        ? "交互已续接并收到响应"
        : "交互已续接，暂未收到终态响应";
    } catch (error) {
      append("error", error.message);
      state.textContent = "交互续接失败";
    } finally {
      interactionActions
        .querySelectorAll("button")
        .forEach((button) => (button.disabled = false));
    }
  };
  interactionAccept.onclick = () => submitInteractionDecision("accepted");
  interactionReject.onclick = () => submitInteractionDecision("rejected");
  interactionCancel.onclick = () => submitInteractionDecision("cancelled");
  const renderAttachments = () => {
    attachmentState.textContent = attachments.length
      ? attachments
          .map(
            (item) =>
              item.file_name +
              " (" +
              item.media_type +
              ", " +
              item.size_bytes +
              " B)",
          )
          .join(" · ")
      : "未选择附件";
    transcribeAudio.disabled = !attachments.some(
      (item) => item.media_type === "audio",
    );
  };
  const fileBase64 = (file) =>
    new Promise((resolve, reject) => {
      const reader = new FileReader();
      reader.onerror = () => reject(reader.error || new Error("附件读取失败"));
      reader.onload = () =>
        resolve(String(reader.result || "").split(",", 2)[1] || "");
      reader.readAsDataURL(file);
    });
  const mediaType = (file) =>
    file.type.startsWith("image/")
      ? "image"
      : file.type.startsWith("audio/")
        ? "audio"
        : file.type.startsWith("video/")
          ? "video"
          : "file";
  const uploadFile = async (file) => {
    if (file.size <= 0 || file.size > 16 * 1024 * 1024)
      throw new Error("测试附件必须在 1 B 到 16 MiB 之间");
    const uploaded = await api(
      "/api/test/attachments",
      jsonBody({
        file_name: file.name || "recording.webm",
        mime_type: file.type || "application/octet-stream",
        media_type: mediaType(file),
        content_base64: await fileBase64(file),
      }),
    );
    attachments.push(uploaded);
    renderAttachments();
  };
  chatFiles.onchange = async () => {
    chatFiles.disabled = true;
    state.textContent = "正在载入附件...";
    try {
      for (const file of chatFiles.files || []) await uploadFile(file);
      state.textContent = "附件已就绪";
    } catch (error) {
      append("error", error.message);
      state.textContent = "附件载入失败";
    } finally {
      chatFiles.value = "";
      chatFiles.disabled = false;
    }
  };
  clearAttachments.onclick = () => {
    attachments = [];
    renderAttachments();
  };
  transcribeAudio.onclick = async () => {
    const audio = attachments.find((item) => item.media_type === "audio");
    if (!audio) return;
    transcribeAudio.disabled = true;
    speechState.textContent = "正在识别音频...";
    try {
      const result = await api(
        "/api/test/speech/transcribe",
        jsonBody({ attachment_id: audio.attachment_id }),
      );
      text.value = result.text || "";
      append("system", result.text || "[空转写]", "语音识别");
      speechState.textContent = "转写已填入当前消息";
    } catch (error) {
      append("error", error.message);
      speechState.textContent = "语音识别失败";
    } finally {
      transcribeAudio.disabled = !attachments.some(
        (item) => item.media_type === "audio",
      );
    }
  };
  synthesizeSpeech.onclick = async () => {
    const message = text.value.trim();
    if (!message) {
      speechState.textContent = "请先在当前消息中输入要生成的文字";
      return;
    }
    synthesizeSpeech.disabled = true;
    speechState.textContent = "正在生成语音...";
    try {
      const generated = await api(
        "/api/test/speech/synthesize",
        jsonBody({ text: message }),
      );
      const response = await fetch(generated.content_url, {
        headers: accessToken ? { "X-Yichen-Embed-Token": accessToken } : {},
      });
      if (!response.ok) throw new Error("语音文件读取失败");
      const blob = await response.blob();
      if (speechObjectUrl) URL.revokeObjectURL(speechObjectUrl);
      speechObjectUrl = URL.createObjectURL(blob);
      speechPreview.src = speechObjectUrl;
      speechPreview.classList.remove("hidden");
      speechDownload.href = speechObjectUrl;
      speechDownload.download = generated.file_name || "speech.wav";
      speechDownload.classList.remove("hidden");
      speechState.textContent = "语音已生成，可播放或下载";
    } catch (error) {
      append("error", error.message);
      speechState.textContent = "语音生成失败";
    } finally {
      synthesizeSpeech.disabled = false;
    }
  };
  window.addEventListener("beforeunload", () => {
    if (speechObjectUrl) URL.revokeObjectURL(speechObjectUrl);
  });
  recordAudio.onclick = async () => {
    if (mediaRecorder && mediaRecorder.state === "recording") {
      mediaRecorder.stop();
      return;
    }
    try {
      if (
        !navigator.mediaDevices?.getUserMedia ||
        typeof MediaRecorder === "undefined"
      )
        throw new Error("当前浏览器不支持录音");
      recordingStream = await navigator.mediaDevices.getUserMedia({
        audio: true,
      });
      recordedChunks = [];
      mediaRecorder = new MediaRecorder(recordingStream);
      mediaRecorder.ondataavailable = (event) => {
        if (event.data.size) recordedChunks.push(event.data);
      };
      mediaRecorder.onstop = async () => {
        recordAudio.disabled = true;
        recordAudio.textContent = "正在载入录音";
        try {
          const type = mediaRecorder.mimeType || "audio/webm";
          await uploadFile(
            new File(recordedChunks, "recording-" + Date.now() + ".webm", {
              type,
            }),
          );
          state.textContent = "录音已作为音频附件载入";
        } catch (error) {
          append("error", error.message);
          state.textContent = "录音载入失败";
        } finally {
          recordingStream?.getTracks().forEach((track) => track.stop());
          recordingStream = null;
          mediaRecorder = null;
          recordAudio.disabled = false;
          recordAudio.textContent = "开始录音";
        }
      };
      mediaRecorder.start();
      recordAudio.textContent = "停止录音";
      state.textContent = "正在录音...";
    } catch (error) {
      recordingStream?.getTracks().forEach((track) => track.stop());
      recordingStream = null;
      append("error", error.message);
    }
  };
  poll.onclick = () =>
    receive(null, 1).catch((error) => append("error", error.message));
  send.onclick = async () => {
    const message = text.value.trim();
    if (!message && !attachments.length) return;
    if (pendingInteraction?.kind === "confirmation") {
      state.textContent = "当前等待明确确认，请使用同意、拒绝或取消按钮";
      return;
    }
    const resumed = pendingInteraction;
    append(
      "user",
      message || "[仅附件]",
      attachments.length ? "附件 " + attachments.length + " 个" : "",
    );
    text.value = "";
    send.disabled = true;
    state.textContent = "中枢处理中...";
    try {
      const submitted = await api(
        "/api/chat",
        jsonBody({
          text: message,
          session_id: resumed?.session_id || session.value || "native-session",
          attachment_ids: attachments.map((item) => item.attachment_id),
          interaction_response: resumed
            ? {
                run_id: resumed.run_id,
                interaction_id: resumed.interaction_id,
                kind: resumed.kind,
              }
            : undefined,
        }),
      );
      pendingInteraction = null;
      renderPendingInteraction();
      attachments = [];
      renderAttachments();
      state.textContent = "已提交 run " + submitted.run_id;
      const received = await receive(
        submitted.run_id,
        90,
        resumed?.session_id || session.value || "native-session",
      );
      if (!received) state.textContent = "暂未收到终态响应，可继续手动领取";
      else state.textContent = "响应已由 outbox 交付并 ACK";
    } catch (error) {
      append("error", error.message);
      state.textContent = "提交失败";
    } finally {
      send.disabled = false;
    }
  };
  text.addEventListener("keydown", (event) => {
    if (event.ctrlKey && event.key === "Enter") send.click();
  });
}
