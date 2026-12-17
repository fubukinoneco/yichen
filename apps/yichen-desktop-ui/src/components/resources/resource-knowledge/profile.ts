import { isRecord } from "../../../platform/resource-index-workspace-runtime.js";
import {
  decodeFields,
  fromDraftField,
  type IndexField,
  integer,
  invalid,
  numberText,
  numberValue,
  type ProfilePort,
  profileLimits,
  toDraftField,
  useProfile,
  validProfileText,
} from "../index-workspace/profile-data.js";

type KnowledgeProfile<N = string, K = N> = Readonly<{
  read_window_bytes: K;
  related_limit: K;
  fields: readonly IndexField<N>[];
  learn_prompt: string;
  internalize_prompt: string;
}>;

function decodeKnowledge(
  value: unknown,
): KnowledgeProfile<number | null, number> {
  if (!isRecord(value)) throw invalid();
  const { read_window_bytes, related_limit, learn_prompt, internalize_prompt } =
    value;
  if (
    !integer(read_window_bytes, profileLimits.readMin, profileLimits.readMax) ||
    !integer(related_limit, 0, profileLimits.relatedMax) ||
    !validProfileText(learn_prompt, profileLimits.knowledgePrompt) ||
    !validProfileText(internalize_prompt, profileLimits.knowledgePrompt)
  )
    throw invalid();
  return {
    read_window_bytes,
    related_limit,
    learn_prompt,
    internalize_prompt,
    fields: decodeFields(value.fields, profileLimits.knowledgeFields),
  };
}

export function useKnowledgeProfile(active: boolean) {
  return useProfile<KnowledgeProfile<number | null, number>, KnowledgeProfile>(
    profilePort,
    active,
  );
}

const profilePort: ProfilePort<
  KnowledgeProfile<number | null, number>,
  KnowledgeProfile
> = {
  load: "knowledge_settings_load",
  save: "knowledge_settings_save",
  decode: decodeKnowledge,
  toDraft: (settings) => ({
    ...settings,
    read_window_bytes: numberText(settings.read_window_bytes),
    related_limit: numberText(settings.related_limit),
    fields: settings.fields.map(toDraftField),
  }),
  fromDraft: (draft) =>
    decodeKnowledge({
      ...draft,
      read_window_bytes: numberValue(
        draft.read_window_bytes,
        profileLimits.readMin,
        profileLimits.readMax,
      ),
      related_limit: numberValue(
        draft.related_limit,
        0,
        profileLimits.relatedMax,
      ),
      fields: draft.fields.map(fromDraftField),
    }),
};
