import { requireStandardPlainTextEditorTool } from "../../../tools/standard-tools/text-editor-plain.js";
import type { TextPort } from "../contracts.js";

// This is the existing public text.plain tool, not a replacement editor or persistence layer.
export const standardTextDraftPort: TextPort = {
  create(instanceId) {
    const buffer = requireStandardPlainTextEditorTool().createBuffer({
      editorId: `multimedia-${instanceId}`,
      initialText: "",
      maxContentBytes: 262_144,
    });
    return {
      getText: () => buffer.getSnapshot().content.text ?? "",
      replaceText: text => buffer.replaceText(text).content.text ?? "",
    };
  },
};
