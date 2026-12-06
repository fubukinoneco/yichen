import { useEffect, useState, useSyncExternalStore } from "react";
import type {
  ComponentAuthorRendererProps,
} from "../../../../apps/yichen-desktop-ui/src/components/component-authoring-api.js";
import { createReaderHostPorts } from "./host-ports.js";
import { ResearchReaderController } from "./controller.js";
import { ResearchReaderView } from "./view.js";
import { EmptyReadingWorkspace } from "./views/source-preparation.js";
import { DeliveredImageContext, FormulaContext, ImageContext } from "./views/formula.js";
import { projectDeliveredReadingImages } from "./delivered-images.js";
import { projectReadingPackage } from "./domain/index.js";

export function ResearchReaderRenderer({ runtime }: ComponentAuthorRendererProps) {
  const [controller, setController] = useState<ResearchReaderController | null>(null);
  const [phase, setPhase] = useState<"loading" | "ready" | "failed">("loading");
  useEffect(() => {
    let mounted = true;
    setPhase("loading");
    const acquire = runtime.acquireInstanceService;
    if (acquire === undefined) { setPhase("failed"); return; }
    const lease = acquire("research_reader.controller.v1", () => {
      const value = new ResearchReaderController(runtime, createReaderHostPorts(runtime));
      return { value, dispose: () => value.dispose(), releasePolicy: "deferred" };
    });
    const current = lease.value;
    let releaseProjection = () => {};
    void current.initialize().then(() => {
      if (!mounted) return;
      releaseProjection = current.resumeProjection();
      setController(current);
      setPhase("ready");
    }).catch(() => { if (mounted) setPhase("failed"); });
    return () => {
      mounted = false;
      releaseProjection();
      lease.release();
    };
  }, [runtime]);
  if (phase !== "ready" || controller === null) return (
    <div className="research-reader-component">
      <p role={phase === "failed" ? "alert" : "status"}>
        {phase === "failed" ? "研读组件初始化失败。请检查宿主工具授权后重新打开。" : "正在载入研读内容"}
      </p>
    </div>
  );
  return <ReadyReader controller={controller} />;
}

function ReadyReader({ controller }: { controller: ResearchReaderController }) {
  const state = useSyncExternalStore(controller.subscribe, controller.getSnapshot);
  const images = state.loaded ? projectDeliveredReadingImages(state.deliveredImages, projectReadingPackage(state.package, state.session)) : {};
  return <DeliveredImageContext.Provider value={images}><ImageContext.Provider value={(source, alt, className) => controller.renderImage(source, alt, className) ?? <span>{alt}</span>}><FormulaContext.Provider value={(source, displayMode) => controller.renderFormula(source, displayMode) ?? <span>{source}</span>}>{state.loaded ? <ResearchReaderView
    ordinaryChat={{ chat: controller.chat, onAsk: controller.askOrdinary }}
    package={state.package} session={state.session} page={state.page}
    busy={state.busy} error={state.error} questions={state.questions}
    questionDraft={state.questionDraft} questionOptions={state.questionOptions} answerPresentation={state.answerPresentation} selectedQuestionId={state.selectedQuestionId} taskDraft={state.taskDraft} selectedEvidence={state.selectedEvidence}
    preparedSource={state.preparedSource} sourceProgress={state.sourceProgress} storageState={state.storageState}
    lastExportPath={state.lastExportPath}
    taskHistory={{ owner: state.taskOwner, load: controller.loadTaskHistoryPage, archive: controller.archiveTaskHistory, exportCorrection: controller.exportHistoryCorrection }}
    onLoadCorrection={controller.loadQuestionCorrection} onExportCorrection={controller.exportQuestionCorrection} onAdoptCorrection={controller.adoptQuestionCorrection}
    onQuestionDraft={controller.setQuestionDraft} onTaskDraft={controller.setTaskDraft} onSelectEvidence={controller.selectEvidence}
    onQuestionOptions={controller.setQuestionOptions} onSelectQuestion={controller.selectQuestion} onAnswerPresentation={controller.openAnswerPresentation} onAnswerAction={controller.actOnAnswer}
    onPrepareSource={controller.prepareSource} onCancelSource={controller.cancelSource} onClearSource={controller.clearPreparedSource} onRetrySave={controller.retrySave}
    availability={controller.aiAvailability()}
    onNavigate={controller.navigate} onAction={controller.act}
    onImport={controller.importPackage} onExport={controller.exportPackage}
    onExportCourseware={controller.exportCourseware}
    onGenerate={controller.generate} onAsk={controller.ask} onDemo={controller.useDemo}
  /> : <EmptyReadingWorkspace state={state} controller={controller} />}</FormulaContext.Provider></ImageContext.Provider></DeliveredImageContext.Provider>;
}
