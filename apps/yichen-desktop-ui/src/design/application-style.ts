import { useInsertionEffect } from "react";

import { installComponentStyleSheet } from "../components/component-style-loader.js";
import applicationCss from "../styles.css?inline";
import designTokensCss from "./tokens.css?inline";
import desktopV2Css from "./desktop-v2.css?inline";

const APPLICATION_CSS = `${designTokensCss}\n${applicationCss}\n${desktopV2Css}`;

export function useApplicationStyleSheet(): void {
  useInsertionEffect(
    () => installComponentStyleSheet("yichen.application.v1", APPLICATION_CSS),
    [],
  );
}
