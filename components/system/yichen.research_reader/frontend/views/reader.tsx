import { ArrowLeft, ArrowRight, BookmarkPlus, BookOpen, Check, ChevronLeft, ChevronRight, Eye, GitBranch, GraduationCap, History, LocateFixed, Pause, Play, Presentation, Quote, RotateCcw, SkipForward, StickyNote } from "lucide-react";
import { conditionMatches } from "../domain/selectors.js";
import type { Checkpoint, ContentBlock, PlayerView, PresentationSettings, ReadingProjection, SlideView } from "../domain/types.js";
import type { ReaderPageProps } from "../view.js";
import { ContentBlocks, EmptyState, EvidenceLinks, KIND_LABELS, StatusTag } from "./content.js";
import classroomDefault from "../assets/classroom-default.png";
import guideDefault from "../assets/guide-default.png";
import { ReadingImage } from "./formula.js";

const RELATION_LABELS = new Map(Object.entries({ defines: "定义", requires: "依赖", supports: "支持", challenges: "质疑", qualifies: "限定", exemplifies: "例证", contrasts: "比较", refers_to: "关联", precedes: "先于", knows: "知晓", foreshadows: "伏笔", resolves: "回收" }));
const shortLabel = (value: string, limit: number) => { const chars = Array.from(value); return chars.length > limit ? `${chars.slice(0, limit).join("")}…` : value; };

function unrenderedEvidenceIds(ids: readonly string[], blocks: readonly ContentBlock[]) {
  const renderedIds = new Set(blocks.flatMap((block) => block.kind === "worked_steps" ? block.steps.flatMap((step) => step.evidenceIds) : "evidenceIds" in block ? block.evidenceIds : []));
  return Array.from(new Set(ids)).filter((id) => !renderedIds.has(id));
}

export function ReadingBoard({ projection: p, unitId }: { projection: ReadingProjection; unitId: string }) {
  const unit = p.units.find((entry) => entry.id === unitId);
  const items = p.knowledge.filter((entry) => entry.unitIds.includes(unitId) || unit?.knowledgeIds.includes(entry.id)).slice(0, 3);
  const positions = items.length === 1 ? [320] : items.length === 2 ? [170, 470] : [110, 320, 530];
  const relations = p.relations.filter((entry) => items.some((item) => item.id === entry.fromRef) && items.some((item) => item.id === entry.toRef));
  return <div className="rr-reading-board">
    <div className="rr-board-heading"><span><GitBranch size={16} aria-hidden="true" />{unit?.title ?? "当前学习单元"}</span><span className="rr-caption">知识与证据</span></div>
    {items.length ? <svg className="rr-board-diagram" viewBox="0 0 640 174" role="img" aria-label="本单元知识项及其已记录的关系">
      <title>本单元知识项及其已记录的关系</title>
      {relations.map((relation) => { const from = positions.at(items.findIndex((item) => item.id === relation.fromRef)) ?? 110; const to = positions.at(items.findIndex((item) => item.id === relation.toRef)) ?? 530; return <g key={relation.id}><line className="rr-diagram-line" x1={from + (to > from ? 78 : -78)} x2={to + (to > from ? -78 : 78)} y1="82" y2="82" /><text className="rr-diagram-relation" x={(from + to) / 2} y="51" textAnchor="middle">{RELATION_LABELS.get(relation.kind)}</text></g>; })}
      {items.map((item, index) => <g key={item.id} className={`rr-diagram-node rr-node-${item.epistemicKind}`}><title>{item.label}：{item.statement}</title><rect x={(positions.at(index) ?? 320) - 78} y="62" width="156" height="56" rx="4" /><text className="rr-diagram-title" x={positions.at(index)} y="86" textAnchor="middle">{shortLabel(item.label, 10)}</text><text className="rr-diagram-kind" x={positions.at(index)} y="105" textAnchor="middle">{KIND_LABELS.get(item.epistemicKind)}</text><text className="rr-diagram-count" x={positions.at(index)} y="143" textAnchor="middle">{item.evidenceIds.length} 条来源依据</text></g>)}
    </svg> : <p className="rr-board-empty">本单元没有可见的知识关系。</p>}
    {items.length ? <div className="rr-board-compact"><ul aria-label="本单元知识项与证据数量">{items.map((item) => <li key={item.id}><strong>{item.label}</strong><div><StatusTag>{KIND_LABELS.get(item.epistemicKind)}</StatusTag><span>{item.evidenceIds.length} 条来源依据</span></div></li>)}</ul>{relations.length ? <ul className="rr-board-compact-relations" aria-label="已记录的知识关系">{relations.map((relation) => <li key={relation.id}>{items.find((item) => item.id === relation.fromRef)?.label}<span>{RELATION_LABELS.get(relation.kind)}</span>{items.find((item) => item.id === relation.toRef)?.label}</li>)}</ul> : null}</div> : null}
    {items[0] ? <p className="rr-board-thought">{items[0].statement}</p> : null}
  </div>;
}

