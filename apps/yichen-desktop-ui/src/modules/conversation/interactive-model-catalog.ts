import { optionDisplayName, ROLE_DEFINITIONS, roleSupportsOption } from "../../components/settings/llm-workbench/shared.js";
import type { InteractiveModelOptions } from "../../platform/interactive-conversation-runtime.js";
import type { ConversationModelCatalog } from "./conversation-model-picker.js";

export function interactiveModelCatalog(options: InteractiveModelOptions): ConversationModelCatalog {
  return {
    defaultModelRef: options.default_model_option_ref,
    models: options.options.filter((option) => roleSupportsOption(option, ROLE_DEFINITIONS[0])).map((option) => ({
      modelRef: option.model_option_ref, displayName: optionDisplayName(option), channelName: "",
      ...(option.capacity ? { capacity: option.capacity } : {}),
    })),
  };
}
