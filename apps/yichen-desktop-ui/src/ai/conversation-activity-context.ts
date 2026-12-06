import type { ActivityContextEnvelope } from "../../../../.tmp/yichen-contracts/index.js";

const CURRENT_PAGE_INFO_FIELD = "yichen.page_info.enabled";
const NEUTRAL_CONVERSATION_SURFACE = {
  kind: "desktop" as const,
  surface_id: "desktop:beichen-conversation",
  title: "易辰中枢",
};

/**
 * A disabled page switch retains the authenticated workspace and capability
 * catalogue, but removes page-specific projection data and object grants.
 */
export function prepareAiConversationActivityContext(
  envelope: ActivityContextEnvelope,
  includeCurrentPageInfo: boolean,
): ActivityContextEnvelope {
  const fields = envelope.projection.fields.filter(
    (field) => field.key !== CURRENT_PAGE_INFO_FIELD,
  );
  const scopedFields = includeCurrentPageInfo
    ? fields
    : fields.filter((field) => field.key === "runtime.mode");

  return {
    ...envelope,
    projection: {
      ...envelope.projection,
      surface: includeCurrentPageInfo
        ? envelope.projection.surface
        : NEUTRAL_CONVERSATION_SURFACE,
      component: includeCurrentPageInfo ? envelope.projection.component : null,
      selection: includeCurrentPageInfo ? envelope.projection.selection : null,
      // This is a capability catalogue, not a page-content grant.
      available_capabilities: envelope.projection.available_capabilities,
      fields: [
        ...scopedFields,
        {
          key: CURRENT_PAGE_INFO_FIELD,
          value: { type: "boolean", value: includeCurrentPageInfo },
          source: "system",
          committed_revision: null,
        },
      ],
    },
    authorized_objects: includeCurrentPageInfo
      ? envelope.authorized_objects
      : [],
  };
}
