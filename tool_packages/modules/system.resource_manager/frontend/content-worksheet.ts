import type { PrivateToolModuleReadonlyWorkerContext as Context } from "../../../../apps/yichen-desktop-ui/src/platform/private-tool-worker-contract.js";
import type { PrivateToolDomainOutcome as Outcome } from "../../../../apps/yichen-desktop-ui/src/tools/standard-tools/private-tool-result-adapter.js";
import type { PrivateToolJson as Json } from "../../../../apps/yichen-desktop-ui/src/platform/private-tool-host-runtime.js";

type RecordValue = { [key: string]: Json };
const array = (value: Json | undefined): Json[] => Array.isArray(value) ? value : [];
const object = (value: Json | undefined): RecordValue | null =>
  value !== null && typeof value === "object" && !Array.isArray(value) ? value : null;
const failure = (code: string, message: string): Outcome => ({
  status: "failed", disposition: "validation_failed", retryable: false,
  retry_after_unix_ms: null, result: null, error: { code, message, retryable: false, details: {}, cause_ref: null },
});
const invalid = () => failure("resource.content_index.worksheet_invalid_selection", "Use only one template for each supplied row_ref.");
const ids = (value: Json | undefined) => array(value).filter((key): key is string => typeof key === "string");
const siteRefs = (fields: Json[]) => fields.flatMap(field => array(field).slice(4).flatMap(cell => ids(object(cell)?.sites)));
const optionalFilter = (descriptor: Json[]) =>
  (descriptor[2] === "tags" || descriptor[2] === "subjects") &&
  !descriptor.slice(4).some(cell => object(cell)?.required === true);

export async function prepareFields(context: Context): Promise<Outcome> {
  const args = object(context.arguments);
  const selected = array(args?.rows);
  if (!args || Object.keys(args).length !== 1 || !selected.length || selected.length > 128) return invalid();
  const data = object(await context.describeInput("resource.content.worksheet"));
  const templates = object(data?.templates);
  const formats = object(data?.formats);
  if (!data || !templates || !formats || typeof data.field_table_revision !== "string") return invalid();
  const members = new Map(array(data.rows).flatMap(raw => {
    const row = object(raw);
    return row && typeof row.row_ref === "string" ? [[row.row_ref, row] as const] : [];
  }));
  const hints = object(data.source_hints);
  const commonSites = new Set([...ids(hints?.common), ...siteRefs(array(data.common))]);
  const siteCards = object(hints?.sites);
  const reading = object(hints?.reading);
  const usedSites = new Set<string>();
  const branchFormats = new Set<string>();
  const seen = new Set<string>();
  const branches: RecordValue = {};
  const rows: RecordValue[] = [];
  for (const choice of selected) {
    const entry = object(choice);
    const ref = entry?.row_ref;
    const template = entry?.template;
    if (!entry || Object.keys(entry).length !== 2 || typeof ref !== "string" || !/^r[1-9][0-9]*$/u.test(ref) ||
      typeof template !== "string" || seen.has(ref) || !members.has(ref) || !Object.hasOwn(templates, template)) return invalid();
    seen.add(ref);
    const branch = array(templates[template]);
    const [label, , fieldTypes, sites] = branch;
    if (typeof label !== "string" || !Array.isArray(fieldTypes)) return invalid();
    if (!Object.hasOwn(branches, template)) {
      const fields = array(fieldTypes);
      const terms = array(data.terms).filter(term => array(term)[0] === template);
      const details: RecordValue = { label, fields, terms, retrieval_fields: fields.filter(field => optionalFilter(array(field)))
        .map(field => array(field)[0]!).filter(Boolean) };
      if (hints) {
        const siteList = ids(sites);
        details.sites = siteList;
        for (const id of [...siteList, ...siteRefs(fields), ...terms.flatMap(term => ids(array(term)[6]))]) usedSites.add(id);
        if (reading && typeof reading[template] === "string") details.reading_search = reading[template];
      }
      for (const field of fields) {
        const format = array(field)[2];
        if (typeof format === "string" && Object.hasOwn(formats, format)) branchFormats.add(format);
      }
      branches[template] = details;
    }
    const member = members.get(ref)!;
    const media = object(member.media);
    rows.push({ row_ref: ref, template, local: array(member.local), local_evidence: media ? { media } : {} });
  }
  const guidance = "retrieval_fields 是选填检索维度，字段的 if 条件仍适用。逐行用已掌握的简介、标签或明确的公开摘要提取有线索的各维度，写入该行 values；无合适线索可空。词例只是帮助归词，不是本项事实，不沿用别项的值。";
  const result: RecordValue = {
    field_table_revision: data.field_table_revision, rows, branches,
    formats: Object.fromEntries([...branchFormats].map(format => [format, formats[format]!])),
    media_source: "规格来自结构采集快照；没有规格表示未采得，不是索引回答“暂无”。",
    retrieval_guide: hints ? guidance + " 查事实时按本项原名加待核字段，找直接列出答案的页面。找评价时换检索目的：用本类 reading_search 查具体体验和分析；顺着原文链接、标题、作者或短语定位。入口打不开可换同题的作者、社区或媒体。按实际正文取舍，不按栏目名判断。" : guidance,
  };
  if (branchFormats.has("subjects") && data.subject_choices) result.subject_choices = data.subject_choices;
  if (siteCards && usedSites.size > 0) result.source_hints = {
    sites: Object.fromEntries([...usedSites].filter(id => !commonSites.has(id) && Object.hasOwn(siteCards, id)).map(id => [id, siteCards[id]!])),
    legend: "站点：[名称、简介与适用情况、查找方式、保留方式、公开入口]。词条末尾是适用的站点建议。",
  };
  if (new TextEncoder().encode(JSON.stringify(result)).length > 58 * 1024) return failure(
    "resource.content_index.worksheet_result_too_large", "Select a smaller row group in this Task, not a new Task.",
  );
  return { status: "succeeded", disposition: "applied", retryable: false, retry_after_unix_ms: null, result, error: null };
}
