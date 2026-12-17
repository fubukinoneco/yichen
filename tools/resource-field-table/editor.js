(function () {
  "use strict";

  const model = globalThis.fieldTableModel;
  const el = (id) => document.getElementById(id);
  const grid = el("grid");
  const search = el("search");
  const detail = el("detail");
  const workflow = el("workflow");
  const actions = [el("open"), el("download"), el("save")];
  let data = null;
  let originalText = "";
  let cleanData = "";
  let filename = "";
  let handle = null;
  let current = "fields";
  let dirty = false;
  let busy = false;
  let editor = null;
  let useFileInput = !window.isSecureContext || typeof window.showOpenFilePicker !== "function";

  const short = (key, label, hints) => ({ key, label, hints });
  const long = (key, label) => ({ key, label, type: "text" });
  const list = (key, label) => ({ key, label, type: "list" });
  const id = short("id", "ID");
  const name = short("label", "显示名");
  const template = short("template", "模板 ID", () => ["*", ...data.templates.map((row) => row.id)]);
  const meaning = long("meaning", "含义");
  const sites = list("sites", "检索站 ID");
  const condition = [short("when.field", "条件字段 ID", () => [...new Set(data.fields.map((row) => row.id))]),
    list("when.any", "条件命中词")];
  const identifiers = new Set(["id", "template", "field", "format"]);
  const sections = {
    fields: {
      label: "字段", defaults: { template: "*" },
      columns: [template, name, id, short("format", "格式"), short("group", "分组"), meaning],
      editor: [template, id, name, short("format", "格式", () => Object.keys(data.formats)),
        short("group", "分组"), short("summary", "列表摘要映射"), meaning,
        list("options", "选项"), list("examples", "示例"), sites, ...condition],
    },
    terms: {
      label: "词条", defaults: { mode: "append" },
      columns: [template, short("field", "字段 ID"), short("label", "显示词"), meaning, list("aliases", "别名"), sites],
      editor: [short("template", "模板 ID", () => data.templates.map((row) => row.id)),
        short("field", "字段 ID", () => [...new Set(data.fields.map((row) => row.id))]),
        short("label", "显示词"), short("mode", "检索站策略", () => ["append", "replace"]),
        meaning, list("aliases", "别名"), sites, ...condition],
    },
    templates: {
      label: "模板", columns: [id, name, short("browse", "浏览分组"), meaning, sites],
      editor: [id, name, short("browse", "浏览分组"), meaning, sites],
    },
    sites: {
      label: "检索站", columns: [id, name, short("address", "地址"), long("when", "适用情况"), long("search", "检索目标")],
      editor: [id, name, short("address", "地址"), short("alternative", "替代入口"), long("when", "适用情况"),
        meaning, long("search", "检索目标"), long("keep", "收录内容")],
    },
    workflow: { label: "填写流程" },
    formats: {
      label: "字段格式", map: true,
      columns: [short("key", "格式 ID"), long("value", "说明")],
      editor: [short("key", "格式 ID"), long("value", "说明")],
    },
    subjects: {
      label: "学科词表", map: true,
      columns: [short("key", "学科"), list("value", "子类")],
      editor: [short("key", "学科"), list("value", "子类")],
    },
  };

  function block(tag, text, className) {
    const node = document.createElement(tag);
    if (text !== undefined) node.textContent = text;
    if (className) node.className = className;
    return node;
  }

  function notice(text = "", error = false) {
    const node = el("notice");
    node.textContent = text;
    node.dataset.error = String(error);
    node.hidden = !text;
  }

  function confirmUnload(event) {
    event.preventDefault();
    event.returnValue = true;
  }

  function bar() {
    actions[0].disabled = busy;
    actions[1].disabled = busy || !data;
    actions[2].disabled = busy || !dirty || !handle?.createWritable;
    el("open").title = useFileInput ? "从本机读取；可下载改动副本" : "选择本机 JSON 文件";
    el("filename").textContent = filename || "未打开文件";
    const state = el("state");
    state.hidden = !data;
    state.dataset.dirty = String(dirty);
    state.textContent = (dirty ? "未保存" : "无改动") + (data && !handle?.createWritable ? " · 只能下载副本" : "");
  }

  function update(next) {
    data = next;
    dirty = JSON.stringify(data) !== cleanData;
    if (dirty) window.addEventListener("beforeunload", confirmUnload);
    else window.removeEventListener("beforeunload", confirmUnload);
    bar();
  }

  async function readFile(file, fileHandle) {
    const text = await file.text();
    const value = model.decode(text);
    originalText = text;
    cleanData = JSON.stringify(value);
    filename = file.name;
    handle = fileHandle;
    update(value);
    el("empty").hidden = true;
    el("workspace").hidden = false;
    search.value = "";
    render();
    notice();
  }

  function canReplace() {
    return !dirty || window.confirm("当前字段表有未保存的改动，仍要打开另一份文件吗？");
  }

  actions[0].addEventListener("click", async () => {
    if (!canReplace()) return;
    const file = el("file");
    if (useFileInput) {
      file.value = "";
      file.click();
      return;
    }
    try {
      busy = true;
      bar();
      const [next] = await window.showOpenFilePicker({
        types: [{ description: "JSON", accept: { "application/json": [".json"] } }],
      });
      if (next) await readFile(await next.getFile(), next);
    } catch (error) {
      if (error.name === "AbortError") return;
      if (error.name === "SecurityError" || error.name === "NotSupportedError") {
        useFileInput = true;
        notice("本浏览器未提供原文件写入入口。再点「打开 JSON」读取，可以下载修改后的副本。", true);
      } else {
        notice(`未打开文件：${error.message}`, true);
      }
    } finally {
      busy = false;
      bar();
    }
  });

  el("file").addEventListener("change", async (event) => {
    const [file] = event.target.files;
    if (!file) return;
    try {
      busy = true;
      bar();
      await readFile(file, null);
    } catch (error) {
      notice(`未打开文件：${error.message}`, true);
    } finally {
      busy = false;
      bar();
    }
  });

  function checkedText() {
    const issues = model.validate(data);
    if (!issues.length) return model.encode(data);
    const more = issues.length > 6 ? `\n另有 ${issues.length - 6} 项。` : "";
    notice(`有未修正的表定义，未写入文件：\n${issues.slice(0, 6).join("\n")}${more}`, true);
    return null;
  }

  actions[2].addEventListener("click", async () => {
    const text = checkedText();
    if (!text) return;
    const writtenData = JSON.stringify(data);
    try {
      busy = true;
      bar();
      await model.saveOriginal(handle, originalText, text);
      originalText = text;
      cleanData = writtenData;
      update(data);
      notice(dirty ? `已写入原文件：${filename}。仍有后来更改未保存。` : `已写入原文件：${filename}`);
    } catch (error) {
      notice(error.message, true);
    } finally {
      busy = false;
      bar();
    }
  });

  actions[1].addEventListener("click", () => {
    const text = checkedText();
    if (!text) return;
    const url = URL.createObjectURL(new Blob([text], { type: "application/json;charset=utf-8" }));
    const link = block("a");
    link.href = url;
    link.download = `${filename.replace(/\.json$/i, "")}-副本.json`;
    link.hidden = true;
    document.body.append(link);
    link.click();
    link.remove();
    setTimeout(() => URL.revokeObjectURL(url), 1000);
    notice("已请求下载副本，原文件未变化。");
  });

  const tabbar = el("sections");
  for (const [key, section] of Object.entries(sections)) {
    const button = block("button", section.label);
    button.type = "button";
    button.dataset.section = key;
    button.addEventListener("click", () => {
      current = key;
      search.value = "";
      render();
    });
    tabbar.append(button);
  }

  function tableValue(value) {
    if (value === undefined || value === null || value === "") return "\u2014";
    if (Array.isArray(value)) return value.length ? value.join("，") : "\u2014";
    if (typeof value === "object") return JSON.stringify(value);
    return String(value);
  }

  function controlValue(value, definition) {
    if (value === undefined) return "";
    if (definition.type === "list" && Array.isArray(value)) return value.join("\n");
    if (typeof value === "string") return value;
    return JSON.stringify(value, null, 2);
  }

  function render() {
    for (const button of tabbar.children) {
      if (button.dataset.section === current) button.setAttribute("aria-current", "page");
      else button.removeAttribute("aria-current");
    }
    const section = sections[current];
    const isWorkflow = current === "workflow";
    el("section-heading").textContent = section.label;
    el("list-actions").hidden = isWorkflow;
    el("row-count").hidden = isWorkflow;
    grid.hidden = isWorkflow;
    el("no-rows").hidden = true;
    workflow.hidden = !isWorkflow;
    if (isWorkflow) {
      workflow.elements.workflow.value = data.workflow;
      workflow.elements.delivery.value = controlValue(data.delivery, {});
      workflow.elements.commonSites.value = controlValue(data.commonSites, { type: "list" });
    } else renderRows();
  }

  function rowTitle(row) { return row.label || row.key || row.id || ""; }

  function renderRows() {
    const section = sections[current];
    const rows = section.map ? Object.entries(data[current]).map(([key, value]) => ({ key, value })) : data[current];
    const query = search.value.trim().toLocaleLowerCase();
    const headers = block("tr");
    for (const [name, className] of [["序号", "number"], ...section.columns.map((column) => [column.label]), ["操作", "action"]]) {
      const th = block("th", name, className);
      th.scope = "col";
      headers.append(th);
    }
    el("columns").replaceChildren(headers);
    const rendered = document.createDocumentFragment();
    let count = 0;
    for (const [index, row] of rows.entries()) {
      if (query && !JSON.stringify(row).toLocaleLowerCase().includes(query)) continue;
      count++;
      const tr = block("tr");
      tr.append(block("td", String(index + 1), "number"));
      for (const column of section.columns) {
        tr.append(block("td", tableValue(row[column.key]), identifiers.has(column.key) ? "identifier" : ""));
      }
      const edit = block("button", "编辑");
      edit.type = "button";
      edit.setAttribute("aria-label", `编辑${rowTitle(row) ? ` ${rowTitle(row)}` : `第 ${index + 1} 行`}`);
      edit.addEventListener("click", () => editRow(section.map ? row.key : index));
      const action = block("td", undefined, "action");
      action.append(edit);
      tr.append(action);
      rendered.append(tr);
    }
    el("rows").replaceChildren(rendered);
    el("row-count").textContent = query ? `${count} / ${rows.length} 行` : `${rows.length} 行`;
    el("no-rows").textContent = query ? "没有匹配的行" : "尚无记录";
    el("no-rows").hidden = count > 0;
  }

  search.addEventListener("input", renderRows);
  el("add").addEventListener("click", () => editRow(null));
  workflow.addEventListener("submit", (event) => event.preventDefault());
  workflow.addEventListener("input", ({ target }) => {
    const value = target.name === "commonSites" ? model.lines(target.value) : target.value;
    if (model.different(data, target.name, value)) update({ ...data, [target.name]: value });
  });

  function editRow(key) {
    const section = sections[current];
    const row = section.map ? { key, value: key === null ? undefined : data[current][key] } :
      key === null ? section.defaults || {} : data[current][key];
    const title = rowTitle(row);
    el("edit-title").textContent = key === null ? `新增${section.label}` : `编辑${section.label}${title ? `：${title}` : ""}`;
    el("remove").hidden = key === null;
    el("edit-error").hidden = true;
    const editorFields = el("edit-fields");
    editorFields.replaceChildren();
    const controls = section.editor.map((definition, index) => {
      const { key, label, type, hints } = definition;
      const hintText = type === "list" ? "每行一项" : key === "mode" ? "append 追加、replace 替换" :
        key === "template" && current === "fields" ? "* 表示通用字段" : "";
      const field = block("label", label, type ? "wide" : "");
      const input = block(type ? "textarea" : "input");
      input.name = key;
      if (type) input.rows = type === "list" ? 3 : 4;
      const value = key.startsWith("when.") ? row.when?.[key.slice(5)] : row[key];
      input.value = controlValue(value, definition);
      field.append(input);
      if (hintText) field.append(block("small", hintText));
      editorFields.append(field);
      if (hints) {
        const options = block("datalist");
        options.id = `suggestion-${index}`;
        input.setAttribute("list", options.id);
        for (const value of hints()) {
          const option = block("option");
          option.value = value;
          options.append(option);
        }
        editorFields.append(options);
      }
      return { definition, initial: input.value, input };
    });
    editor = { key, row, section, controls };
    detail.showModal();
    controls[0]?.input.focus();
  }

  el("edit").addEventListener("submit", (event) => {
    event.preventDefault();
    const { key, row, section, controls } = editor;
    const changes = key === null && !section.map ? { ...row } : {};
    const conditionChanges = {};
    for (const { definition, initial, input } of controls) {
      if (initial === input.value && key !== null) continue;
      const name = definition.key;
      const optional = name === "examples" || name === "alternative" || name.startsWith("when.") ||
        (name === "sites" && current === "fields");
      if (!input.value && initial === input.value && optional) continue;
      const changedValue = definition.type === "list" ? model.lines(input.value) :
        definition.type === "text" ? input.value : input.value.trim();
      const value = optional && !input.value.trim() ? undefined : changedValue;
      if (name.startsWith("when.")) conditionChanges[name.slice(5)] = value;
      else changes[name] = value;
    }
    try {
      const next = section.map ? model.updateMap(data, current, key, changes.key ?? row.key,
        Object.hasOwn(changes, "value") ? changes.value : row.value) :
        model.updateRow(data, current, key, changes, conditionChanges);
      update(next);
      detail.close();
      renderRows();
    } catch (error) {
      const message = el("edit-error");
      message.textContent = error.message;
      message.hidden = false;
    }
  });

  for (const id of ["close-detail", "cancel"]) el(id).addEventListener("click", () => detail.close());
  el("remove").addEventListener("click", () => {
    if (!window.confirm("删除此行？原文件在保存前不会变化。")) return;
    update(model.removeRow(data, current, editor.key));
    detail.close();
    renderRows();
  });
  detail.addEventListener("close", () => { editor = null; });
  bar();
})();