export function CheckpointView({ checkpoint, ...props }: ReaderPageProps & { checkpoint: Checkpoint }) {
  const attempt = props.session.attempts.filter((entry) => entry.checkpointId === checkpoint.id).slice(-1)[0];
  const option = checkpoint.options.find((entry) => entry.id === attempt?.optionId);
  return <section className="rr-checkpoint" aria-label="阅读检查点">
    <h3><GraduationCap size={18} aria-hidden="true" />想一想</h3>
    <ContentBlocks blocks={checkpoint.question} onEvidence={props.onEvidence} />
    <div className="rr-checkpoint-options">{checkpoint.options.map(entry => <button key={entry.id} type="button" className="rr-option-button" aria-pressed={attempt?.optionId === entry.id} onClick={() => props.onAction({ type: "answer", checkpointId: checkpoint.id, optionId: entry.id })}>{attempt?.optionId === entry.id ? <Check size={16} aria-hidden="true" /> : <span className="rr-option-marker" aria-hidden="true" />}{entry.label}</button>)}</div>
    {attempt?.outcome === "skipped" ? <p className="rr-caption" role="status">本题已跳过，未记为答对。</p> : option ? <div className="rr-answer-feedback" role="status"><strong>{attempt?.outcome === "correct" ? "这个选择有依据" : attempt?.outcome === "self_assessed" ? "已记录你的判断" : "换个角度核对"}</strong><ContentBlocks blocks={option.feedback} onEvidence={props.onEvidence} /></div> : checkpoint.hints.length ? <details className="rr-inline-details"><summary>查看提示</summary><ContentBlocks blocks={checkpoint.hints} onEvidence={props.onEvidence} /></details> : null}
    <button type="button" className="rr-text-button rr-checkpoint-skip" disabled={attempt?.outcome === "skipped"} onClick={() => props.onAction({ type: "skip_checkpoint", checkpointId: checkpoint.id })}><SkipForward size={15} aria-hidden="true" />跳过本题</button>
  </section>;
}

