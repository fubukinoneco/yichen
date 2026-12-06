import { buildQuestionTask, createDemoPackage, createSession } from "../../../../components/system/yichen.research_reader/frontend/domain/index.js";
import type { ContentBlock, ReadingAnswer, ReadingPackage, Scene } from "../../../../components/system/yichen.research_reader/frontend/domain/types.js";

export function questionFixture(pkg: ReadingPackage = createDemoPackage()) {
  const context = buildQuestionTask({ assetBindings: [], identity: { requestRef: "fixture-question", idempotencyKey: "fixture-submit", targetRef: "fixture-answer-target", targetRevision: 1, scopeRef: "fixture-scope", publicationIntentRef: "fixture-intent", expectedHeadRevision: pkg.meta.revision },
    package: pkg, session: createSession(pkg), question: "这份合成材料的观察能说明什么？", selectedSpanRefs: ["span1"], includeCurrentContext: true,
    profile: { level: "合成初学者", priorKnowledge: ["基础代数"], mathLevel: "基础代数", language: "简体中文", goal: "核对观察与适用条件" }, outputTargets: ["explanation", "interactive_branch", "slides"] }).snapshot;
  const visibility = { minReveal: 0, placeholderTitle: "", routes: [] as string[] };
  const dependencies = [{ ref: "k1", revision: 1 }];
  const text = (id: string, value: string): ContentBlock => ({ id, kind: "text", text: value, knowledgeIds: ["k1"], evidenceIds: ["fixture-answer-evidence"], visibility, semanticDependencies: dependencies });
  const scene = (id: string, value: string): Scene => ({ ...structuredClone(pkg.scenes[0]!), id, kind: "dialogue", title: value,
    beats: [{ ...structuredClone(pkg.scenes[0]!.beats[0]!), id: `${id}-beat`, body: [text(`${id}-body`, value)] }],
    choiceGroupId: null, nextSceneId: null, returnSceneId: null, checkpointId: null, ending: "complete" });
  const entry = scene("fixture-answer-entry", "合成回答旁支入口"); entry.ending = null; entry.choiceGroupId = "fixture-answer-choices";
  const explanation = scene("fixture-answer-explanation", "合成回答：核对前提条件");
  const ending = scene("fixture-answer-ending", "合成回答：继续检查证据");
  const slide = { ...structuredClone(pkg.slides[0]!), id: "fixture-answer-slide", title: "合成回答补充课件", body: [text("fixture-answer-slide-body", "补充课件必须保留观察的适用条件。")],
    lead: "本页与直接回答引用同一证据。", branchTargetSlideIds: [], returnSlideId: null, referenceIds: [], evidenceIds: ["fixture-answer-evidence"] };
  const note = { ...structuredClone(pkg.notes[0]!), id: "fixture-answer-note", slideId: slide.id, body: [text("fixture-answer-note-body", "合成讲者备注：先核对来源，再讨论推广。")],
    answer: [text("fixture-answer-note-answer", "合成参考解答，不表示真实模型结果。")], revealSteps: [["fixture-answer-slide-body"]], explanationRefs: [], checkpointId: null };
  const answer: ReadingAnswer = { id: "fixture-answer", revision: 1, schemaVersion: "reading-answer-v1", questionRef: context.requestRef, targetRef: context.targetRef, packageId: pkg.meta.id, packageRevision: pkg.meta.revision,
    completionLevel: "complete", worldId: context.worldId, visibility, semanticDependencies: dependencies,
    answerBlocks: [text("fixture-answer-text", "合成回答：这项观察只在所附材料的条件内成立。"), { id: "fixture-answer-list", kind: "list", ordered: true, items: ["保留来源条件", "不推断未给出的泛化证据"], evidenceIds: ["fixture-answer-evidence"], visibility, semanticDependencies: dependencies }],
    knowledgeRefs: ["k1"], newEvidenceRows: [{ ...structuredClone(pkg.evidence[0]!), id: "fixture-answer-evidence", targetRef: "fixture-answer-text", supportsWhat: "合成回答的来源条件", relationToTarget: "limits" }],
    sourceCheckLevel: "supplied_only", assumptions: ["仅使用所附合成材料。"], unresolvedPoints: ["没有真实重复实验数据。"], relatedUnitIds: ["u1"], suggestedNextActions: ["回查原文的比较设置。"],
    sceneEntryId: entry.id, optionalSceneRows: [entry, explanation, ending], optionalChoiceRows: [
      { ...structuredClone(pkg.choices[0]!), id: "fixture-answer-choice-explain", groupId: entry.choiceGroupId, fromSceneId: entry.id, targetSceneId: explanation.id,
        label: "核对前提", intent: "检查合成观察的适用条件", condition: { kind: "always" }, effects: [{ kind: "record_choice", choiceId: "fixture-answer-choice-explain" }], returnSceneId: null },
      { ...structuredClone(pkg.choices[0]!), id: "fixture-answer-choice-end", groupId: entry.choiceGroupId, fromSceneId: entry.id, targetSceneId: ending.id,
        label: "继续检查证据", intent: "沿合成回答的证据链阅读", condition: { kind: "always" }, effects: [{ kind: "record_choice", choiceId: "fixture-answer-choice-end" }], returnSceneId: null },
    ], slideEntryId: slide.id, optionalSlideRows: [slide], optionalPresenterRows: [note], optionalReferenceRows: [], correctionProposal: null, correctionCandidate: null };
  return { pkg, context, answer };
}
