import { readingPackageSchema, sourceReaderLocationSchema, type JsonSchema } from "./schema.js";
import { validateModeAnalysis } from "./mode-validation.js";
import { allContentBlocks, getRecordIndex, isPlainObject } from "./records.js";
import { validatePlayableGraph } from "./graph-validation.js";
export { allContentBlocks, getRecordIndex, isPlainObject, type RecordInfo } from "./records.js";
import type {
  Condition, CoverageResult, ReadingPackage, RecordBase,
  SourceBlock, ValidationIssue, ValidationResult,
} from "./types.js";

/** The interpreter supports only the closed JSON Schema vocabulary authored in schema.ts. */
export function validateSchema(value: unknown, schema: JsonSchema = readingPackageSchema): ValidationIssue[] {
  let visited = 0;
  const root = schema;
  const check = (input: unknown, rule: JsonSchema, path: string, depth: number): ValidationIssue[] => {
    if (++visited > 300000 || depth > 40) return [{ code: "schema.limit", fieldRef: path, message: "数据体或嵌套深度超出校验上限。" }];
    if (rule.$ref) {
      const name = rule.$ref.replace("#/$defs/", "");
      const resolved = new Map(Object.entries(root.$defs ?? {})).get(name);
      return resolved ? check(input, resolved, path, depth + 1) : [{ code: "schema.ref", fieldRef: path, message: "未定义的 schema 引用。" }];
    }
    if (rule.anyOf) {
      let best: ValidationIssue[] | null = null;
      for (const candidate of rule.anyOf) {
        const issues = check(input, candidate, path, depth + 1);
        if (!issues.length) return [];
        if (best === null || issues.length < best.length) best = issues;
      }
      return best ?? [{ code: "schema.union", fieldRef: path, message: "没有允许的数据分支。" }];
    }
    const issue = (message: string): ValidationIssue[] => [{ code: "schema.type", fieldRef: path, message }];
    if (rule.enum && !rule.enum.some((entry) => Object.is(entry, input))) return issue("值不在允许的封闭枚举内。");
    if (rule.type === "null") return input === null ? [] : issue("必须为 null。");
    if (rule.type === "string") {
      if (typeof input !== "string") return issue("必须为字符串。");
      if (rule.minLength !== undefined && Array.from(input).length < rule.minLength) return issue("字符串过短。");
      if (rule.maxLength !== undefined && Array.from(input).length > rule.maxLength) return issue("字符串过长。");
      if (rule.pattern && !new RegExp(rule.pattern).test(input)) return issue("标识符格式不合法。");
      return [];
    }
    if (rule.type === "number" || rule.type === "integer") {
      if (typeof input !== "number" || !Number.isFinite(input) || (rule.type === "integer" && !Number.isInteger(input))) return issue("必须为有限数值或整数。");
      if ((rule.minimum !== undefined && input < rule.minimum) || (rule.maximum !== undefined && input > rule.maximum)) return issue("数值超出允许范围。");
      return [];
    }
    if (rule.type === "boolean") return typeof input === "boolean" ? [] : issue("必须为布尔值。");
    if (rule.type === "array") {
      if (!Array.isArray(input)) return issue("必须为数组。");
      if ((rule.minItems !== undefined && input.length < rule.minItems) || (rule.maxItems !== undefined && input.length > rule.maxItems)) return issue("数组长度超出允许范围。");
      const issues: ValidationIssue[] = [];
      for (let index = 0; index < input.length && issues.length < 200; index++) {
        if (!(index in input)) issues.push(...issue("不允许稀疏数组。"));
        else if (rule.items) issues.push(...check(input.at(index), rule.items, `${path}[${index}]`, depth + 1));
      }
      return issues.slice(0, 200);
    }
    if (rule.type === "object") {
      if (!isPlainObject(input)) return issue("必须为普通 JSON 对象。");
      const issues: ValidationIssue[] = [];
      for (const key of rule.required ?? []) if (!Object.hasOwn(input, key)) issues.push({ code: "schema.required", fieldRef: `${path}.${key}`, message: "缺少必填字段。" });
      for (const key of Object.keys(input)) {
        if (issues.length >= 200) break;
        const field = new Map(Object.entries(rule.properties ?? {})).get(key);
        if (!field && rule.additionalProperties === false) issues.push({ code: "schema.unknown_field", fieldRef: `${path}.${key}`, message: "不允许未知字段。" });
        else if (field) issues.push(...check(new Map(Object.entries(input)).get(key), field, `${path}.${key}`, depth + 1));
      }
      return issues.slice(0, 200);
    }
    return [];
  };
  try { return check(value, schema, "$", 0).slice(0, 200); }
  catch { return [{ code: "schema.invalid_json", fieldRef: "$", message: "不是可安全校验的 JSON 数据。" }]; }
}

