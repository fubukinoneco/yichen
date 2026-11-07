import { useInsertionEffect } from "react";

import { installComponentStyleSheet } from "../components/component-style-loader.js";
import applicationCss from "../styles.css?inline";
import designTokensCss from "./tokens.css?inline";

const APPLICATION_CSS = `${designTokensCss}\n${applicationCss}`;

export function useApplicationStyleSheet(): void {
  useInsertionEffect(
    () => installComponentStyleSheet("yichen.application.v1", APPLICATION_CSS),
    [],
  );
}
