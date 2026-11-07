import type {
  RevisionedWriteConflict,
  RevisionedWritePrecondition,
} from "../../../../.tmp/yichen-contracts/index.js";

export type RevisionedWriteOrigin = "page" | "ai";

export type ActiveEditSnapshot = Readonly<{
  targetType: string;
  targetId: string;
  baseRevision: number;
  hasUnsavedChanges: boolean;
}>;

export type RevisionedWriteDecision =
  | Readonly<{
      status: "allowed";
      precondition: RevisionedWritePrecondition;
    }>
  | Readonly<{
      status: "conflict";
      conflict: RevisionedWriteConflict;
    }>;

export function evaluateRevisionedWrite({
  origin,
  precondition,
  activeEdit,
  knownCurrentRevision,
}: Readonly<{
  origin: RevisionedWriteOrigin;
  precondition: RevisionedWritePrecondition;
  activeEdit: ActiveEditSnapshot | null;
  knownCurrentRevision: number;
}>): RevisionedWriteDecision {
  if (
    origin === "ai" &&
    activeEdit?.hasUnsavedChanges &&
    sameTarget(precondition, activeEdit)
  ) {
    return {
      status: "conflict",
      conflict: {
        kind: "unsaved_changes",
        precondition,
        current_revision: knownCurrentRevision,
        resolutions: ["save", "discard", "refresh", "cancel"],
      },
    };
  }

  if (
    activeEdit?.hasUnsavedChanges &&
    sameTarget(precondition, activeEdit) &&
    activeEdit.baseRevision !== knownCurrentRevision
  ) {
    return revisionChanged(precondition, knownCurrentRevision);
  }

  if (precondition.expected_revision !== knownCurrentRevision) {
    return revisionChanged(precondition, knownCurrentRevision);
  }

  return { status: "allowed", precondition };
}

function revisionChanged(
  precondition: RevisionedWritePrecondition,
  currentRevision: number,
): RevisionedWriteDecision {
  return {
    status: "conflict",
    conflict: {
      kind: "revision_changed",
      precondition,
      current_revision: currentRevision,
      resolutions: ["refresh", "cancel"],
    },
  };
}

export async function executeRevisionedWrite<T>({
  origin,
  precondition,
  activeEdit,
  knownCurrentRevision,
  execute,
}: Readonly<{
  origin: RevisionedWriteOrigin;
  precondition: RevisionedWritePrecondition;
  activeEdit: ActiveEditSnapshot | null;
  knownCurrentRevision: number;
  execute: (precondition: RevisionedWritePrecondition) => Promise<T>;
}>): Promise<
  | Readonly<{ status: "succeeded"; value: T }>
  | Readonly<{ status: "conflict"; conflict: RevisionedWriteConflict }>
> {
  const decision = evaluateRevisionedWrite({
    origin,
    precondition,
    activeEdit,
    knownCurrentRevision,
  });
  if (decision.status === "conflict") {
    return decision;
  }
  return {
    status: "succeeded",
    value: await execute(decision.precondition),
  };
}

function sameTarget(
  precondition: RevisionedWritePrecondition,
  edit: ActiveEditSnapshot,
): boolean {
  return (
    precondition.target_type === edit.targetType &&
    precondition.target_id === edit.targetId
  );
}