export function validSourceReaderLocation(block: SourceBlock): boolean {
  const readerLocation = block.readerLocation;
  // Absence is explicitly unavailable, never an invitation to reconstruct old geometry.
  if (readerLocation === undefined) return true;
  if (validateSchema(readerLocation, sourceReaderLocationSchema).length || readerLocation.end < readerLocation.start ||
    readerLocation.end - readerLocation.start !== Array.from(block.text).length ||
    (readerLocation.anchor.kind === "page" ? block.page !== readerLocation.anchor.index + 1 : block.page !== null)) return false;
  const extraction = readerLocation.extraction;
  if (extraction === null) return true;
  if (extraction.kind === "epub") return readerLocation.anchor.kind === "section" &&
    extraction.idref.trim().length > 0;
  if (readerLocation.anchor.kind !== "page" || extraction.pageIndex !== readerLocation.anchor.index) return false;
  let previousItem = -1, previousEnd = readerLocation.start;
  return extraction.runs.every(run => {
    const valid = run.itemIndex > previousItem && run.start >= previousEnd && run.end > run.start &&
      run.start >= readerLocation.start && run.end <= readerLocation.end;
    previousItem = run.itemIndex; previousEnd = run.end;
    return valid;
  });
}

export function getCoverage(pkg: ReadingPackage): CoverageResult {
  const allBlocks = new Map(pkg.sources.flatMap((source) => source.blocks.map((block) => [block.id, block] as const)));
  const spans = new Map(pkg.sources.flatMap((source) => source.spans.map((span) => [span.id, span] as const)));
  const result: CoverageResult = { total: pkg.meta.detailBlockIds.length, analysed: 0, excluded: 0, unreadable: 0, needsReview: 0, unaccountedBlockIds: [], requiredGapBlockIds: [], complete: false };
  for (const id of pkg.meta.detailBlockIds) {
    const block = allBlocks.get(id);
    const studies = pkg.studies.filter((study) => study.level === "paragraph" && study.sourceSpanRefs.some((spanRef) => spans.get(spanRef)?.blockId === id));
    if (!studies.length) { result.unaccountedBlockIds.push(id); if (block?.required) result.requiredGapBlockIds.push(id); continue; }
    const analysed = studies.some((study) => study.treatment === "analysed" && study.keyPoints.some((point) => point.trim()) && study.evidenceIds.length > 0);
    if (analysed && block?.quality !== "unreadable") result.analysed++;
    else {
      if (studies.some((study) => study.treatment === "unreadable") || block?.quality === "unreadable") result.unreadable++;
      else if (studies.some((study) => study.treatment === "needs_review" || study.treatment === "analysed")) result.needsReview++;
      else result.excluded++;
      if (block?.required || !pkg.meta.allowedGapBlockIds.includes(id)) result.requiredGapBlockIds.push(id);
    }
  }
  result.complete = result.analysed === result.total && result.total > 0 && result.unaccountedBlockIds.length === 0;
  return result;
}

const noCoverage = (): CoverageResult => ({ total: 0, analysed: 0, excluded: 0, unreadable: 0, needsReview: 0, unaccountedBlockIds: [], requiredGapBlockIds: [], complete: false });

function isPackageShape(value: unknown, establishedIssues?: ValidationIssue[]): value is ReadingPackage { return (establishedIssues ?? validateSchema(value)).length === 0; }

