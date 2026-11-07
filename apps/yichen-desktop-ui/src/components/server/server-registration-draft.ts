import type {
  ServerRegistrationFieldDefinition,
  ServerRegistrationPolicy,
} from "../../../../../.tmp/yichen-contracts/index.js";

export type ServerRegistrationDraft = Readonly<{
  baseline: ServerRegistrationPolicy | null;
  passwordRequired: boolean;
  fields: Array<ServerRegistrationFieldDefinition>;
}>;

export function registrationFieldsEqual(
  left: ReadonlyArray<ServerRegistrationFieldDefinition>,
  right: ReadonlyArray<ServerRegistrationFieldDefinition>,
): boolean {
  return (
    left.length === right.length &&
    left.every((field, index) => {
      const other = right[index];
      return (
        other !== undefined &&
        field.field_id === other.field_id &&
        field.title === other.title &&
        field.description === other.description &&
        field.required === other.required &&
        field.input_kind === other.input_kind &&
        field.sort_order === other.sort_order
      );
    })
  );
}

export function createRegistrationDraft(
  policy: ServerRegistrationPolicy | null | undefined,
): ServerRegistrationDraft {
  return {
    baseline: policy ?? null,
    passwordRequired: policy?.password_required ?? false,
    fields: (policy?.fields ?? []).map((field) => ({ ...field })),
  };
}

export function registrationDraftChanged(
  draft: ServerRegistrationDraft,
): boolean {
  return (
    draft.passwordRequired !== (draft.baseline?.password_required ?? false) ||
    !registrationFieldsEqual(draft.fields, draft.baseline?.fields ?? [])
  );
}

export function reconcileRegistrationDraft(
  draft: ServerRegistrationDraft,
  policy: ServerRegistrationPolicy | null | undefined,
): ServerRegistrationDraft {
  if (policy == null) return draft;
  if (draft.baseline?.workspace_id !== policy.workspace_id)
    return createRegistrationDraft(policy);
  if (
    !registrationDraftDrifted(draft, policy) ||
    registrationDraftChanged(draft)
  )
    return draft;
  return createRegistrationDraft(policy);
}

export function registrationDraftDrifted(
  draft: ServerRegistrationDraft,
  policy: ServerRegistrationPolicy,
): boolean {
  return (
    draft.baseline?.workspace_id !== policy.workspace_id ||
    draft.baseline.revision !== policy.revision ||
    draft.baseline.password_required !== policy.password_required ||
    !registrationFieldsEqual(draft.baseline.fields, policy.fields)
  );
}

export function synchronizeSavedRegistrationDraft(
  current: ServerRegistrationDraft,
  submitted: ServerRegistrationDraft,
  saved: ServerRegistrationPolicy,
): ServerRegistrationDraft {
  if (
    current.baseline?.workspace_id !== saved.workspace_id ||
    submitted.baseline?.workspace_id !== saved.workspace_id ||
    current.baseline.revision > saved.revision
  )
    return current;
  return {
    baseline: saved,
    passwordRequired:
      current.passwordRequired === submitted.passwordRequired
        ? saved.password_required
        : current.passwordRequired,
    fields: registrationFieldsEqual(current.fields, submitted.fields)
      ? saved.fields.map((field) => ({ ...field }))
      : current.fields,
  };
}
