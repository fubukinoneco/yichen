export const OFFICE_TEXT_EDITOR_CAPABILITIES = Object.freeze({
  contractVersion: 1 as const,
  kinds: Object.freeze(["workbook", "deck"] as const),
  localOnly: true as const,
  featureSlices: Object.freeze([
    "text.document.deck",
    "text.document.exchange",
    "text.document.workbook",
  ] as const),
});

export const loadOfficeWorkbook = () => import("./workbook/index.js");
export const loadOfficeDeck = () => import("./slides/index.js");
export const loadOfficeExchange = () => import("./exchange/index.js");
export const loadOfficeWriteBack = () => import("./writeback/index.js");

/** Host-only additions. Restricted components still receive their original facade. */
export type OfficeTextEditorCapabilities = Readonly<{
  officeCapabilities: typeof OFFICE_TEXT_EDITOR_CAPABILITIES;
  loadOfficeWorkbook: typeof loadOfficeWorkbook;
  loadOfficeDeck: typeof loadOfficeDeck;
  loadOfficeExchange: typeof loadOfficeExchange;
  loadOfficeWriteBack: typeof loadOfficeWriteBack;
}>;
