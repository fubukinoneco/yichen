import type {
  ComponentAuthorRendererMap,
  ComponentAuthorRendererProps,
} from "../../../../apps/yichen-desktop-ui/src/components/component-authoring-api.js";

export const componentRenderers = {
  "renderer.yichen_inspiration_generator_main": async () => {
    const { InspirationGeneratorRenderer } = await import(
      "./inspiration-generator-renderer.js"
    );
    return {
      default: function InspirationGeneratorComponent(
        props: ComponentAuthorRendererProps,
      ) {
        return <InspirationGeneratorRenderer {...props} />;
      },
    };
  },
} satisfies ComponentAuthorRendererMap;
