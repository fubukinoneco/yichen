import { useInsertionEffect } from "react";

import { installComponentStyleSheet } from "../component-style-loader.js";
import profileCssText from "./profile.css?inline";

export function useProfileStyleSheet(): void {
  useInsertionEffect(
    () => installComponentStyleSheet("yichen.profile.v1", profileCssText),
    [],
  );
}
