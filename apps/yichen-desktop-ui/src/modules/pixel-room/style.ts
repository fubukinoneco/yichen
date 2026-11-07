import { useInsertionEffect } from "react";

import { installComponentStyleSheet } from "../../components/component-style-loader.js";
import settingsCssText from "./settings.css?inline";

const STYLE_ID = "system.pixel_room.settings.v3";

export function usePixelRoomStyleSheet(): void {
  useInsertionEffect(
    () => installComponentStyleSheet(STYLE_ID, settingsCssText),
    [],
  );
}
