import type {
  ContentBlock, Evidence, Explanation, Knowledge, ModeDetail, ReadingMode, ReadingPackage,
  RecordBase, Scene, SemanticDependency, SourceSnapshot, Visibility,
} from "./types.js";

const visible = (minReveal = 0): Visibility => ({ minReveal, placeholderTitle: "尚未披露的内容", routes: [] });
const dep = (...refs: string[]): SemanticDependency[] => refs.map((ref) => ({ ref, revision: 1 }));

interface DemoText {
  title: string; question: string; answer: string; sections: [string, string, string]; paragraphs: [string, string, string];
  labels: [string, string, string]; statements: [string, string, string]; explanations: [string, string, string]; limits: [string, string, string];
  branchLabels: [string, string]; branchBodies: [string, string]; checkpoint: string; options: [string, string];
}

const MATERIAL: Record<ReadingMode, DemoText> = {
  academic: {
    title: "同一测试集上的四个百分点", question: "数字较高，是否就能证明方法普遍更好？",
    answer: "在给定测试集上，A 比 B 高 4 个百分点；没有重复试验或跨域数据，不能据此外推。",
    sections: ["比较条件", "结果与计算", "结论边界"],
    paragraphs: [
      "这是一篇自编研究片段。我们比较方法 A 与基线 B 在同一个测试集上的分类准确率，训练预算相同。",
      "在这个测试集上，A 的准确率是 84%，B 是 80%。这里只报告一次实验，没有重复试验的方差。",
      "上述结果只适用于这个测试集与训练预算；跨领域泛化和随机波动仍然没有得到验证。",
    ],
    labels: ["可比条件", "百分点与相对变化", "尚未证明的泛化"],
    statements: ["比较固定了测试集和训练预算。", "84%-80%=4 个百分点；相对基线变化为 (84-80)/80=5%。", "一次、单一测试集的结果不足以证明普遍优越。"],
    explanations: ["先对齐测试集和预算，再比较数字。这些条件不是装饰，而是比较能回答什么问题的边界。", "百分点是两个百分数直接相减；相对变化以 80% 为分母。5% 是本例计算出的解释，不是另一项原文实验。", "未报告方差不是方差为零，也不是证明差异无效；它意味着随机波动的大小仍不清楚。"],
    limits: ["只涉及已列出的控制条件。", "不能从两项准确率推出统计显著性。", "没有跨域、重复试验或误差条数据。"],
    branchLabels: ["把差值算清楚", "检查外推边界"],
    branchBodies: ["先算绝对差：84%-80%=4 个百分点。再算相对基线变化：4/80=5%。两种量回答的问题不同。", "如果换了测试集，我们手里没有对应结果。若没有重复实验，也无法从这段材料估计波动。较高的数字仍然只是当前设置中的观察。"],
    checkpoint: "仅凭这次实验，哪句话最稳妥？", options: ["A 在当前设置中更高，但普遍优势尚未证明。", "A 在所有领域至少提高 4%。"],
  },
  textbook: {
    title: "一次用比例解决的小问题", question: "怎样从每份的数量推到多份的数量？",
    answer: "先保持每份数量不变，再用份数相乘；遇到固定费用或每份变化时，不能直接套用。",
    sections: ["先理解每份", "一个完整例题", "检查模型边界"],
    paragraphs: [
      "这是一份自编教材片段。一盒装 3 支笔，每盒数量相同。总支数等于每盒支数乘盒数。",
      "买 4 盒时，可以列出 3+3+3+3=12，也可以计算 3×4=12，所以一共是 12 支笔。",
      "只有每盒数量相同且不另加散装笔时，才可直接用这个乘法模型。若另送 2 支，就需要在乘积后再加 2。",
    ],
    labels: ["单位量", "从加法到乘法", "模型的适用条件"],
    statements: ["每盒 3 支是固定的单位量。", "4 个相同的 3 相加，得到 12。", "额外的 2 支不属于每盒单位量，须单独相加。"],
    explanations: ["先问一盒有多少，再问一共有几盒。把总数想成相同小组的合并，但不要把不同大小的小组合成相同单位量。", "逐组列出：第一盒 3 支、第二盒累计 6 支、第三盒累计 9 支、第四盒累计 12 支；乘法压缩的是这串相同加法。", "若另送 2 支，四盒本身仍是 12 支，总量则为 3×4+2=14。先判断条件，再决定算式。"],
    limits: ["分组类比仅适用于固定的每组数量。", "盒数与每盒支数的单位不同。", "这不是任意关系都能用正比例的证明。"],
    branchLabels: ["一步一步数四盒", "换成有赠品的情境"],
    branchBodies: ["把四盒排开，每盒写下 3。累计总数依次是 3、6、9、12，最后把重复加法写成 3×4。", "若另送 2 支，不能把每盒都改成 5 支，因为赠品只出现一次。正确拆分是四盒的 12 支，再加赠品 2 支。"],
    checkpoint: "四盒各 3 支，另送 2 支，总共多少支？", options: ["3×4+2=14 支。", "(3+2)×4=20 支。"],
  },
  novel: {
    title: "没有响起的钟声", question: "人物的判断，何时能够算作故事已确认的事实？",
    answer: "阿遥把沉默解释为钟已停，后文却确认是报时锤卡住。人物相信的事必须与叙事事实分开。",
    sections: ["雨夜的观察", "人物的推测", "后文的确认"],
    paragraphs: [
      "这是一则自编短篇。雨夜，阿遥在旧站台等车。墙上的钟没有发出整点钟声，指针被屋檐的阴影遮住。",
      "阿遥对同伴说：‘钟一定停了，我们可能错过了末班车。’同伴只答：‘你听见了沉默，却还没看见钟面。’",
      "次日，管理员擦去钟面的水痕。指针一直在走，卡住的是报时锤；阿遥随后承认，昨夜的判断并没有充分依据。",
    ],
    labels: ["没有钟声的观察", "阿遥相信钟停了", "报时锤卡住的确认"],
    statements: ["叙述确认没有钟声，但钟面当时看不清。", "钟停了是阿遥的推测，不是当时已确认的事实。", "后文确认指针在走，异常来自报时锤。"],
    explanations: ["从人物能听见什么开始整理证据。没有钟声是一条观察；钟是否还走，是另一件尚未看到的事。", "对白展示阿遥的确信程度，却不自动把这句话变成叙述者确认的事实。同伴提出另一种观察路径，没有给出谜底。", "后文改变了对早先沉默的解释。导读路线只改变观察顺序，不改写雨夜事件，也不把现在的知识倒灌给当时人物。"],
    limits: ["当前观察不包括被遮住的钟面。", "角色语气不是事实证据。", "这是自编情节，不对应任何真实出版物。"],
    branchLabels: ["只核对雨夜的已知线索", "允许后文：对照管理员的发现"],
    branchBodies: ["把观察与解释分列：听见的是沉默；看不清的是钟面；钟停了是解释。原作并没有在此刻确认这个解释。", "管理员发现指针在走而报时锤卡住。早先线索被重新解释，但我们不改写人物昨夜所知道的事情。"],
    checkpoint: "读完雨夜对白时，哪句话仍然可靠？", options: ["阿遥相信钟停了，但当时证据不足。", "叙述者已经证实钟停了。"],
  },
};

