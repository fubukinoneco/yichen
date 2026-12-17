(function (root) {
  "use strict";

  const arrays = ["fields", "terms", "templates", "sites"];
  const maps = ["formats", "subjects"];
  const isRecord = (value) => value !== null && typeof value === "object" && !Array.isArray(value);
  const has = (value, key) => Object.hasOwn(value, key);
  const string = (value) => typeof value === "string" ? value : "";
  const encode = (value) => JSON.stringify(value, null, 2) + "\n";

  function decode(text) {
    const value = JSON.parse(text.replace(/^\uFEFF/, ""));
    if (!isRecord(value) || value.version !== 1 || typeof value.workflow !== "string" ||
      arrays.some((section) => !Array.isArray(value[section]) || !value[section].every(isRecord)) ||
      maps.some((section) => !isRecord(value[section])) || !Array.isArray(value.commonSites)) {
      throw new Error("不是可识别的第 1 版资源字段表。");
    }
    return value;
  }

  function lines(value) {
    return value.split(/\r?\n/).map((line) => line.trim()).filter(Boolean);
  }

  function different(original, key, value) {
    return JSON.stringify(original[key]) !== JSON.stringify(value);
  }

  function updateRow(data, section, index, changes, conditionChanges) {
    const original = index === null ? {} : data[section][index];
    const row = { ...original };
    for (const [key, value] of Object.entries(changes)) {
      if (value === undefined) delete row[key];
      else row[key] = value;
    }
    if (conditionChanges && Object.keys(conditionChanges).length) {
      const condition = isRecord(row.when) ? { ...row.when } : {};
      for (const [key, value] of Object.entries(conditionChanges)) {
        if (value === undefined) delete condition[key];
        else condition[key] = value;
      }
      if (Object.keys(condition).length) row.when = condition;
      else delete row.when;
    }
    const rows = data[section].slice();
    if (index === null) rows.push(row);
    else rows[index] = row;
    return { ...data, [section]: rows };
  }

  function updateMap(data, section, original, key, value) {
    const map = data[section];
    if (!key) throw new Error("请输入键名。");
    if (key !== original && has(map, key)) throw new Error(`键「${key}」已存在。`);
    const entries = Object.entries(map);
    if (original === null) entries.push([key, value]);
    else entries[entries.findIndex(([id]) => id === original)] = [key, value];
    return { ...data, [section]: Object.fromEntries(entries) };
  }

  function removeRow(data, section, id) {
    const rows = data[section];
    if (Array.isArray(rows)) return { ...data, [section]: rows.filter((_, index) => index !== id) };
    return { ...data, [section]: Object.fromEntries(Object.entries(rows).filter(([key]) => key !== id)) };
  }

  function validate(data) {
    const issues = [];
    const ids = (rows, label) => {
      const seen = new Set();
      for (const [index, row] of rows.entries()) {
        const id = string(row.id);
        if (!id) issues.push(`${label}第 ${index + 1} 行缺少 ID。`);
        else if (seen.has(id)) issues.push(`${label} ID「${id}」重复。`);
        else seen.add(id);
      }
      return seen;
    };
    const templates = ids(data.templates, "模板");
    const sites = ids(data.sites, "检索站");
    const fields = new Map();
    if (!data.workflow.trim()) issues.push("填写流程不能为空。");
    if (!templates.size) issues.push("至少保留一个模板。");
    for (const [index, field] of data.fields.entries()) {
      const name = `字段第 ${index + 1} 行`;
      const template = string(field.template);
      if (template !== "*" && !templates.has(template)) issues.push(`${name}引用了不存在的模板「${template}」。`);
      const id = string(field.id);
      if (!id || !string(field.label)) issues.push(`${name}缺少 ID 或显示名。`);
      if (!fields.has(template)) fields.set(template, new Set());
      if (id && fields.get(template).has(id)) issues.push(`字段「${template}/${id}」重复。`);
      fields.get(template).add(id);
    }
    for (const [index, term] of data.terms.entries()) {
      if (!templates.has(string(term.template)) ||
        !(fields.get(term.template)?.has(string(term.field)) || fields.get("*")?.has(string(term.field))) ||
        !string(term.label)) {
        issues.push(`词条第 ${index + 1} 行缺少显示词，或引用了不存在的模板/字段。`);
      }
    }
    const checkSites = (values, label) => {
      if (!Array.isArray(values)) return;
      for (const value of values) if (!sites.has(value)) issues.push(`${label}引用了不存在的检索站「${value}」。`);
    };
    checkSites(data.commonSites, "通用检索站");
    for (const [section, label] of [["fields", "字段"], ["terms", "词条"], ["templates", "模板"]]) {
      for (const [index, row] of data[section].entries()) checkSites(row.sites, `${label}第 ${index + 1} 行`);
    }
    return issues;
  }

  async function saveOriginal(handle, original, text) {
    if (!handle?.createWritable) throw new Error("没有原文件的可写句柄，请下载副本。");
    if (handle.requestPermission && await handle.requestPermission({ mode: "readwrite" }) !== "granted") {
      throw new Error("未取得原文件写入权限；改动仍在此页。");
    }
    if (await (await handle.getFile()).text() !== original) {
      throw new Error("原文件已被外部改动，未覆盖。请先下载当前副本，再重新打开并合并。");
    }
    const writer = await handle.createWritable();
    try {
      await writer.write(text);
      await writer.close();
    } catch (error) {
      try { await writer.abort(); } catch { /* The browser may already have closed the stream. */ }
      throw error;
    }
  }

  root.fieldTableModel = { decode, encode, lines, different, updateRow, updateMap, removeRow, validate, saveOriginal };
})(globalThis);
