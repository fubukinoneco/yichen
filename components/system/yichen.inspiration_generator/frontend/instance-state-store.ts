import type {
  ComponentAuthorRuntimePort,
  ComponentProjectionHandoffContext,
  InstanceStatusDraft,
} from "../../../../apps/yichen-desktop-ui/src/components/component-authoring-api.js";
import {
  cancelComponentTimeout,
  scheduleComponentTimeout,
} from "../../../../apps/yichen-desktop-ui/src/components/component-host-api.js";
import type { InspirationGeneratorController } from "./controller.js";
import type { DurableInspirationSession } from "./durable-session.js";
import type { ComponentHostPorts } from "./host-ports.js";
import {
  type ComponentSnapshot,
  cloneTemplate,
  cloneViewState,
  emptyRichDocument,
  inspirationContentFingerprint,
  type InspirationInstanceStatePort,
  type InspirationViewState,
  sharedInspirationDraft,
  type SharedInspirationDraft,
  type TemplateDefinition,
} from "./model.js";
import { BUILT_IN_TEMPLATES } from "./template-model.js";

const STATUS_PUBLISH_DEBOUNCE_MS = 300;
const MAX_AUTOMATIC_PUBLISH_RETRIES = 3;
function defaultViewState(template: TemplateDefinition): InspirationViewState {
  const defaults = BUILT_IN_TEMPLATES.map(cloneTemplate);
  if (!defaults.some((item) => item.template_id === template.template_id)) {
    defaults.push(cloneTemplate(template));
  }
  return {
    draft: cloneTemplate(template),
    extra_prompt: emptyRichDocument(),
    rounds_input: 5,
    stage: "setup",
    template_library: defaults,
    selected_template_id: template.template_id,
  };
}

function normalizedInstanceTitle(value: string): string {
  const normalized = Array.from(value, (character) => {
    const codePoint = character.codePointAt(0) ?? 0;
    return codePoint <= 0x1f || codePoint === 0x7f ? " " : character;
  })
    .join("")
    .trim()
    .slice(0, 120);
  return normalized || "灵感生成组件";
}

function statusDraft(
  instanceId: string,
  view: InspirationViewState,
  snapshot: ComponentSnapshot,
  dirty: boolean,
): InstanceStatusDraft {
  const session = snapshot.session;
  const acceptedRounds =
    session?.rounds.filter((round) => round.status === "accepted").length ?? 0;
  const validRows =
    session?.rounds.reduce(
      (total, round) =>
        total + round.rows.filter((row) => row.status === "valid").length,
      0,
    ) ?? 0;
  const rejectedRows =
    session?.rounds.reduce(
      (total, round) =>
        total +
        round.rejected_rows.length +
        round.rows.reduce(
          (count, row) => count + (row.rejected_history?.length ?? 0),
          0,
        ),
      0,
    ) ?? 0;
  const phase = session?.phase ?? "setup";
  const activeRoundId =
    session?.rounds.find((round) => round.status === "running")?.round_id ??
    "none";
  const title = normalizedInstanceTitle(view.draft.name);
  const targetRounds = session?.target_rounds ?? view.rounds_input;
  const delivery = snapshot.delivery_timing;
  const safe = (key: string, value: string | number | boolean) => ({
    key: `yichen.inspiration_generator.${key}`,
    value:
      typeof value === "string"
        ? { type: "string" as const, value }
        : typeof value === "boolean"
          ? { type: "boolean" as const, value }
          : { type: "integer" as const, value },
  });
  return {
    title,
    summary: `${acceptedRounds}/${targetRounds} 轮，${validRows} 条有效结果`,
    dirty,
    current_object_ref: {
      object_type: "inspiration.session",
      object_id: instanceId,
      committed_revision: null,
    },
    selection_ref: null,
    safe_fields: [
      safe("accepted_rounds", acceptedRounds),
      safe("active_round_id", activeRoundId),
      safe("active_surface_id", "yichen.inspiration_generator.surface.main"),
      safe("delivery_ack_committed", delivery?.ack_committed ?? false),
      safe("delivery_ack_completed_at", delivery?.ack_completed_at ?? "none"),
      safe("delivery_ack_retry_count", delivery?.ack_retry_count ?? 0),
      safe("delivery_ack_started_at", delivery?.ack_started_at ?? "none"),
      safe("delivery_execution_ref", delivery?.execution_ref ?? "none"),
      safe("delivery_poll_count", delivery?.poll_count ?? 0),
      safe("delivery_pull_completed_at", delivery?.pull_completed_at ?? "none"),
      safe("delivery_pull_retry_count", delivery?.pull_retry_count ?? 0),
      safe("delivery_pull_started_at", delivery?.pull_started_at ?? "none"),
      safe(
        "delivery_result_state_committed",
        delivery?.result_state_committed_at != null,
      ),
      safe(
        "delivery_result_state_committed_at",
        delivery?.result_state_committed_at ?? "none",
      ),
      safe(
        "delivery_result_state_emitted",
        delivery?.result_state_emitted_at != null,
      ),
      safe(
        "delivery_result_state_emitted_at",
        delivery?.result_state_emitted_at ?? "none",
      ),
      safe(
        "delivery_terminal_first_observed_at",
        delivery?.terminal_first_observed_at ?? "none",
      ),
      safe(
        "delivery_validation_outcome",
        delivery?.validation_outcome ?? "not_started",
      ),
      safe("has_unsaved_changes", dirty),
      safe("phase", phase),
      safe("rejected_rows", rejectedRows),
      safe("stop_requested", session?.stop_requested ?? false),
      safe("target_rounds", targetRounds),
      safe("valid_rows", validRows),
    ],
    available_commands: [],
  };
}

