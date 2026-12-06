import { renderToString } from "katex";
import { useMemo } from "react";

export function TextFormula({ source, displayMode = false }: {
  source: string;
  displayMode?: boolean;
}) {
  const markup = useMemo(() => renderToString(source, {
    displayMode,
    output: "mathml",
    trust: false,
    throwOnError: false,
  }), [source, displayMode]);
  return <span dangerouslySetInnerHTML={{ __html: markup }} />;
}
