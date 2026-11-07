import type { ReadingPackage, ValidationIssue } from "./types.js";
import type { RecordInfo } from "./records.js";

export function validateModeAnalysis(pkg: ReadingPackage, index: ReadonlyMap<string, RecordInfo>): ValidationIssue[] {
  const issues: ValidationIssue[] = [];
  for (const row of pkg.modeDetails) {
    const reference = (id: string | null, kinds: readonly string[], field: string, sameWorld = true) => {
      if (id === null) return;
      const target = index.get(id);
      if (!target || !kinds.includes(target.kind)) { issues.push({ code: "mode.reference", fieldRef: `${row.id}.analysis.${field}`, message: "专表引用不存在或记录种类不匹配。" }); return; }
      if (sameWorld && target.worldId && row.worldId !== target.worldId) issues.push({ code: "world.reference", fieldRef: `${row.id}.analysis.${field}`, message: "普通专表引用不得跨世界。" });
      if (target.visibility && (row.visibility.minReveal < target.visibility.minReveal || target.visibility.routes.length && (!row.visibility.routes.length || row.visibility.routes.some(route => !target.visibility?.routes.includes(route))))) {
        issues.push({ code: "visibility.mode", fieldRef: `${row.id}.analysis.${field}`, message: "专项分析不能早于其引用内容披露。" });
      }
    };
    const references = (ids: readonly string[], kinds: readonly string[], field: string) => { for (const id of ids) reference(id, kinds, field); };
    if (row.mode === "academic") {
      switch (row.category) {
        case "question": references(row.analysis.actualEvidenceIds, ["evidence"], "actualEvidenceIds"); break;
        case "method":
          if (!row.analysis.inputs.length || !row.analysis.outputs.length || !row.analysis.steps.length) issues.push({ code: "academic.method", fieldRef: row.id, message: "方法需明确输入、输出与步骤；未报告复杂度使用空列表，不编造结论。" });
          break;
        case "experiment":
          if (!row.analysis.dataset.trim() || !row.analysis.metrics.length || row.analysis.metrics.some(metric => !metric.name.trim() || !metric.results.length || metric.results.some(result => !result.label.trim() || !result.value.trim()))) {
            issues.push({ code: "academic.experiment", fieldRef: row.id, message: "实验需具体比较设置、指标和结果；未知样本数或不确定性必须保留null。" });
          }
          break;
        case "source_object": reference(row.analysis.sourceObjectRef, ["asset", "span", "source_block"], "sourceObjectRef"); references(row.analysis.supportsClaimIds, ["knowledge"], "supportsClaimIds"); break;
        case "limitation": references(row.analysis.affectedClaimIds, ["knowledge"], "affectedClaimIds"); break;
        case "cross_check": reference(row.analysis.earlierRef, ["unit", "study", "knowledge", "span"], "earlierRef"); reference(row.analysis.laterRef, ["unit", "study", "knowledge", "span"], "laterRef"); break;
      }
    } else if (row.mode === "textbook") {
      switch (row.category) {
        case "reader_support": break; // profileRef is a business profile reference, never file authority.
        case "objective": reference(row.analysis.objectiveId, ["objective"], "objectiveId"); reference(row.analysis.unitId, ["unit"], "unitId"); references(row.analysis.prerequisiteIds, ["unit", "knowledge"], "prerequisiteIds"); break;
        case "misconception": reference(row.analysis.correctiveExplanationRef, ["explanation"], "correctiveExplanationRef"); break;
        case "sequence":
          reference(row.analysis.intuitionRef, ["explanation"], "intuitionRef"); reference(row.analysis.exampleRef, ["explanation"], "exampleRef");
          reference(row.analysis.guidedPracticeRef, ["checkpoint"], "guidedPracticeRef"); reference(row.analysis.independentPracticeRef, ["checkpoint"], "independentPracticeRef"); reference(row.analysis.transferRef, ["checkpoint", "explanation", "mode_detail"], "transferRef"); break;
        case "analogy": reference(row.analysis.analogyRef, ["knowledge", "explanation"], "analogyRef"); reference(row.analysis.transferQuestionRef, ["checkpoint"], "transferQuestionRef"); if (!row.analysis.breakdownBoundary.trim()) issues.push({ code: "analogy.boundary", fieldRef: row.id, message: "类比必须说明失效边界。" }); break;
        case "route": references([...row.analysis.requiredUnitIds, ...row.analysis.optionalUnitIds, ...row.analysis.reviewUnitIds], ["unit"], "unitIds"); break;
      }
    } else {
      const facts = ["knowledge", "mode_detail"];
      switch (row.category) {
        case "character": reference(row.analysis.characterId, facts, "characterId"); for (const trait of [...row.analysis.traitsAsStated, ...row.analysis.traitsAsInferred]) references(trait.evidenceIds, ["evidence"], "traits.evidenceIds"); break;
        case "event": reference(row.analysis.eventId, facts, "eventId"); references(row.analysis.participantIds, facts, "participantIds"); references(row.analysis.sourceSpanRefs, ["span"], "sourceSpanRefs"); for (const cause of row.analysis.causesOrPossibleCauses) { reference(cause.eventId, facts, "cause.eventId"); references(cause.evidenceIds, ["evidence"], "cause.evidenceIds"); } break;
        case "perspective": reference(row.analysis.characterId, facts, "characterId"); reference(row.analysis.eventOrFactId, facts, "eventOrFactId"); reference(row.analysis.knownSinceRef, ["span", "study", "knowledge", "mode_detail"], "knownSinceRef"); reference(row.analysis.narratorRef, facts, "narratorRef"); break;
        case "clue": case "theme": reference(row.analysis.firstSeenRef, ["span", "study", "knowledge", "mode_detail"], "firstSeenRef"); reference(row.analysis.resolutionRef, facts, "resolutionRef"); references(row.analysis.themeIds, facts, "themeIds"); break;
        case "route": references(row.analysis.canonicalEventIds, facts, "canonicalEventIds"); for (const mapping of row.analysis.sceneMapping) { reference(mapping.eventId, facts, "sceneMapping.eventId"); reference(mapping.sceneId, ["scene"], "sceneMapping.sceneId"); } break;
        case "adaptation": reference(row.analysis.divergenceEventId, facts, "divergenceEventId", false); references(row.analysis.alternativeEventIds, facts, "alternativeEventIds"); reference(row.analysis.endingSceneId, ["scene"], "endingSceneId"); break;
      }
    }
  }
  return issues.slice(0, 200);
}