/** Structural validity is not a claim that the research or interpretation is true. */
export function validatePackage(input: unknown): ValidationResult {
  const structural = validateSchema(input);
  if (structural.length) return { valid: false, issues: structural, coverage: noCoverage() };
  if (!isPackageShape(input, structural)) return { valid: false, issues: [{ code: "schema.invalid_json", fieldRef: "$", message: "结构未通过校验。" }], coverage: noCoverage() };
  const pkg = input;
  const issues: ValidationIssue[] = [];
  const issue = (code: string, fieldRef: string, message: string) => { if (issues.length < 200) issues.push({ code, fieldRef, message }); };
  const index = getRecordIndex(pkg);
  const seen = new Set<string>();
  const register = (id: string) => { if (seen.has(id)) issue("id.duplicate", id, "包内 ID 必须全局唯一。"); seen.add(id); };
  for (const world of pkg.meta.worlds) register(world.id);
  for (const asset of pkg.meta.assets) register(asset.id);
  for (const source of pkg.sources) { register(source.id); for (const block of source.blocks) register(block.id); for (const span of source.spans) register(span.id); }
  register(pkg.meta.overview.id);
  for (const objective of pkg.meta.overview.objectives) register(objective.id);
  for (const family of [pkg.units, pkg.studies, pkg.knowledge, pkg.relations, pkg.evidence, pkg.explanations, pkg.checkpoints, pkg.references, pkg.modeDetails, pkg.cast, pkg.scenes, pkg.choices, pkg.slides, pkg.notes]) for (const row of family) register(row.id);
  for (const scene of pkg.scenes) for (const beat of scene.beats) register(beat.id);
  for (const checkpoint of pkg.checkpoints) for (const option of checkpoint.options) register(option.id);
  for (const { block } of allContentBlocks(pkg)) register(block.id);
  const worlds = new Map(pkg.meta.worlds.map((world) => [world.id, world]));
  const routes = new Set(pkg.scenes.map((scene) => scene.routeId));
  const sourceBlocks = new Map<string, SourceBlock>(pkg.sources.flatMap((source) => source.blocks.map((block) => [block.id, block] as const)));
  const unique = (items: readonly string[], path: string) => { if (new Set(items).size !== items.length) issue("list.duplicate", path, "该引用列表不允许重复。"); };
  const use = (owner: { id: string; worldId?: string }, ref: string | null, kinds: string[], field: string, sameWorld = true) => {
    if (ref === null) return;
    const target = index.get(ref);
    if (!target || !kinds.includes(target.kind)) { issue("ref.unresolved", `${owner.id}.${field}`, `引用 ${ref} 不存在或类型不匹配。`); return; }
    if (sameWorld && owner.worldId && target.worldId && owner.worldId !== target.worldId) issue("world.reference", `${owner.id}.${field}`, "普通引用不得跨越原作与改编世界。");
  };
  const uses = (owner: { id: string; worldId?: string }, refs: string[], kinds: string[], field: string, sameWorld = true) => { unique(refs, `${owner.id}.${field}`); for (const id of refs) use(owner, id, kinds, field, sameWorld); };
  const condition = (owner: RecordBase, value: Condition, depth = 0): void => {
    if (depth > 8) { issue("condition.depth", owner.id, "条件嵌套最多八层。"); return; }
    if (value.kind === "visited") use(owner, value.sceneId, ["scene"], "condition");
    if (value.kind === "chosen") use(owner, value.choiceId, ["choice"], "condition");
    if (value.kind === "answer_is") {
      use(owner, value.checkpointId, ["checkpoint"], "condition");
      const checkpoint = pkg.checkpoints.find((row) => row.id === value.checkpointId);
      if (!checkpoint?.options.some((option) => option.id === value.optionId)) issue("condition.option", owner.id, "条件中的选项不属于指定检查点。");
    }
    if (value.kind === "all" || value.kind === "any") for (const child of value.conditions) condition(owner, child, depth + 1);
    if (value.kind === "not") condition(owner, value.condition, depth + 1);
  };
  const expectedVersions = new Map(pkg.meta.sourceVersions.map((source) => [source.sourceRef, source.version]));
  unique(pkg.meta.sourceVersions.map((source) => source.sourceRef), "meta.sourceVersions");
  if (!pkg.sources.length || !pkg.units.length || !pkg.scenes.length || !pkg.slides.length || !pkg.meta.worlds.length || !pkg.meta.overview.objectives.length) issue("package.empty", "$", "来源、单元、主线、课件、世界和学习目标均不能为空。");
  if (!pkg.meta.title.trim() || !pkg.meta.overview.centralQuestion.trim() || !pkg.meta.overview.coverageStatement.trim()) issue("package.required_text", "meta", "标题、研究问题和真实覆盖说明不能为空。");
  if (!pkg.meta.synthetic && pkg.sources.some((source) => source.synthetic)) issue("source.synthetic", "meta.synthetic", "包含合成来源的包必须明确标为合成材料。");
  if (expectedVersions.size !== pkg.sources.length) issue("source.version_set", "meta.sourceVersions", "来源版本清单必须精确覆盖所有来源。");
  for (const source of pkg.sources) {
    if (expectedVersions.get(source.id) !== source.version) issue("source.version", source.id, "来源与冻结版本清单不一致。");
    for (const block of source.blocks) if (!validSourceReaderLocation(block)) issue("source.reader_location", block.id, "来源定位必须绑定当前块及真实提取坐标。");
    const ordinals = source.blocks.map((block) => block.ordinal);
    if (new Set(ordinals).size !== ordinals.length) issue("source.ordinal", source.id, "来源块顺序不得重复。");
    for (const span of source.spans) {
      const block = source.blocks.find((row) => row.id === span.blockId);
      if (span.sourceRef !== source.id || span.sourceVersion !== source.version || !block) { issue("span.binding", span.id, "片段必须绑定同一冻结来源与块。"); continue; }
      const codepoints = Array.from(block.text);
      if (span.end <= span.start || span.end > codepoints.length || codepoints.slice(span.start, span.end).join("") !== span.exactQuote) issue("span.quote", span.id, "片段使用 Unicode 码点左闭右开范围，摘录必须逐字匹配。");
      if (!codepoints.slice(0, span.start).join("").endsWith(span.prefix) || !codepoints.slice(span.end).join("").startsWith(span.suffix)) issue("span.context", span.id, "摘录的前后文校验不匹配。");
    }
  }
  for (const item of index.values()) {
    if (item.worldId && !worlds.has(item.worldId)) issue("world.missing", item.id, "记录没有合法的世界归属。");
    if (item.visibility) {
      for (const route of item.visibility.routes) if (!routes.has(route)) issue("visibility.route", item.id, "可见性引用了不存在的路线。");
      unique(item.dependencies.map((dependency) => dependency.ref), `${item.id}.semanticDependencies`);
      for (const dependency of item.dependencies) {
        const target = index.get(dependency.ref);
        if (!target || !["overview", "unit", "study", "knowledge", "relation", "evidence", "explanation", "checkpoint", "mode_detail", "scene", "beat", "choice", "slide", "note", "content", "reference"].includes(target.kind)) issue("dependency.missing", item.id, `语义依赖 ${dependency.ref} 不存在或不可作为研究依赖。`);
        else {
          if (dependency.ref === item.id) issue("dependency.self", item.id, "语义依赖不能直接引用自己。");
          if (target.revision !== dependency.revision) issue("dependency.stale", item.id, `依赖 ${dependency.ref} 的版本已过期。`);
          if (item.worldId && target.worldId && item.worldId !== target.worldId) issue("world.dependency", item.id, "普通语义依赖不能跨世界。");
          if (target.visibility && item.visibility.minReveal < target.visibility.minReveal) issue("visibility.dependency", item.id, "派生文本的披露级别早于其研究依据。");
          if (target.visibility?.routes.length && (!item.visibility.routes.length || item.visibility.routes.some((route) => !target.visibility?.routes.includes(route)))) issue("visibility.route_dependency", item.id, "派生文本的路线范围超出其依据。");
        }
      }
    }
  }
  for (const world of pkg.meta.worlds) {
    use({ id: world.id, worldId: world.id }, world.entrySceneId, ["scene"], "entrySceneId");
    if (pkg.meta.mode !== "novel" && world.kind !== "source") issue("world.mode", world.id, "学术与教材必须使用来源世界。");
    if (pkg.meta.mode === "novel" && world.kind === "source") issue("world.mode", world.id, "小说需要明确原作或改编世界。");
  }
  for (const asset of pkg.meta.assets) {
    use(asset, asset.sourceSpanRef, ["span"], "sourceSpanRef");
    if (asset.required && !asset.available) issue("asset.required", asset.id, "必需素材不可用，不能封存可用候选。");
    if (!asset.license.trim()) issue("asset.license", asset.id, "素材必须说明许可或来源使用限制。");
  }
  for (const [name, blockIds] of [["detailBlockIds", pkg.meta.detailBlockIds], ["overviewBlockIds", pkg.meta.overviewBlockIds], ["allowedGapBlockIds", pkg.meta.allowedGapBlockIds]] as const) {
    uses({ id: "meta" }, blockIds, ["source_block"], name);
  }
  if (!pkg.meta.detailBlockIds.length || !pkg.meta.overviewBlockIds.length) issue("scope.empty", "meta", "总纲和详细范围必须显式指定正文块。");
  for (const id of pkg.meta.allowedGapBlockIds) if (!pkg.meta.detailBlockIds.includes(id) || sourceBlocks.get(id)?.required) issue("scope.gap", id, "只可事先允许详细范围内非必需块的缺口。");
  uses(pkg.meta.overview, pkg.meta.overview.mainRoute, ["scene"], "mainRoute");
  for (const unit of pkg.units) {
    uses(unit, unit.sourceBlockIds, ["source_block"], "sourceBlockIds"); uses(unit, unit.studyIds, ["study"], "studyIds"); uses(unit, unit.knowledgeIds, ["knowledge"], "knowledgeIds");
    if (unit.required && (!unit.sourceBlockIds.length || !unit.studyIds.length || !unit.knowledgeIds.length)) issue("unit.required", unit.id, "必需单元须绑定来源、段落研究与知识项。");
    if (unit.required && (!pkg.scenes.some((scene) => scene.unitId === unit.id) || !pkg.slides.some((slide) => slide.unitId === unit.id))) issue("unit.presentation", unit.id, "必需单元必须同时有场景和课件。");
  }
  for (const study of pkg.studies) {
    use(study, study.parentStudyId, ["study"], "parentStudyId"); uses(study, study.sourceSpanRefs, ["span"], "sourceSpanRefs"); uses(study, study.unitIds, ["unit"], "unitIds");
    uses(study, study.relationIds, ["relation"], "relationIds"); uses(study, study.knowledgeIds, ["knowledge"], "knowledgeIds"); uses(study, study.evidenceIds, ["evidence"], "evidenceIds"); use(study, study.explanationRef, ["explanation"], "explanationRef");
    if (!study.sourceSpanRefs.length || !study.unitIds.length) issue("study.source", study.id, "段落研究必须绑定精确来源与单元。");
    if (study.treatment !== "analysed" && !study.gapReason?.trim()) issue("coverage.reason", study.id, "未研究、不可读或待核验项必须说明原因。");
    if (study.treatment === "analysed" && (!study.keyPoints.some((point) => point.trim()) || !study.evidenceIds.length || !study.knowledgeIds.length)) issue("study.empty_analysis", study.id, "已研究项必须有实际要点、知识与证据，不能只标记状态。");
    const ancestors = new Set([study.id]); let ancestor = study.parentStudyId;
    while (ancestor) { if (ancestors.has(ancestor)) { issue("study.cycle", study.id, "研究层级不能成环。"); break; } ancestors.add(ancestor); ancestor = pkg.studies.find((row) => row.id === ancestor)?.parentStudyId ?? null; }
  }
  for (const knowledge of pkg.knowledge) {
    uses(knowledge, knowledge.evidenceIds, ["evidence"], "evidenceIds"); uses(knowledge, knowledge.prerequisiteIds, ["knowledge"], "prerequisiteIds"); uses(knowledge, knowledge.unitIds, ["unit"], "unitIds");
    if (!knowledge.statement.trim() || !knowledge.body.length) issue("knowledge.empty", knowledge.id, "知识项必须有可读的陈述和正文。");
    if (["source_statement", "interpretation"].includes(knowledge.epistemicKind) && !knowledge.evidenceIds.length) issue("knowledge.evidence", knowledge.id, "来源陈述和解释需要可追溯依据。");
    const kind = worlds.get(knowledge.worldId)?.kind;
    if (knowledge.epistemicKind === "adaptation" && kind !== "adaptation") issue("world.adaptation", knowledge.id, "改编知识不能进入原作或来源事实层。");
    if (kind === "adaptation" && knowledge.epistemicKind === "source_statement") issue("world.source_statement", knowledge.id, "改编世界不能把替代事件标成原作事实。");
  }
  for (const relation of pkg.relations) {
    uses(relation, [relation.fromRef, relation.toRef], ["study", "knowledge", "unit", "span"], "endpoints"); uses(relation, relation.evidenceIds, ["evidence"], "evidenceIds");
    if (!relation.rationale.trim() || (relation.status === "supported" && !relation.evidenceIds.length)) issue("relation.basis", relation.id, "关系必须有理由；已支持关系还需证据。");
    const left = index.get(relation.fromRef); const right = index.get(relation.toRef);
    if (relation.visibility.minReveal < Math.max(left?.visibility?.minReveal ?? 0, right?.visibility?.minReveal ?? 0)) issue("visibility.relation", relation.id, "关系端点不能提前泄露未来信息。");
  }
  const requires = pkg.relations.filter(relation => relation.kind === "requires");
  const requiresEdges = requires.flatMap(relation => relation.direction === "bidirectional" ? [[relation.fromRef, relation.toRef], [relation.toRef, relation.fromRef]] : [[relation.fromRef, relation.toRef]]);
  if (hasDirectedCycle(requiresEdges)) issue("relation.requires_cycle", "relations", "前提关系不能形成有向循环。");
  for (const item of pkg.evidence) {
    use(item, item.targetRef, ["knowledge", "study", "mode_detail", "relation", "explanation"], "targetRef"); use(item, item.sourceRef, ["source"], "sourceRef");
    uses(item, item.spanRefs, ["span"], "spanRefs"); uses(item, item.assetRefs, ["asset"], "assetRefs");
    if (!item.spanRefs.length && !item.assetRefs.length) issue("evidence.empty", item.id, "证据必须有实际来源片段或素材，不接受只有文字声称。");
    const source = pkg.sources.find((row) => row.id === item.sourceRef);
    for (const spanRef of item.spanRefs) {
      const span = source?.spans.find((row) => row.id === spanRef);
      if (!span) issue("evidence.source", item.id, "证据片段不属于指定来源。");
      const block = sourceBlocks.get(span?.blockId ?? "");
      if (block && item.visibility.minReveal < block.visibility.minReveal) issue("visibility.evidence", item.id, "证据文本不能早于来源披露。");
    }
    if (item.shortQuote && !item.spanRefs.some((id) => source?.spans.find((span) => span.id === id)?.exactQuote.includes(item.shortQuote))) issue("evidence.quote", item.id, "证据短引文必须逐字出现在所引片段。");
    if (["unresolved", "abstract_checked", "metadata_checked"].includes(item.checkLevel) && !item.limitations.some((value) => value.trim())) issue("evidence.limitations", item.id, "未充分读取的证据必须标明检查限制。");
    for (const ref of item.assetRefs) { const asset = pkg.meta.assets.find((row) => row.id === ref); if (asset?.purpose !== "figure" || !asset.available) issue("evidence.asset", item.id, "装饰或不可读取的素材不能充当研究证据。"); }
  }
  for (const explanation of pkg.explanations) {
    use(explanation, explanation.unitId, ["unit"], "unitId"); uses(explanation, explanation.knowledgeIds, ["knowledge"], "knowledgeIds"); uses(explanation, explanation.evidenceIds, ["evidence"], "evidenceIds"); uses(explanation, explanation.misconceptionIds, ["mode_detail", "knowledge"], "misconceptionIds");
    if (!explanation.body.length || !explanation.semanticDependencies.length) issue("explanation.dependencies", explanation.id, "预写解释需要内容与版本化语义依据。");
    if (explanation.knowledgeIds.some((id) => pkg.knowledge.find((row) => row.id === id)?.epistemicKind === "analogy") && !explanation.analogyBoundary?.trim()) issue("analogy.boundary", explanation.id, "教学类比必须说明适用边界。");
  }
  for (const checkpoint of pkg.checkpoints) {
    use(checkpoint, checkpoint.unitId, ["unit"], "unitId"); use(checkpoint, checkpoint.objectiveId, ["objective"], "objectiveId"); uses(checkpoint, checkpoint.evidenceIds, ["evidence"], "evidenceIds"); uses(checkpoint, checkpoint.remediationUnitIds, ["unit"], "remediationUnitIds");
    for (const option of checkpoint.options) use(checkpoint, option.explanationRef, ["explanation"], "options.explanationRef");
    if (!checkpoint.question.length || !checkpoint.solution.length || checkpoint.options.length < 2) issue("checkpoint.empty", checkpoint.id, "检查点需问题、解答与至少两个预写选项。");
    if (checkpoint.kind === "single_choice" && (checkpoint.correctOptionIds.length !== 1 || !checkpoint.options.some((option) => option.id === checkpoint.correctOptionIds[0]))) issue("checkpoint.correct", checkpoint.id, "单选题必须恰有一个属于本题的正确选项。");
    if (checkpoint.kind === "self_assessment" && checkpoint.correctOptionIds.length) issue("checkpoint.self_assessment", checkpoint.id, "自评不能伪装成确定性判对。");
  }
  for (const reference of pkg.references) {
    use(reference, reference.sourceRef, ["source"], "sourceRef"); uses(reference, reference.relatedUnitIds, ["unit"], "relatedUnitIds");
    if (reference.canonicalUrl && !/^https?:\/\/[^\s]+$/u.test(reference.canonicalUrl)) issue("reference.url", reference.id, "只接受明确的 HTTP(S) 文献链接，不执行其他协议。");
    if (reference.checkLevel === "fulltext_checked" && reference.accessStatus !== "available") issue("reference.check_level", reference.id, "未获取资料不能声称已读取全文。");
    if (reference.checkLevel !== "fulltext_checked" && !reference.limitations.some((value) => value.trim())) issue("reference.limitations", reference.id, "未核对全文的书目必须如实记录限制。");
  }
  for (const row of pkg.modeDetails) {
    if (row.mode !== pkg.meta.mode) issue("mode.mismatch", row.id, "专表必须匹配本包分析模式。");
    uses(row, row.unitIds, ["unit"], "unitIds"); uses(row, row.knowledgeIds, ["knowledge"], "knowledgeIds"); uses(row, row.evidenceIds, ["evidence"], "evidenceIds"); use(row, row.correctiveExplanationRef, ["explanation"], "correctiveExplanationRef"); use(row, row.divergenceRef, ["knowledge", "mode_detail"], "divergenceRef", false);
    if (row.mode === "novel" && ["event", "perspective"].includes(row.category) && (row.storyTime === null || row.narrativeOrder === null || row.beliefVsFact === null)) issue("novel.disclosure", row.id, "小说事件和视角需区分故事时间、叙事顺序与信念/事实。");
    if (row.category === "adaptation" && (worlds.get(row.worldId)?.kind !== "adaptation" || !row.divergenceRef)) issue("novel.adaptation", row.id, "改编必须有独立世界和原作分歧依据。");
  }
  if (!pkg.modeDetails.length) issue("mode.empty", "modeDetails", "必须提供所选模式的实质专表内容。");
  for (const item of validateModeAnalysis(pkg, index)) issue(item.code, item.fieldRef, item.message);
  for (const cast of pkg.cast) uses(cast, cast.assetRefs, ["asset"], "assetRefs");
  for (const scene of pkg.scenes) {
    use(scene, scene.unitId, ["unit"], "unitId"); uses(scene, scene.assetRefs, ["asset"], "assetRefs"); uses(scene, scene.focusRefs, ["knowledge", "study", "explanation", "evidence", "mode_detail"], "focusRefs");
    use(scene, scene.nextSceneId, ["scene"], "nextSceneId"); use(scene, scene.returnSceneId, ["scene"], "returnSceneId"); use(scene, scene.checkpointId, ["checkpoint"], "checkpointId"); condition(scene, scene.entryCondition);
    if (!scene.beats.length) issue("scene.empty", scene.id, "场景至少需要一个已写好的节拍。");
    if (scene.ending === "complete" && (scene.nextSceneId || scene.returnSceneId || scene.choiceGroupId)) issue("scene.ending", scene.id, "完整结尾不能继续自动跳转。");
    if (scene.nextSceneId && scene.returnSceneId) issue("scene.edges", scene.id, "一个场景不能同时指定自动后继与返回节点。");
    if (scene.ending === "branch_end" && !scene.returnSceneId) issue("scene.return", scene.id, "旁支结束必须有明确返回/合流节点。");
    if (scene.choiceGroupId && (!pkg.choices.some((choice) => choice.groupId === scene.choiceGroupId && choice.fromSceneId === scene.id) || scene.nextSceneId)) issue("scene.choice_group", scene.id, "选择组必须有预写选项且不能同时自动前进。");
    if (!scene.ending && !scene.nextSceneId && !scene.returnSceneId && !scene.choiceGroupId) issue("scene.dead_end", scene.id, "普通场景不能成为未声明的死路。");
    for (const beat of scene.beats) {
      if (beat.worldId !== scene.worldId || beat.visibility.minReveal < scene.visibility.minReveal) issue("beat.scope", beat.id, "节拍必须继承场景的世界与最低披露级别。");
      use(beat, beat.speakerId, ["cast"], "speakerId"); uses(beat, beat.knowledgeIds, ["knowledge"], "knowledgeIds"); uses(beat, beat.evidenceIds, ["evidence"], "evidenceIds");
      if (!beat.body.length || (!beat.nonFactual && (!beat.semanticDependencies.length || !beat.knowledgeIds.length))) issue("beat.dependencies", beat.id, "事实性对白需要实质内容及版本化研究依据。");
    }
  }
  for (const choice of pkg.choices) {
    use(choice, choice.fromSceneId, ["scene"], "fromSceneId"); use(choice, choice.targetSceneId, ["scene"], "targetSceneId"); use(choice, choice.returnSceneId, ["scene"], "returnSceneId"); uses(choice, choice.evidenceIds, ["evidence"], "evidenceIds"); condition(choice, choice.condition);
    const from = pkg.scenes.find((scene) => scene.id === choice.fromSceneId);
    if (from?.choiceGroupId !== choice.groupId || !choice.label.trim() || !choice.intent.trim()) issue("choice.group", choice.id, "选择必须绑定起始场景的选择组，并有真实的标签和意图。");
    for (const effect of choice.effects) {
      if (effect.kind === "record_choice" && effect.choiceId !== choice.id) issue("choice.effect", choice.id, "选择只能记录自身，不可冒写其他选择。");
      if (effect.kind === "focus_unit") use(choice, effect.unitId, ["unit"], "effect");
      if (effect.kind === "mark_read") { use(choice, effect.sceneId, ["scene"], "effect"); if (effect.sceneId !== choice.fromSceneId) issue("choice.effect", choice.id, "选择不能把未阅读的场景伪记为已读。"); }
    }
  }
  const edges = new Map(pkg.scenes.map((scene) => [scene.id, [scene.nextSceneId, scene.returnSceneId, ...pkg.choices.filter((choice) => choice.fromSceneId === scene.id).map((choice) => choice.targetSceneId)].filter((id): id is string => id !== null)]));
  const walk = (start: string): Set<string> => { const visited = new Set<string>(); const queue = [start]; while (queue.length) { const id = queue.pop()!; if (visited.has(id)) continue; visited.add(id); queue.push(...(edges.get(id) ?? [])); } return visited; };
  for (const world of pkg.meta.worlds) {
    const reached = walk(world.entrySceneId);
    for (const scene of pkg.scenes.filter((row) => row.worldId === world.id)) if (!reached.has(scene.id)) issue("graph.unreachable", scene.id, "场景不能从世界入口到达。");
    if (!pkg.scenes.some((scene) => scene.worldId === world.id && scene.ending === "complete" && reached.has(scene.id))) issue("graph.no_ending", world.id, "主线必须能到达完整结尾。");
  }
  for (const choice of pkg.choices) if (choice.returnSceneId && !walk(choice.targetSceneId).has(choice.returnSceneId)) issue("graph.no_convergence", choice.id, "选择承诺的返回/合流节点不可从旁支到达。");
  const automatic = new Map(pkg.scenes.map((scene) => [scene.id, scene.nextSceneId ?? scene.returnSceneId]));
  for (const scene of pkg.scenes) { const chain = new Set<string>(); let current: string | null | undefined = scene.id; while (current) { if (chain.has(current)) { issue("graph.automatic_cycle", scene.id, "自动边形成循环，拒绝编译。"); break; } chain.add(current); current = automatic.get(current); } }
  for (const scene of pkg.scenes) if (!pkg.scenes.some((ending) => ending.ending === "complete" && walk(scene.id).has(ending.id))) issue("graph.trapped", scene.id, "场景没有通往完整结尾的路径。");
  for (const slide of pkg.slides) {
    use(slide, slide.unitId, ["unit"], "unitId"); use(slide, slide.objectiveId, ["objective"], "objectiveId"); uses(slide, slide.evidenceIds, ["evidence"], "evidenceIds"); uses(slide, slide.referenceIds, ["reference"], "referenceIds"); uses(slide, slide.branchTargetSlideIds, ["slide"], "branchTargetSlideIds"); use(slide, slide.returnSlideId, ["slide"], "returnSlideId");
    if (!slide.body.length || !slide.semanticDependencies.length) issue("slide.dependencies", slide.id, "课件必须有可读内容及版本化研究依据。");
    if (pkg.notes.filter((note) => note.slideId === slide.id).length !== 1) issue("slide.note", slide.id, "每页课件必须恰有一份讲者备注。");
  }
  for (const note of pkg.notes) {
    use(note, note.slideId, ["slide"], "slideId"); uses(note, note.explanationRefs, ["explanation"], "explanationRefs"); use(note, note.checkpointId, ["checkpoint"], "checkpointId");
    const slide = pkg.slides.find((row) => row.id === note.slideId);
    for (const step of note.revealSteps) for (const ref of step) if (!slide?.body.some((block) => block.id === ref)) issue("slide.reveal_step", note.id, "揭示步骤只能引用本页已有内容块。");
    if (!note.body.length || !note.semanticDependencies.length) issue("note.dependencies", note.id, "讲者备注须有内容及版本化研究依据。");
  }
  for (const { block, owner } of allContentBlocks(pkg)) {
    if (block.visibility.minReveal < owner.visibility.minReveal) issue("visibility.block", block.id, "内容块不能比所属记录更早披露。");
    if ("evidenceIds" in block) uses(owner, block.evidenceIds, ["evidence"], `${block.id}.evidenceIds`);
    if (block.kind === "text") uses(owner, block.knowledgeIds, ["knowledge"], `${block.id}.knowledgeIds`);
    if (block.kind === "formula") uses(owner, block.symbolIds, ["knowledge"], `${block.id}.symbolIds`);
    if (block.kind === "quote") { use(owner, block.spanRef, ["span"], `${block.id}.spanRef`); const span = pkg.sources.flatMap((source) => source.spans).find((row) => row.id === block.spanRef); if (span?.exactQuote !== block.exactText) issue("content.quote", block.id, "直接摘录必须与已校验片段完全一致。"); }
    if (block.kind === "figure") { use(owner, block.assetRef, ["asset"], `${block.id}.assetRef`); use(owner, block.sourceSpanRef, ["span"], `${block.id}.sourceSpanRef`); const asset = pkg.meta.assets.find((row) => row.id === block.assetRef); if (asset?.purpose !== "figure" || asset.sourceSpanRef !== block.sourceSpanRef) issue("content.figure", block.id, "图表必须绑定真正的来源图像素材。"); }
    if (block.kind === "table" && (!block.columns.length || block.units.length !== block.columns.length || block.rows.some((row) => row.length !== block.columns.length))) issue("content.table", block.id, "表头、单位和各行列数必须一致。");
    if (block.kind === "comparison") { if (!block.conditions.length || !block.dimensions.length || block.items.length < 2 || block.items.some((item) => !worlds.has(item.worldId) || item.values.length !== block.dimensions.length)) issue("content.comparison", block.id, "比较需列明条件、维度、世界和对应值。"); }
    if (block.kind === "worked_steps") { if (!block.steps.length) issue("content.steps", block.id, "例题步骤不能为空。"); for (const step of block.steps) uses(owner, step.evidenceIds, ["evidence"], `${block.id}.steps.evidenceIds`); }
  }
  const coverage = getCoverage(pkg);
  if (coverage.unaccountedBlockIds.length) issue("coverage.unaccounted", "meta.detailBlockIds", "详细范围内有正文块没有逐段研究或明确缺口记录。");
  if (pkg.meta.completionLevel === "complete" && !coverage.complete) issue("coverage.false_completion", "meta.completionLevel", "登记缺口不等于完成研究，不能标记全覆盖。");
  if (pkg.meta.completionLevel === "usable_with_gaps" && coverage.requiredGapBlockIds.length) issue("coverage.required_gap", "meta.completionLevel", "必需范围缺口不能封存为可用包。");
  if (!issues.length) for (const item of validatePlayableGraph(pkg).issues) issue(item.code, item.fieldRef, item.message);
  return { valid: issues.length === 0, issues, coverage };
}

