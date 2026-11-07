import { useInsertionEffect } from "react";
import { installComponentStyleSheet } from "../../components/component-style-loader.js";
import planningCss from "./planning.css?inline";
import planningSidebarCss from "./planning-sidebar.css?inline";

export function usePlanningStyleSheet(): void {
  useInsertionEffect(
    () =>
      installComponentStyleSheet(
        "yichen.planning.v2",
        `${planningCss}\n${planningSidebarCss}`,
      ),
    [],
  );
}