export class InspirationInstanceStateStore
  implements InspirationInstanceStatePort
{
  readonly subscribeBusinessDraft?: true;
  private viewState: InspirationViewState;
  private controllerSnapshot: ComponentSnapshot;
  private controller: InspirationGeneratorController | null = null;
  private runtimeRevision = 0;
  private committedDraftRevision = 0;
  private localContentRevision = 0;
  private exportedContentRevision = 0;
  private projectionRevision = 0;
  private lastPublishedProjectionRevision = -1;
  private semanticViewFingerprint: string;
  private controllerFingerprint: string;
  private publishTimer: ReturnType<typeof scheduleComponentTimeout> | null =
    null;
  private publishQueue: Promise<void> = Promise.resolve();
  private lastNonRetryableFailureRevision: number | null = null;
  private initialized = false;
  private disposed = false;
  private publishFailureCount = 0;
  private publishFailureNotified = false;
  private readonly unregisterHandoff: () => void;
  private readonly draftListeners = new Set<(state: InspirationViewState, revision: number) => void>();
  private readonly lastDraftByWriter = new Map<symbol, { base: number; revision: number }>();
  private readonly draftWrites = new Map<symbol, Promise<void>>();
  private draftReadRequired = false;

  constructor(
    private readonly runtime: ComponentAuthorRuntimePort,
    private readonly host: ComponentHostPorts,
    initialTemplate: TemplateDefinition,
    private readonly durable?: DurableInspirationSession,
    private readonly runOperation?: NonNullable<InspirationInstanceStatePort["runOwned"]>,
    readonly refreshOriginal?: InspirationInstanceStatePort["refreshOriginal"],
  ) {
    if (durable) this.subscribeBusinessDraft = true;
    this.viewState = defaultViewState(initialTemplate);
    this.controllerSnapshot = {
      template: cloneTemplate(initialTemplate),
      extra_prompt: emptyRichDocument(),
      rounds_input: 5,
      session: null,
      active_execution_ref: null,
      delivery_timing: null,
      reattach_required_asset_ids: [],
    };
    this.semanticViewFingerprint = inspirationContentFingerprint(sharedInspirationDraft(this.viewState));
    this.controllerFingerprint = JSON.stringify(this.controllerSnapshot);
    this.unregisterHandoff = runtime.registerProjectionHandoff((context) =>
      this.handleProjectionHandoff(context),
    );
  }

  attachController(controller: InspirationGeneratorController): void {
    this.controller = controller;
    this.controllerSnapshot = controller.getSnapshot();
    this.controllerFingerprint = JSON.stringify(this.controllerSnapshot);
  }

  async initialize(): Promise<void> {
    if (!this.controller)
      throw new Error("inspiration_instance_controller_missing");
    if (this.initialized) return;
    if (this.durable) {
      const state = await this.durable.initialize();
      this.committedDraftRevision = state.draft_revision;
      if (state.draft) this.viewState = { ...state.draft, stage: "setup" };
      if (state.result) this.controller.restore(state.result);
      this.durable.projectUnconfirmed(this.controller, state);
    } else {
      this.controller.reset();
    }
    this.controllerSnapshot = this.controller.getSnapshot();
    const status = await this.runtime.getStatus();
    this.runtimeRevision = status.instance.revision;
    this.semanticViewFingerprint = inspirationContentFingerprint(sharedInspirationDraft(this.viewState));
    this.controllerFingerprint = JSON.stringify(this.controllerSnapshot);
    this.initialized = true;
    this.schedulePublish(0);
  }

  getViewState(): InspirationViewState {
    return cloneViewState(this.viewState);
  }

  getDraftRevision(): number {
    return this.durable ? this.committedDraftRevision : this.localContentRevision;
  }

  subscribeDraft(listener: (state: InspirationViewState, revision: number) => void): () => void {
    this.draftListeners.add(listener);
    return () => { this.draftListeners.delete(listener); };
  }

  runOwned(operation: () => Promise<void>, projectionAdmission?: () => Promise<string>): Promise<void> {
    return this.runOperation ? this.runOperation(operation, projectionAdmission) : operation();
  }

  updateViewState(state: InspirationViewState, expectedDraftRevision?: number, writer?: symbol, proof?: string): void | Promise<number> {
    if (this.durable) {
      const durable = this.durable;
      const draft = sharedInspirationDraft(cloneViewState(state));
      const previous = this.getDraftRevision();
      const fingerprint = inspirationContentFingerprint(draft);
      if (this.draftReadRequired) {
        return this.refreshDraft().then(() =>
          this.updateViewState(state, expectedDraftRevision ?? previous, writer, proof) as Promise<number>);
      }
      if (fingerprint === this.semanticViewFingerprint) return Promise.resolve(previous);
      const chain = writer === undefined ? undefined : this.lastDraftByWriter.get(writer);
      const expected = expectedDraftRevision ?? previous;
      const base = chain?.base === expected && chain.revision === previous ? chain.revision : expected;
      return durable.saveDraft(base, draft, proof).then((state) => {
        if (!state.draft || state.draft_revision !== base + 1 ||
            inspirationContentFingerprint(state.draft) !== fingerprint) {
          throw new Error("inspiration.draft_receipt_mismatch");
        }
        if (writer !== undefined) this.lastDraftByWriter.set(writer, { base: expected, revision: state.draft_revision });
        this.acceptDraft(state.draft, state.draft_revision);
        return state.draft_revision;
      }).catch(async (error: unknown) => {
        this.draftReadRequired = true;
        await this.refreshDraft();
        if (this.committedDraftRevision === base + 1 && this.semanticViewFingerprint === fingerprint) {
          return this.committedDraftRevision;
        }
        throw error;
      });
    }
    this.setViewState(state);
  }

  async refreshDraft(): Promise<void> {
    if (!this.durable) return;
    const current = await this.durable.refresh();
    if (current.draft) this.acceptDraft(current.draft, current.draft_revision);
    this.draftReadRequired = false;
  }

  // A view queues its edit before awaiting projection admission. Only a successful
  // successor or an explicit discard may clear a refused write during handoff.
  trackDraftWrite(writer: symbol, pending: Promise<void>): void {
    this.draftWrites.set(writer, pending);
    void pending.then(() => {
      if (this.draftWrites.get(writer) === pending) this.draftWrites.delete(writer);
    }, () => undefined);
  }

  releaseDraftWriter(writer: symbol): void {
    const pending = this.draftWrites.get(writer);
    const retire = () => {
      if (this.draftWrites.has(writer) && this.draftWrites.get(writer) !== pending) return;
      this.draftWrites.delete(writer);
      this.lastDraftByWriter.delete(writer);
    };
    if (pending) void pending.then(retire, retire);
    else retire();
  }

  private async drainDrafts(): Promise<void> {
    while (this.draftWrites.size > 0) {
      await Promise.all(Array.from(this.draftWrites, async ([writer, pending]) => {
        try {
          await pending;
        } catch (error) {
          if (this.draftWrites.get(writer) === pending) throw error;
        }
      }));
    }
  }

  private acceptDraft(draft: SharedInspirationDraft, revision: number): void {
    if (revision <= this.committedDraftRevision) return;
    this.committedDraftRevision = revision;
    this.setViewState({ ...draft, stage: this.viewState.stage });
    for (const listener of this.draftListeners) listener(this.getViewState(), revision);
  }

  private setViewState(state: InspirationViewState): void {
    const next = cloneViewState(state);
    const semanticFingerprint = inspirationContentFingerprint(sharedInspirationDraft(next));
    const semanticChanged = semanticFingerprint !== this.semanticViewFingerprint;
    if (!semanticChanged && next.stage === this.viewState.stage) return;
    if (semanticChanged) {
      this.localContentRevision += 1;
      this.semanticViewFingerprint = semanticFingerprint;
    }
    this.viewState = next;
    this.projectionRevision += 1;
    this.schedulePublish();
  }

  updateControllerSnapshot(snapshot: ComponentSnapshot): void {
    const fingerprint = JSON.stringify(snapshot);
    if (fingerprint === this.controllerFingerprint) return;
    this.controllerSnapshot = snapshot;
    this.controllerFingerprint = fingerprint;
    if (this.initialized) this.localContentRevision += 1;
    this.projectionRevision += 1;
    this.schedulePublish();
  }

  getContentRevision(): number {
    return this.localContentRevision;
  }

  markExported(expectedContentRevision: number): void {
    if (expectedContentRevision !== this.localContentRevision) return;
    this.exportedContentRevision = expectedContentRevision;
    this.projectionRevision += 1;
    this.schedulePublish(0);
  }

  async flush(): Promise<void> {
    if (!this.initialized || this.disposed) return;
    await this.drainDrafts();
    if (this.publishTimer !== null) {
      cancelComponentTimeout(this.publishTimer);
      this.publishTimer = null;
    }
    if (this.lastNonRetryableFailureRevision === this.projectionRevision)
      return;
    for (
      let pass = 0;
      pass < 3 &&
      this.lastPublishedProjectionRevision !== this.projectionRevision;
      pass += 1
    ) {
      const attemptedProjectionRevision = this.projectionRevision;
      this.enqueuePublish();
      await this.publishQueue;
      await this.drainDrafts();
      if (
        attemptedProjectionRevision === this.projectionRevision &&
        this.lastPublishedProjectionRevision !== attemptedProjectionRevision &&
        this.lastNonRetryableFailureRevision === attemptedProjectionRevision
      ) {
        break;
      }
    }
  }

  async dispose(): Promise<void> {
    if (this.disposed) return;
    this.controller?.detach();
    if (this.publishTimer !== null) {
      cancelComponentTimeout(this.publishTimer);
      this.publishTimer = null;
    }
    await this.flush().catch(() => undefined);
    if (this.publishTimer !== null) {
      cancelComponentTimeout(this.publishTimer);
      this.publishTimer = null;
    }
    this.unregisterHandoff();
    this.disposed = true;
  }

  private async handleProjectionHandoff(
    context: ComponentProjectionHandoffContext,
  ): Promise<void> {
    await this.drainDrafts();
    if (context.reason === "instance_destroy") {
      this.controller?.detach();
    }
    await this.flush();
  }

  private schedulePublish(delayMs = STATUS_PUBLISH_DEBOUNCE_MS): void {
    if (!this.initialized || this.disposed) return;
    if (this.publishTimer !== null) cancelComponentTimeout(this.publishTimer);
    this.publishTimer = scheduleComponentTimeout(() => {
      this.publishTimer = null;
      if (
        this.lastPublishedProjectionRevision !== this.projectionRevision &&
        this.lastNonRetryableFailureRevision !== this.projectionRevision
      )
        this.enqueuePublish();
    }, delayMs);
  }

  private enqueuePublish(): void {
    this.publishQueue = this.publishQueue
      .catch(() => undefined)
      .then(async () => {
        const attemptedProjectionRevision = this.projectionRevision;
        try {
          await this.publishLatest();
          this.publishFailureCount = 0;
          this.publishFailureNotified = false;
          this.lastNonRetryableFailureRevision = null;
        } catch (error) {
          this.publishFailureCount += 1;
          await this.runtime
            .reportDiagnostic(
              "yichen.inspiration_generator.status_publish_failed",
            )
            .catch(() => undefined);
          if (
            isPublishRevisionConflict(error) &&
            this.publishFailureCount <= MAX_AUTOMATIC_PUBLISH_RETRIES &&
            !this.disposed
          ) {
            this.schedulePublish(
              Math.min(2_000, 250 * 2 ** (this.publishFailureCount - 1)),
            );
          } else {
            if (!isPublishRevisionConflict(error)) {
              this.lastNonRetryableFailureRevision =
                attemptedProjectionRevision;
            }
            if (!this.publishFailureNotified) {
              this.publishFailureNotified = true;
              this.host.notify(
                "实例状态暂未同步，组件会在下次状态变化时继续尝试。",
                "warning",
              );
            }
          }
        }
      });
  }

  private async publishLatest(): Promise<void> {
    if (!this.controller || this.disposed) return;
    const projectionRevision = this.projectionRevision;
    const controllerSnapshot = this.controller.getSnapshot();
    await this.publishStatus(controllerSnapshot);
    this.lastPublishedProjectionRevision = projectionRevision;
    if (projectionRevision !== this.projectionRevision) this.schedulePublish(0);
  }

  private async publishStatus(snapshot: ComponentSnapshot): Promise<void> {
    const draft = statusDraft(
      this.runtime.instanceId,
      this.viewState,
      snapshot,
      this.localContentRevision !== this.exportedContentRevision,
    );
    try {
      const entry = await this.runtime.publishStatus(
        this.runtimeRevision,
        draft,
      );
      this.runtimeRevision = entry.instance.revision;
    } catch (error) {
      if (!isStatusRevisionConflict(error)) throw error;
      const current = await this.runtime.getStatus();
      this.runtimeRevision = current.instance.revision;
      try {
        const entry = await this.runtime.publishStatus(
          this.runtimeRevision,
          draft,
        );
        this.runtimeRevision = entry.instance.revision;
      } catch (retryError) {
        if (isStatusRevisionConflict(retryError)) {
          const latest = await this.runtime.getStatus();
          this.runtimeRevision = latest.instance.revision;
        }
        throw retryError;
      }
    }
  }
}

function isStatusRevisionConflict(error: unknown): boolean {
  return readErrorCode(error) === "component.instance_status_revision_conflict";
}

function isPublishRevisionConflict(error: unknown): boolean {
  return isStatusRevisionConflict(error);
}

function readErrorCode(error: unknown): string | null {
  if (typeof error === "string") return error;
  if (error instanceof Error) {
    if ("code" in error && typeof error.code === "string") {
      return error.code;
    }
    return error.message;
  }
  if (error === null || typeof error !== "object") return null;
  if ("code" in error && typeof error.code === "string") {
    return error.code;
  }
  return null;
}
