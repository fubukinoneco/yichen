import type { NativeDeckDocument, OfficeExportResult } from "../contracts/index.js";
import type { ExchangeOptions } from "./common.js";
import { runOfficeConversion as convert } from "./worker-client.js";

export function exportPptx(
  document: NativeDeckDocument,
  options: ExchangeOptions = {},
) {
  return convert<OfficeExportResult>(
    {
      action: "export-pptx",
      document,
      ...(options.consent ? { consent: options.consent } : {}),
    },
    options,
  );
}
