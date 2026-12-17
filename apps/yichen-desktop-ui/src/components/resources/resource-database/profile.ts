import { isRecord } from "../../../platform/resource-index-workspace-runtime.js";
import {
  decodeFields,
  fromDraftField,
  type IndexField,
  integer,
  invalid,
  labelText,
  numberText,
  numberValue,
  type ProfilePort,
  profileLimits,
  toDraftField,
  useProfile,
  validProfileText,
} from "../index-workspace/profile-data.js";

export type SliceCategory<N = string> = Readonly<{
  id: string;
  label: string;
  description: string;
  reading: string;
  requirements: string;
  max_slice_chars: N;
  fields: readonly IndexField<N>[];
}>;

type DatabaseProfile<N = string> = Readonly<{
  max_slice_chars: N;
  methods: readonly SliceCategory<N>[];
}>;
const width = (value: unknown): value is number | null =>
  value === null || integer(value, 1, Number.MAX_SAFE_INTEGER);
const widthValue = (value: string) =>
  numberValue(value, 1, Number.MAX_SAFE_INTEGER, true);
const idPattern = /^[a-z][a-z0-9_]{0,63}$/;

function decodeDatabase(value: unknown): DatabaseProfile<number | null> {
  if (
    !isRecord(value) ||
    !width(value.max_slice_chars) ||
    !Array.isArray(value.methods)
  )
    throw invalid();
  const seen = new Set<string>();
  const methods = value.methods.map((method: unknown) => {
    if (!isRecord(method)) throw invalid();
    const { id, label, description, reading, requirements, max_slice_chars } =
      method;
    if (
      typeof id !== "string" ||
      !idPattern.test(id) ||
      seen.has(id) ||
      !validProfileText(label, profileLimits.name, true) ||
      !validProfileText(description, profileLimits.description) ||
      !validProfileText(reading, profileLimits.guidance) ||
      !validProfileText(requirements, profileLimits.guidance) ||
      !width(max_slice_chars)
    )
      throw invalid();
    seen.add(id);
    return {
      id,
      label: labelText(label),
      description,
      reading,
      requirements,
      max_slice_chars,
      fields: decodeFields(method.fields, profileLimits.databaseFields),
    };
  });
  return { max_slice_chars: value.max_slice_chars, methods };
}

const databasePort: ProfilePort<
  DatabaseProfile<number | null>,
  DatabaseProfile
> = {
  load: "database_settings_load",
  save: "database_settings_save",
  decode: decodeDatabase,
  toDraft: ({ max_slice_chars, methods }) => ({
    max_slice_chars: numberText(max_slice_chars),
    methods: methods.map((method) => ({
      ...method,
      max_slice_chars: numberText(method.max_slice_chars),
      fields: method.fields.map(toDraftField),
    })),
  }),
  fromDraft: ({ max_slice_chars, methods }) =>
    decodeDatabase({
      max_slice_chars: widthValue(max_slice_chars),
      methods: methods.map((method) => ({
        ...method,
        max_slice_chars: widthValue(method.max_slice_chars),
        fields: method.fields.map(fromDraftField),
      })),
    }),
};

export function useDatabaseProfile(active: boolean) {
  return useProfile(databasePort, active);
}
