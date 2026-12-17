import { optionDisplayName, ROLE_DEFINITIONS, roleSupportsOption } from "../../components/settings/llm-workbench/shared.js";
import { isOfficialCliModelRef, type InteractiveModelOptions } from "../../platform/interactive-conversation-runtime.js";
import type { ConversationModelCatalog } from "./conversation-model-picker.js";

export function interactiveModelCatalog(options: InteractiveModelOptions): ConversationModelCatalog {
  return {
    defaultModelRef: options.default_model_option_ref,
    models: options.options.filter((option) => roleSupportsOption(option, ROLE_DEFINITIONS[0])).map((option) => {
      const officialCli = isOfficialCliModelRef(option.model_option_ref) && option.capabilities.includes("official_cli_harness");
      return { modelRef: option.model_option_ref, displayName: optionDisplayName(option), channelName: officialCli ? "官方 CLI" : "",
        ...(officialCli ? { officialCli: true as const } : {}), ...(option.capacity ? { capacity: option.capacity } : {}) };
    }),
  };
}