export function VisualNovelPage({ player, ...props }: ReaderPageProps & { player: PlayerView }) {
  const { scene, beat, speaker } = player;
  if (!scene || !beat) return <EmptyState title="当前场景不可用">该位置不在当前世界或已披露范围内。请从阅读总览选择可用单元。</EmptyState>;
  const unit = props.projection.units.find((entry) => entry.id === scene.unitId);
  const checkpoint = player.atSceneEnd ? props.projection.checkpoints.find((entry) => entry.id === scene.checkpointId) : undefined;
  const awaitingAnswer = checkpoint && !props.session.attempts.some((entry) => entry.checkpointId === checkpoint.id);
  const settings = props.session.settings;
  const routeComplete = player.ended && props.session.readSceneIds.includes(scene.id);
  const readScenes = props.session.readSceneIds.map((id) => props.projection.scenes.find((entry) => entry.id === id)).filter((entry) => entry !== undefined);
  const unitSlide = props.projection.slides.filter((entry) => entry.unitId === scene.unitId && !entry.appendix)
    .sort((a, b) => a.order - b.order || a.id.localeCompare(b.id, "en"))[0];
  return <div className="rr-player-page">
    <div className="rr-view-toolbar"><div className="rr-reader-position"><span>{unit?.title ?? "阅读场景"}</span><strong>{scene.title}</strong></div><div className="rr-button-row"><div className="rr-segmented rr-mode-switch" aria-label="呈现方式"><button type="button" aria-pressed="true"><BookOpen size={16} aria-hidden="true" />视觉小说</button><button type="button" aria-pressed="false" onClick={() => props.onNavigate("courseware")}><Presentation size={16} aria-hidden="true" />课件</button></div><button type="button" className="rr-icon-button" title="定位到本单元课件首页" aria-label="定位到本单元课件首页" disabled={!unitSlide} onClick={() => { if (unitSlide) { props.onAction({ type: "slide", slideId: unitSlide.id }); props.onNavigate("courseware"); } }}><LocateFixed size={18} aria-hidden="true" /></button><button type="button" className="rr-icon-button" title="为当前场景添加书签" aria-label="为当前场景添加书签" onClick={() => props.onAction({ type: "bookmark", label: `${unit?.title ?? "阅读"} · ${scene.title}` })}><BookmarkPlus size={18} aria-hidden="true" /></button></div></div>
    <div className="rr-novel-stage" data-stage={scene.stage}>
      <ReadingImage className="rr-stage-background" source={classroomDefault} alt="" />
      {settings.showCharacters ? <ReadingImage className="rr-stage-guide" source={guideDefault} alt="研读引导角色示例" /> : null}
      {settings.showCharacters && speaker ? <aside className={`rr-cast rr-cast-${speaker.accent}`}><span className="rr-cast-avatar" aria-hidden="true">{Array.from(speaker.displayName).slice(-1).join("")}</span><strong>{speaker.displayName}</strong><span>{speaker.description}</span><StatusTag>{speaker.role === "skeptic" ? "追问者" : speaker.role === "learner" ? "同行读者" : speaker.role === "original_character" ? "原作人物" : "研究引导"}</StatusTag></aside> : null}
      <ReadingBoard projection={props.projection} unitId={scene.unitId} />
    </div>
    <section className="rr-dialogue" aria-live="polite" aria-atomic="false"><div className="rr-dialogue-heading"><h1>{speaker?.displayName ?? "旁白"}</h1><span>{props.session.beatIndex + 1} / {scene.beats.length}</span>{beat.nonFactual ? <StatusTag tone="warning">解释或改编，非原文事实</StatusTag> : null}</div><ContentBlocks blocks={beat.body} onEvidence={props.onEvidence} className="rr-reading-text" /><EvidenceLinks ids={unrenderedEvidenceIds(beat.evidenceIds, beat.body)} onEvidence={props.onEvidence} />
      {checkpoint ? <CheckpointView {...props} checkpoint={checkpoint} /> : null}
      {player.atSceneEnd && player.choices.length ? <div className="rr-choices" aria-label="选择阅读路线">{player.choices.map((choice) => <button type="button" key={choice.id} className="rr-choice" onClick={() => props.onAction({ type: "choose", choiceId: choice.id })}><GitBranch size={18} aria-hidden="true" /><span><strong>{choice.label}</strong><small>{choice.intent}</small></span><ArrowRight size={17} aria-hidden="true" /></button>)}</div> : null}
      {routeComplete ? <div className="rr-route-ending" role="status"><Check size={19} aria-hidden="true" /><div><strong>当前路线已读完</strong><span>可以回查证据、切换课件，或从历史位置回看。</span></div></div> : null}
    </section>
    <div className="rr-player-controls"><div className="rr-button-row"><button type="button" className={`rr-icon-button${settings.autoPlay ? " rr-is-active" : ""}`} aria-pressed={settings.autoPlay} title={settings.autoPlay ? "暂停自动推进" : "自动推进（选择处暂停）"} aria-label={settings.autoPlay ? "暂停自动推进" : "自动推进（选择处暂停）"} onClick={() => props.onAction({ type: "settings", patch: { autoPlay: !settings.autoPlay } })}>{settings.autoPlay ? <Pause size={17} aria-hidden="true" /> : <Play size={17} aria-hidden="true" />}</button><label className="rr-inline-select"><span>推进速度</span><select value={settings.textSpeed} onChange={(event) => props.onAction({ type: "settings", patch: { textSpeed: event.target.value as PresentationSettings["textSpeed"] } })}><option value="slow">慢</option><option value="normal">标准</option><option value="fast">快</option><option value="instant">最快</option></select></label><button type="button" className="rr-icon-button" title="到原文页核对当前证据" aria-label="到原文页核对当前证据" onClick={() => { const id = beat.evidenceIds[0] ?? scene.focusRefs.find((ref) => props.projection.evidence.some((entry) => entry.id === ref)); if (id) props.onEvidence(id); else props.onNavigate("source"); }}><Quote size={18} aria-hidden="true" /></button></div><button type="button" className="rr-button rr-primary" disabled={routeComplete || player.atSceneEnd && (player.choices.length > 0 || !!awaitingAnswer)} onClick={() => props.onAction({ type: "advance" })}>{routeComplete ? "阅读结束" : player.ended ? "完成本路线" : player.atSceneEnd && player.choices.length ? "请选择路线" : awaitingAnswer ? "请先完成思考" : player.atSceneEnd ? "继续主线" : "下一句"}<ArrowRight size={17} aria-hidden="true" /></button></div>
    <details className="rr-disclosure rr-history"><summary><History size={17} aria-hidden="true" /><span>已读历史</span><span className="rr-caption">{readScenes.length} 个场景</span></summary>{readScenes.length ? <ol>{readScenes.map((entry) => <li key={entry.id}><span>{entry.title}</span><button type="button" className="rr-text-button" onClick={() => props.onAction({ type: "rewind", sceneId: entry.id })}><RotateCcw size={14} aria-hidden="true" />回到此处回看</button></li>)}</ol> : <p className="rr-caption">完成第一个场景后，这里会留下可回读的位置。</p>}</details>
  </div>;
}

