import type {
  ComponentAuthorRendererMap,
  ComponentAuthorRendererProps,
} from "../../../../apps/yichen-desktop-ui/src/components/component-authoring-api.js";

export const componentRenderers = {
  "renderer.yichen_research_reader_main": async () => {
    const { ResearchReaderRenderer } = await import("./renderer.js");
    return {
      default: function ResearchReaderComponent(props: ComponentAuthorRendererProps) {
        return <ResearchReaderRenderer {...props} />;
      },
    };
  },
} satisfies ComponentAuthorRendererMap;