function hasDirectedCycle(edges: readonly (readonly string[])[]): boolean {
  const outgoing = new Map<string, Set<string>>();
  const degrees = new Map<string, number>();
  for (const edge of edges) {
    const from = edge.at(0)!; const to = edge.at(1)!;
    if (!degrees.has(from)) degrees.set(from, 0);
    if (!degrees.has(to)) degrees.set(to, 0);
    const targets = outgoing.get(from) ?? new Set<string>();
    if (!targets.has(to)) { targets.add(to); degrees.set(to, (degrees.get(to) ?? 0) + 1); }
    outgoing.set(from, targets);
  }
  const queue = [...degrees].filter(([, degree]) => degree === 0).map(([id]) => id);
  let processed = 0;
  for (let cursor = 0; cursor < queue.length; cursor++) {
    const id = queue.at(cursor)!; processed++;
    for (const target of outgoing.get(id) ?? []) { const degree = (degrees.get(target) ?? 0) - 1; degrees.set(target, degree); if (degree === 0) queue.push(target); }
  }
  return processed !== degrees.size;
}

export function parseReadingPackage(input: unknown): ReadingPackage {
  const validation = validatePackage(input);
  if (!validation.valid || !isPackageShape(input, validation.issues)) throw new Error(`reading_package_invalid: ${validation.issues[0]?.code ?? "unknown"}`);
  return structuredClone(input);
}