export function CoursewarePage({ slideView, ...props }: ReaderPageProps & { slideView: SlideView }) {
  const { slide, note } = slideView;
  if (!slide) return <EmptyState title="当前没有可用课件">请从阅读总览选择已生成且处于披露范围内的单元。</EmptyState>;
  const slides = props.projection.slides.slice().sort((a, b) => a.order - b.order || a.id.localeCompare(b.id, "en"));
  const index = slides.findIndex((entry) => entry.id === slide.id);
  const previous = index > 0 ? slides.at(index - 1) : undefined;
  const next = slides.at(index + 1);
  const checkpoint = props.projection.checkpoints.find((entry) => entry.id === note?.checkpointId);
  const stepCount = note?.revealSteps.length ?? 0;
  const unit = props.projection.units.find((entry) => entry.id === slide.unitId);
  const branches = slide.branchTargetSlideIds.map((id) => slides.find((entry) => entry.id === id)).filter((entry) => entry !== undefined);
  const canStartUnit = props.projection.scenes.some((entry) => entry.unitId === slide.unitId && conditionMatches(entry.entryCondition, props.session));
  return <div className="rr-courseware-page">
    <div className="rr-view-toolbar"><label className="rr-slide-picker"><span>课件目录</span><select value={slide.id} onChange={(event) => props.onAction({ type: "slide", slideId: event.target.value })}>{slides.map((entry, ordinal) => <option key={entry.id} value={entry.id}>{ordinal + 1}. {entry.title}{entry.appendix ? "（附页）" : ""}</option>)}</select></label><div className="rr-button-row"><div className="rr-segmented rr-mode-switch" aria-label="呈现方式"><button type="button" aria-pressed="false" onClick={() => props.onNavigate("visual_novel")}><BookOpen size={16} aria-hidden="true" />视觉小说</button><button type="button" aria-pressed="true"><Presentation size={16} aria-hidden="true" />课件</button></div><button type="button" className="rr-icon-button" title="从本单元开始阅读" aria-label="从本单元开始阅读" disabled={!canStartUnit} onClick={() => { if (canStartUnit) { props.onAction({ type: "start_unit", unitId: slide.unitId }); props.onNavigate("visual_novel"); } }}><LocateFixed size={18} aria-hidden="true" /></button><button type="button" className={`rr-icon-button${props.session.settings.showNotes ? " rr-is-active" : ""}`} aria-pressed={props.session.settings.showNotes} aria-label="显示讲者备注" title="显示讲者备注" onClick={() => props.onAction({ type: "settings", patch: { showNotes: !props.session.settings.showNotes } })}><StickyNote size={18} aria-hidden="true" /></button></div></div>
    <div className="rr-lecture-layout" data-notes={props.session.settings.showNotes ? "visible" : "hidden"}><article className={`rr-slide rr-slide-${slide.kind}`}><div className="rr-slide-meta"><span>{unit?.title ?? "课堂课件"}</span><span>{index + 1} / {slides.length}</span></div><h1>{slide.title}</h1><p className="rr-slide-lead">{slide.lead}</p><ContentBlocks blocks={slideView.visibleBody} onEvidence={props.onEvidence} className="rr-reading-text" />{!slideView.visibleBody.length && stepCount ? <p className="rr-slide-ready"><Eye size={20} aria-hidden="true" />准备好后展开第一步</p> : null}<div className="rr-slide-evidence"><EvidenceLinks ids={unrenderedEvidenceIds(slide.evidenceIds, slideView.visibleBody)} onEvidence={props.onEvidence} /></div>{branches.length || slide.returnSlideId ? <div className="rr-slide-branches">{branches.map((entry) => <button key={entry.id} type="button" className="rr-button rr-quiet" onClick={() => props.onAction({ type: "slide", slideId: entry.id })}><GitBranch size={16} aria-hidden="true" />{entry.title}</button>)}{slide.returnSlideId ? <button type="button" className="rr-button rr-quiet" onClick={() => props.onAction({ type: "slide", slideId: slide.returnSlideId! })}><ArrowLeft size={16} aria-hidden="true" />返回主课件</button> : null}</div> : null}</article>
      {props.session.settings.showNotes ? <aside className="rr-presenter-notes"><h2><StickyNote size={17} aria-hidden="true" />讲者备注</h2>{note ? <><ContentBlocks blocks={note.body} onEvidence={props.onEvidence} />{note.transition ? <p className="rr-note-transition">过渡：{note.transition}</p> : null}{note.answer.length ? <details className="rr-inline-details"><summary>参考解答</summary><ContentBlocks blocks={note.answer} onEvidence={props.onEvidence} /></details> : null}{note.durationHintSeconds ? <p className="rr-caption">建议停留 {note.durationHintSeconds} 秒</p> : null}</> : <p className="rr-caption">这一页没有附加备注。</p>}</aside> : null}</div>
    {checkpoint ? <CheckpointView {...props} checkpoint={checkpoint} /> : null}
    <div className="rr-player-controls"><div className="rr-button-row"><button type="button" className="rr-icon-button" aria-label="上一页课件" title="上一页课件" disabled={!previous} onClick={() => { if (previous) props.onAction({ type: "slide", slideId: previous.id }); }}><ChevronLeft size={20} aria-hidden="true" /></button><span className="rr-caption rr-page-count">{index + 1} / {slides.length}</span><button type="button" className="rr-icon-button" aria-label="下一页课件" title="下一页课件" disabled={!next} onClick={() => { if (next) props.onAction({ type: "slide", slideId: next.id }); }}><ChevronRight size={20} aria-hidden="true" /></button></div><div className="rr-button-row">{stepCount ? <><button type="button" className="rr-icon-button" title="收起上一步" aria-label="收起上一步" disabled={props.session.slideStep <= 0} onClick={() => props.onAction({ type: "slide_step", direction: -1 })}><ChevronLeft size={18} aria-hidden="true" /></button><span className="rr-caption">揭示 {Math.min(props.session.slideStep, stepCount)} / {stepCount}</span><button type="button" className="rr-button rr-primary" disabled={props.session.slideStep >= stepCount} onClick={() => props.onAction({ type: "slide_step", direction: 1 })}>展开下一步<ArrowRight size={16} aria-hidden="true" /></button></> : <span className="rr-caption">静态完整页</span>}</div></div>
    <div className="rr-export-note"><span>文字课件 · 图片以替代说明、公式以文本导出</span><button type="button" className="rr-button" disabled={!props.onExportCourseware || props.busy} onClick={() => { void props.onExportCourseware?.(); }}><Presentation size={16} aria-hidden="true" />导出 PPTX</button><button type="button" className="rr-text-button" onClick={() => { void props.onExport(); }}>保存阅读包 JSON</button></div>
  </div>;
}
