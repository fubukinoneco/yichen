import type { IWorkbookData } from "@univerjs/core";

export const OFFICE_FORMAT = "yichen.office" as const;
export const OFFICE_FORMAT_VERSION = 1 as const;
export const UNIVER_VERSION = "1.2.0" as const;

export type OfficeDocumentKind = "workbook" | "deck";

export type OfficeRasterAsset = Readonly<{
  id: string;
  mime: "image/png" | "image/jpeg" | "image/webp";
  dataBase64: string;
  byteLength: number;
}>;

type NativeDocumentBase<K extends OfficeDocumentKind> = Readonly<{
  format: typeof OFFICE_FORMAT;
  formatVersion: typeof OFFICE_FORMAT_VERSION;
  kind: K;
  id: string;
  title: string;
  assets: readonly OfficeRasterAsset[];
}>;

export type NativeWorkbookDocument = NativeDocumentBase<"workbook"> &
  Readonly<{
    engine: Readonly<{
      id: "univer.sheets";
      version: typeof UNIVER_VERSION;
      snapshotVersion: 1;
    }>;
    model: IWorkbookData;
  }>;

export type DeckElementBase = Readonly<{
  id: string;
  x: number;
  y: number;
  width: number;
  height: number;
  rotation: number;
  opacity: number;
}>;

export type DeckTextElement = DeckElementBase &
  Readonly<{
    type: "text";
    text: string;
    fontFamily: string;
    fontSize: number;
    color: string;
    bold: boolean;
    italic: boolean;
    underline: boolean;
    align: "left" | "center" | "right";
    verticalAlign: "top" | "middle" | "bottom";
  }>;

export type DeckImageElement = DeckElementBase &
  Readonly<{
    type: "image";
    assetId: string;
    fit: "contain" | "cover";
  }>;

export type DeckShapeElement = DeckElementBase &
  Readonly<{
    type: "shape";
    shape: "rectangle" | "ellipse" | "line";
    fill: string;
    stroke: string;
    strokeWidth: number;
  }>;

export type DeckElement = DeckTextElement | DeckImageElement | DeckShapeElement;

export type DeckPage = Readonly<{
  id: string;
  name: string;
  background: string;
  elements: readonly DeckElement[];
  notes: string;
}>;

export type DeckModelV1 = Readonly<{
  width: number;
  height: number;
  pages: readonly DeckPage[];
}>;

export type NativeDeckDocument = NativeDocumentBase<"deck"> &
  Readonly<{
    engine: Readonly<{
      id: "yichen.finite-deck";
      version: "1.0.0";
      snapshotVersion: 1;
    }>;
    model: DeckModelV1;
  }>;

export type OfficeDocumentByKind = {
  workbook: NativeWorkbookDocument;
  deck: NativeDeckDocument;
};

export type NativeOfficeDocument = OfficeDocumentByKind[OfficeDocumentKind];

export const OFFICE_BUDGETS = Object.freeze({
  maxNativeBytes: 32 * 1024 * 1024,
  maxAssets: 128,
  maxAssetBytes: 8 * 1024 * 1024,
  maxTotalAssetBytes: 24 * 1024 * 1024,
  maxAssetPixels: 32_000_000,
  maxTotalAssetPixels: 64_000_000,
  maxAssetDimension: 16_384,
  maxSheets: 32,
  maxRowsPerSheet: 100_000,
  maxColumnsPerSheet: 1_000,
  maxPopulatedCells: 250_000,
  maxPages: 200,
  maxElementsPerPage: 500,
  maxTextCharacters: 1_000_000,
});
