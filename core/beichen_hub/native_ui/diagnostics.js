async function loadTrace(host = app, isCurrent = () => true) {
  if (!isCurrent()) return;
  host.innerHTML =
    '<div class="settingsPageHeader"><div><h2>记录与记忆</h2><p>模块二正式记忆、共享系统诊断与主动笔记已拆分展示。此入口不读取旧短期记忆或旧笔记表，也不提供写入。</p></div></div><section class="surface recordsPanel"><header class="sectionHeader"><div><h3>星识数据</h3><p>正式数据库子页与共享诊断页使用各自真实数据源；不可用状态会保留诊断引用，不会以旧表替代。</p></div></header><div class="sectionBody"><div class="toolbar"><button class="secondary xingshiDataLink" data-dataset="system_log">共享系统诊断</button><button class="secondary xingshiDataLink" data-dataset="formal_memory">正式记忆</button><button class="secondary xingshiDataLink" data-dataset="notebook">主动笔记</button></div></div></section>';
  host.querySelectorAll(".xingshiDataLink").forEach(
    (button) =>
      (button.onclick = () => {
        const dataset = button.dataset.dataset;
        location.href =
          "/xingshi/data?dataset=" +
          encodeURIComponent(dataset) +
          location.hash;
      }),
  );
}
async function loadTerminal(host = app, isCurrent = () => true) {
  const viewScope = typeof captureSettingsView === "function" ? captureSettingsView() : { isCurrent: () => true, onCleanup: () => {} };
  const parentIsCurrent = isCurrent;
  isCurrent = () => viewScope.isCurrent() && parentIsCurrent();
  host.innerHTML = `<div class="settingsPageHeader"><div><h2>运行终端</h2><p>终端只读取运行 trace，
    不领取响应，也不会改变中枢状态。</p></div><div class="pageIntroActions">
    <button id="refresh" class="secondary">手动刷新</button><button id="auto" class="secondary">
    开启自动刷新</button></div></div><div id="state" class="status"></div>
    <section class="surface terminalPanel"><header class="sectionHeader"><div><h3>终端日志</h3>
      <p>最近 100 条运行行记录。</p></div></header><div class="sectionBody"><pre id="terminalBox" class="terminalConsole"></pre></div></section>
    <section class="surface terminalPanel"><header class="sectionHeader"><div><h3>工作流记录</h3>
      <p>按当前缓存记录分页查看 trace 标识。</p></div></header><div class="sectionBody"><div id="trace" class="tableScroll"></div><div id="pager" class="tablePager"></div></div></section>
    <section class="surface terminalPanel"><header class="sectionHeader"><div><h3>正式记忆</h3>
      <p>正式记忆不再从终端读取旧短期表。</p></div></header><div class="sectionBody"><div id="memory" class="tableScroll"></div><div id="memoryPager" class="tablePager"></div></div></section>`;
  const refresh = byId("refresh"),
    auto = byId("auto"),
    state = byId("state");
  const terminalBox = byId("terminalBox"),
    trace = byId("trace"),
    memory = byId("memory"),
    pager = byId("pager");
  const memoryPager = byId("memoryPager");
  let timer = null,
    page = 0,
    lastTrace = [],
    memoryPage = 0, reading = false;
  viewScope.onCleanup(() => { if (timer) clearInterval(timer); timer = null; });
  const renderMemoryPage = async (requestedPage) => {
    memoryPage = Math.max(0, requestedPage);
    memory.innerHTML =
      '<p class="muted">请在“星识数据 / 正式记忆”子页面查看 PostgreSQL 正式记录。</p>';
    memoryPager.innerHTML = "";
  };
  const render = async () => {
    if (!isCurrent() || reading) return;
    reading = true;
    refresh.disabled = true;
    try {
    const value = await api("/api/terminal?limit=220");
    if (!isCurrent() || !terminalBox.isConnected) return;
    lastTrace = value.trace_records;
    const terminalLines =
      value.terminal_lines && value.terminal_lines.length
        ? value.terminal_lines
        : value.trace_records
            .slice(-100)
            .map((item) => ({
              line:
                `[${item.timestamp}] ${item.category} ${item.name} ${item.severity}` +
                `${item.run_id ? " run=" + item.run_id : ""}${item.tool_call_id ? " tool=" + item.tool_call_id : ""}`,
            }));
    terminalBox.textContent = terminalLines
      .slice(-100)
      .map((item) => item.line)
      .join("\n");
    terminalBox.scrollTop = terminalBox.scrollHeight;
    const pageSize = 10;
    const total = Math.max(1, Math.ceil(lastTrace.length / pageSize));
    if (page >= total) page = total - 1;
    const pageItems = lastTrace.slice(
      page * pageSize,
      page * pageSize + pageSize,
    );
    trace.innerHTML = pageItems.length
      ? `<table><thead><tr><th>时间</th>
      <th>类别</th><th>名称</th><th>Run</th><th>Invocation</th><th>Tool</th>
      </tr></thead><tbody>${pageItems
        .map(
          (item) => `<tr>
      <td>${escapeHtml(item.timestamp)}</td><td>${escapeHtml(item.category)}</td>
      <td>${escapeHtml(item.name + " / " + item.severity)}</td>
      <td>${escapeHtml(item.run_id || "")}</td>
      <td>${escapeHtml(item.invocation_id || "")}</td>
      <td>${escapeHtml(item.tool_call_id || "")}</td></tr>`,
        )
        .join("")}
      </tbody></table>`
      : '<p class="muted">暂无工作流记录。</p>';
    pager.innerHTML = `<button id="prevPage" class="secondary">上一页</button>
      <span>第 ${page + 1} / ${total} 页，每页 10 条</span>
      <button id="nextPage" class="secondary">下一页</button>`;
    byId("prevPage").onclick = () => {
      page = Math.max(0, page - 1);
      return refresh.onclick();
    };
    byId("nextPage").onclick = () => {
      page = Math.min(total - 1, page + 1);
      return refresh.onclick();
    };
    await renderMemoryPage(memoryPage);
    state.textContent = "最后刷新 " + new Date().toLocaleTimeString();
    } finally {
      reading = false;
      if (isCurrent()) refresh.disabled = false;
    }
  };
  refresh.onclick = () =>
    render().catch((error) => {
      if (isCurrent()) state.textContent = "日志读取失败：" + error.message;
    });
  auto.onclick = () => {
    if (timer) {
      clearInterval(timer);
      timer = null;
      auto.textContent = "开启自动刷新";
      return;
    }
    timer = setInterval(
      () =>
        render().catch((error) => {
          if (isCurrent()) state.textContent = "日志读取失败：" + error.message;
        }),
      2000,
    );
    auto.textContent = "关闭自动刷新";
    render().catch((error) => {
      if (isCurrent()) state.textContent = "日志读取失败：" + error.message;
    });
  };
  await render();
}