/** All source text below is self-authored test material, never a real publication. */
export function createDemoPackage(mode: ReadingMode = "academic"): ReadingPackage {
  const material = mode === "academic" ? MATERIAL.academic : mode === "textbook" ? MATERIAL.textbook : MATERIAL.novel;
  const worldId = mode === "novel" ? "original" : "source";
  const reveal = (index: number) => mode === "novel" && index === 2 ? 2 : 0;
  const base = (id: string, index = 0, refs: string[] = []): RecordBase => ({ id, revision: 1, worldId, visibility: visible(reveal(index)), semanticDependencies: dep(...refs) });
  let blockNumber = 0;
  const text = (value: string, index = 0, knowledgeIds: string[] = [], evidenceIds: string[] = []): ContentBlock => ({
    id: `content_${mode}_${++blockNumber}`, visibility: visible(reveal(index)), semanticDependencies: dep(...knowledgeIds, ...evidenceIds), kind: "text", text: value, knowledgeIds, evidenceIds,
  });
  const source: SourceSnapshot = {
    id: `source_${mode}`, version: "synthetic_v1", title: `${material.title}（自编测试材料）`,
    mediaType: "text/plain", parserVersion: "synthetic-codepoint-v1", synthetic: true,
    blocks: material.paragraphs.map((paragraph, index) => ({ id: `p${index + 1}`, ordinal: index, kind: "paragraph", text: paragraph, section: material.sections.at(index)!, page: null, quality: "text", required: true, visibility: visible(reveal(index)) })),
    spans: material.paragraphs.map((paragraph, index) => ({ id: `span${index + 1}`, sourceRef: `source_${mode}`, sourceVersion: "synthetic_v1", blockId: `p${index + 1}`, start: 0, end: Array.from(paragraph).length, exactQuote: paragraph, prefix: "", suffix: "" })),
  };
  const knowledge: Knowledge[] = material.labels.map((label, index) => ({
    ...base(`k${index + 1}`, index), kind: mode === "novel" ? "event" : index === 0 && mode === "textbook" ? "term" : "claim", label, aliases: [], statement: material.statements.at(index)!,
    body: [text(material.statements.at(index)!, index, [], [`e${index + 1}`])],
    epistemicKind: mode === "academic" && index === 1 ? "interpretation" : "source_statement",
    conditions: [material.limits.at(index)!], evidenceIds: [`e${index + 1}`], prerequisiteIds: index === 1 ? ["k1"] : [], unitIds: [`u${index + 1}`],
  }));
  const evidence: Evidence[] = knowledge.map((item, index) => ({
    ...base(`e${index + 1}`, index), targetRef: item.id, sourceRef: source.id, spanRefs: [`span${index + 1}`], assetRefs: [],
    shortQuote: material.paragraphs.at(index)!, supportsWhat: material.statements.at(index)!, relationToTarget: index === 2 ? "limits" : "supports",
    checkLevel: "supplied_only", limitations: ["只核对本组件自编的三段测试材料；不构成现实研究或出版物引用。", material.limits.at(index)!],
  }));
  const explanations: Explanation[] = knowledge.map((item, index) => ({
    ...base(`x${index + 1}`, index, [item.id, `e${index + 1}`]), unitId: `u${index + 1}`, knowledgeIds: [item.id],
    purpose: index === 0 ? "intuition" : index === 1 ? "worked_example" : "limitation", audienceLevel: "跨领域初学者", depth: "standard",
    title: material.labels.at(index)!, body: [text(material.explanations.at(index)!, index, [item.id], [`e${index + 1}`])], misconceptionIds: [],
    analogyBoundary: mode === "textbook" && index === 0 ? "固定数量的小组只是本例模型；不能迁移到每组数量变化的情形。" : null, evidenceIds: [`e${index + 1}`],
  }));
  if (mode === "novel") {
    knowledge.push({ ...base("character_ayao"), kind: "character", label: "阿遥", aliases: [], statement: "阿遥是雨夜在站台等车的人物。",
      body: [text("原文把阿遥放在雨夜站台的观察位置。", 0, [], ["e_character"])], epistemicKind: "source_statement", conditions: ["仅据自编原文。"],
      evidenceIds: ["e_character"], prerequisiteIds: [], unitIds: ["u1"] });
    evidence.push({ ...base("e_character"), targetRef: "character_ayao", sourceRef: source.id, spanRefs: ["span1"], assetRefs: [], shortQuote: material.paragraphs[0],
      supportsWhat: "原文明确出现阿遥及其观察位置。", relationToTarget: "supports", checkLevel: "supplied_only", limitations: ["自编测试材料，非真实出版物。"] });
  }
  const detailBase = (index: number): Omit<ModeDetail, "mode" | "category" | "analysis"> => ({
    ...base(`mode${index + 1}`, index, [`k${index + 1}`, `e${index + 1}`]),
    title: material.labels.at(index)!, body: [text(material.explanations.at(index)!, index, [`k${index + 1}`], [`e${index + 1}`])], unitIds: [`u${index + 1}`], knowledgeIds: [`k${index + 1}`], evidenceIds: [`e${index + 1}`],
    assumptions: [], conditions: [material.limits.at(index)!], uncertainty: mode === "academic" && index === 2 ? "缺少重复试验和跨域验证。" : null,
    correctiveExplanationRef: index === 2 ? "x3" : null, storyTime: mode === "novel" ? index === 2 ? "次日" : "雨夜" : null,
    narrativeOrder: mode === "novel" ? index : null, beliefVsFact: mode === "novel" ? index === 1 ? "belief" : "fact" : null, divergenceRef: null,
  });
  const modeDetails: ModeDetail[] = mode === "academic" ? [
    { ...detailBase(0), mode, category: "method", analysis: { inputs: ["同一测试集与训练预算"], outputs: ["当前设置下的分类准确率"], steps: ["固定比较条件。", "分别记录A与B的准确率。"], complexityClaims: [] } },
    { ...detailBase(1), mode, category: "experiment", analysis: { dataset: "自编片段中的同一测试集", split: null, sampleSize: null, baselines: ["B"], metrics: [{ name: "准确率", unit: "%", results: [{ label: "A", value: "84" }, { label: "B", value: "80" }], uncertainty: null }], fairnessConditions: ["同一测试集。", "相同训练预算。"] } },
    { ...detailBase(2), mode, category: "limitation", analysis: { affectedClaimIds: ["k2"], validity: "external", missingEvidence: ["重复实验。", "跨领域测试。"], origin: "source" } },
  ] : mode === "textbook" ? [
    { ...detailBase(0), mode, category: "reader_support", analysis: { profileRef: "profile_default", assumedKnowledge: ["能按相同数量分组。"], languageLoad: "用每盒和总数区分单位。", mathLoad: "相同加法与基础乘法。", supportNeeds: ["先列出每一盒再压缩成乘法。"] } },
    { ...detailBase(1), mode, category: "objective", analysis: { objectiveId: "objective", unitId: "u2", prerequisiteIds: ["k1"], observableTask: "说出四盒固定单位量如何合并为12支。" } },
    { ...detailBase(2), mode, category: "misconception", analysis: { typicalWrongIdea: "把只赠送一次的2支算进每一盒。", whyPlausible: "混淆每盒数量与总量中的额外数量。", correctiveExplanationRef: "x3" } },
  ] : [
    { ...detailBase(0), mode, category: "event", analysis: { eventId: "k1", participantIds: ["character_ayao"], sourceSpanRefs: ["span1"], causesOrPossibleCauses: [] } },
    { ...detailBase(1), mode, category: "perspective", analysis: { characterId: "character_ayao", eventOrFactId: "k2", knownSinceRef: "span2", narratorRef: null } },
    { ...detailBase(2), mode, category: "clue", analysis: { firstSeenRef: "span1", possibleInterpretations: ["先区分没有听见钟声和钟停止走动。"], resolutionRef: "k3", themeIds: [] } },
  ];
  const scene = (id: string, title: string, body: string, index: number, nextSceneId: string | null, extra: Partial<Scene> = {}): Scene => ({
    ...base(id, index, [`x${index + 1}`]), unitId: `u${index + 1}`, routeId: "main", title, kind: "dialogue", stage: "research_board", assetRefs: [],
    beats: [{ ...base(`${id}_beat`, index, [`x${index + 1}`]), speakerId: "guide", emotion: "thoughtful", body: [text(body, index, [`k${index + 1}`], [`e${index + 1}`])], knowledgeIds: [`k${index + 1}`], evidenceIds: [`e${index + 1}`], nonFactual: false }],
    focusRefs: [`k${index + 1}`], entryCondition: { kind: "always" }, nextSceneId, choiceGroupId: null, returnSceneId: null, ending: null, checkpointId: null, ...extra,
  });
  const scenes: Scene[] = [
    scene("intro", "先看问题", material.explanations[0], 0, "decision", { kind: "introduction" }),
    scene("decision", "选择研究路径", mode === "novel" ? "我们先区分角色说的话与已观察到的事。你想从哪个角度核对？" : "现在已经有了基本条件。你想先把计算走一遍，还是先检查它的边界？", 1, null, { choiceGroupId: "route_choice" }),
    scene("branch_example", material.branchLabels[0], material.branchBodies[0], 1, null, { kind: "example", returnSceneId: "join", ending: "branch_end" }),
    scene("branch_limit", material.branchLabels[1], material.branchBodies[1], 2, null, { kind: "evidence", returnSceneId: "join", ending: "branch_end" }),
    scene("join", "带着理由回来", "两条路径回到同一个判断：把能确认的内容与尚不能确认的内容分开，接下来亲自选一句最稳妥的表述。", 1, "check"),
    scene("check", "试着判断", material.checkpoint, 1, "recap", { kind: "checkpoint", checkpointId: "checkpoint" }),
    scene("recap", "回顾与边界", material.explanations[2], 2, "ending", { kind: "recap" }),
    scene("ending", "本次研究结束", `${material.answer} 这段自编演示到此结束；它展示的是证据组织，不是真实论文、教材或小说的研究成果。`, 2, null, { kind: "ending", ending: "complete" }),
  ];
  const pkg: ReadingPackage = {
    meta: {
      id: `demo_${mode}`, revision: 1, schemaVersion: "reading-package-v1", mode, title: material.title,
      description: "自编合成示例，仅供组件交互与合同测试；不是上传材料的模型分析结果。", synthetic: true, completionLevel: "complete",
      sourceVersions: [{ sourceRef: source.id, version: source.version }], detailBlockIds: ["p1", "p2", "p3"], overviewBlockIds: ["p1", "p2", "p3"], allowedGapBlockIds: [],
      worlds: [{ id: worldId, kind: mode === "novel" ? "original" : "source", title: mode === "novel" ? "原作导读（自编）" : "来源研究", entrySceneId: "intro" }], assets: [],
      overview: { ...base("overview", 2, ["k1", "k2", "k3"]), centralQuestion: material.question, centralAnswer: material.answer,
        spine: material.sections, objectives: [{ id: "objective", text: "区分观察、解释和结论的适用边界。" }], mainRoute: ["intro", "decision", "join", "check", "recap", "ending"],
        coverageStatement: "总纲与逐段研究均仅覆盖这三段自编材料；未进行任何外部检索或真实出版物核验。", openQuestions: [material.limits[2]] },
    },
    sources: [source],
    units: material.sections.map((title, index) => ({ ...base(`u${index + 1}`, index), title, summary: material.statements.at(index)!, objective: material.labels.at(index)!, order: index, required: true, sourceBlockIds: [`p${index + 1}`], studyIds: [`study${index + 1}`], knowledgeIds: [`k${index + 1}`] })),
    studies: material.sections.map((title, index) => ({ ...base(`study${index + 1}`, index, [`k${index + 1}`, `e${index + 1}`]), level: "paragraph", parentStudyId: null, title,
      sourceSpanRefs: [`span${index + 1}`], unitIds: [`u${index + 1}`], rhetoricalRole: index === 0 ? "建立条件" : index === 1 ? "给出内容与解释" : "限定或回收",
      questionAnswered: material.labels.at(index)!, keyPoints: [material.statements.at(index)!], explanationRef: `x${index + 1}`, relationIds: index === 0 ? [] : [`relation${index}`],
      knowledgeIds: [`k${index + 1}`], evidenceIds: [`e${index + 1}`], difficulty: "需要区分来源陈述与研究解释。", treatment: "analysed", gapReason: null })),
    knowledge, evidence, explanations, modeDetails,
    relations: [
      { ...base("relation1", 1), fromRef: "k1", toRef: "k2", kind: mode === "novel" ? "qualifies" : "requires", rationale: mode === "novel" ? "人物判断的成立程度受观察条件限制。" : "后续解释依赖前面的比较或单位条件。", evidenceIds: ["e1", "e2"], direction: "directed", status: "supported" },
      { ...base("relation2", 2), fromRef: "k3", toRef: "k2", kind: "qualifies", rationale: "第三段明确界定第二段能推出什么，不能推出什么。", evidenceIds: ["e3"], direction: "directed", status: "supported" },
    ],
    checkpoints: [{ ...base("checkpoint", 1, ["x1", "x2"]), unitId: "u2", objectiveId: "objective", kind: "single_choice", question: [text(material.checkpoint, 1)],
      options: [
        { id: "option_careful", label: material.options[0], feedback: [text("这个表述保留了当前材料的条件和仍未知的部分。", 1, ["k2"], ["e2"])], explanationRef: "x2" },
        { id: "option_overclaim", label: material.options[1], feedback: [text("这个表述额外加入了材料没有支持的结论。回到来源，先检查已经观察到了什么。", 1, ["k1"], ["e1"])], explanationRef: "x1" },
      ], correctOptionIds: ["option_careful"], hints: [text("先找出这句话是否越过了已知条件。", 1)], solution: [text(material.options[0], 1, ["k2"], ["e2"])], remediationUnitIds: ["u1"], evidenceIds: ["e1", "e2"] }],
    references: [{ ...base("reference_source"), title: `${material.title}（自编测试材料，非出版物）`, authors: ["组件测试材料作者"], year: null, stableIdentifier: null, canonicalUrl: null,
      sourceRef: source.id, category: "source_citation", relatedUnitIds: ["u1", "u2"], reason: "这是本演示唯一的材料来源，没有外部论文或真实书目。", readFor: "核对三段原文与解释之间的对应。", checkLevel: "supplied_only", verifiedAt: null, accessStatus: "available", limitations: ["不构成真实文献推荐。"] }],
    cast: [
      { ...base("guide"), displayName: "知微", role: "guide", description: "合成演示中的研究引导者；不是原作人物或真实专家。", assetRefs: [], accent: "green" },
      { ...base("learner"), displayName: "小简", role: "learner", description: "合成演示中的提问者。", assetRefs: [], accent: "coral" },
    ], scenes,
    choices: [
      { ...base("choice_example", 1), groupId: "route_choice", fromSceneId: "decision", label: material.branchLabels[0], intent: "沿已写好的例子核对解释。", condition: { kind: "always" }, targetSceneId: "branch_example", effects: [{ kind: "record_choice", choiceId: "choice_example" }], returnSceneId: "join", optional: true, evidenceIds: ["e2"] },
      { ...base("choice_limit", 2), groupId: "route_choice", fromSceneId: "decision", label: material.branchLabels[1], intent: "沿已写好的边界分支回查来源。", condition: { kind: "always" }, targetSceneId: "branch_limit", effects: [{ kind: "record_choice", choiceId: "choice_limit" }], returnSceneId: "join", optional: true, evidenceIds: ["e3"] },
      { ...base("choice_continue", 1), groupId: "route_choice", fromSceneId: "decision", label: "先做一个判断", intent: "直接前往共同检查点。", condition: { kind: "always" }, targetSceneId: "join", effects: [{ kind: "record_choice", choiceId: "choice_continue" }], returnSceneId: null, optional: true, evidenceIds: ["e2"] },
    ],
    slides: material.sections.map((title, index) => ({ ...base(`slide${index + 1}`, index, [`x${index + 1}`]), deckId: "main_deck", unitId: `u${index + 1}`, objectiveId: "objective", order: index,
      kind: index === 1 ? "example" : index === 2 ? "recap" : "concept", title, lead: material.statements.at(index)!,
      body: index === 1 && mode === "academic" ? [
        { id: `content_${mode}_${++blockNumber}`, visibility: visible(), semanticDependencies: dep("k2", "e2"), kind: "table", columns: ["方法", "准确率"], rows: [["A", "84"], ["B", "80"]], units: ["", "%"], evidenceIds: ["e2"] },
        text(material.explanations.at(index)!, index, [`k${index + 1}`], [`e${index + 1}`]),
      ] : [text(material.explanations.at(index)!, index, [`k${index + 1}`], [`e${index + 1}`])],
      evidenceIds: [`e${index + 1}`], referenceIds: ["reference_source"], branchTargetSlideIds: [], returnSlideId: null, appendix: false })),
    notes: material.sections.map((_, index) => ({ ...base(`note${index + 1}`, index, [`x${index + 1}`]), slideId: `slide${index + 1}`, body: [text(`讲解提示：${material.explanations.at(index)!}`, index, [`k${index + 1}`], [`e${index + 1}`])],
      revealSteps: [], explanationRefs: [`x${index + 1}`], checkpointId: index === 1 ? "checkpoint" : null,
      answer: index === 1 ? [text(material.options[0], 1, ["k2"], ["e2"])] : [], durationHintSeconds: 90, transition: index === 2 ? "结束并回查原文。" : "先让读者说出依据，再继续下一单元。", exportPolicy: "presenter_only" })),
  };
  for (const note of pkg.notes) {
    const slide = pkg.slides.find((entry) => entry.id === note.slideId);
    note.revealSteps = slide?.body.map((block) => [block.id]) ?? [];
  }
  return pkg;
}
