import {
  clone,
  emptyFlow,
  uid,
  type FlowData,
  type PageUnit,
} from "./contracts.js";
import { walkElements } from "./objects.js";
import { inkOf } from "./ink-object.js";

export const blankPageUnit = (): PageUnit => ({
  version: 1,
  name: "空白页",
  pages: [emptyFlow()],
});

// A stamp has its own object and control identities. The frozen master is never edited.
export function stampPageUnit(unit: PageUnit): FlowData[] {
  const pages = clone(unit.pages);
  const identities = new Map<string, string>();
  const remap = (id: string) => {
    if (!identities.has(id)) identities.set(id, uid("stamp"));
    return identities.get(id)!;
  };
  for (const page of pages)
    for (const list of [page.main]) {
      walkElements(
        list,
        (element) => {
          for (const key of [
            "id",
            "tableId",
            "trId",
            "tdId",
            "hyperlinkId",
            "titleId",
            "listId",
            "controlId",
            "dateId",
            "areaId",
            "labelId",
          ]) {
            if (typeof element[key] === "string")
              element[key] = remap(element[key] as string);
          }
          // Notes are not copied into a reusable page unit.
          delete element.groupIds;
          const control = element.control as { groupId?: string } | undefined;
          if (control?.groupId) control.groupId = remap(control.groupId);
          if (Array.isArray(element.trList))
            for (const row of element.trList as {
              id?: string;
              tdList: { id?: string }[];
            }[]) {
              if (row.id) row.id = remap(row.id);
              for (const cell of row.tdList)
                if (cell.id) cell.id = remap(cell.id);
            }
          const ext = element.extension as
            | { kind?: string; version?: number; objectId?: string }
            | undefined;
          if (
            ext?.version === 1 &&
            ["yichen.semantic", "yichen.symbol"].includes(ext.kind || "") &&
            ext.objectId
          )
            ext.objectId = remap(ext.objectId);
          const ink = inkOf(element);
          if (ink) {
            ink.objectId = remap(ink.objectId);
            for (const stroke of ink.strokes) stroke.id = remap(stroke.id);
            for (const slot of ink.slots) slot.id = remap(slot.id);
          }
        },
        { includeSemanticChildren: true },
      );
    }
  return pages;
}

export function assertPageUnitBoundaries(pages: FlowData[]): void {
  const shared = JSON.stringify([pages[0]?.header, pages[0]?.footer]);
  for (const page of pages) {
    if (JSON.stringify([page.header, page.footer]) !== shared)
      throw new Error("Page unit pages must share the same header and footer.");
    for (const zone of [page.header, page.main, page.footer])
      walkElements(zone, (element) => {
        if (element.type === "pageBreak")
          throw new Error(
            "A single physical page in a page unit cannot contain an internal page break.",
          );
      });
  }
}

export function combinePageUnit(pages: FlowData[]): FlowData {
  if (!pages.length) return emptyFlow();
  assertPageUnitBoundaries(pages);
  return {
    header: clone(pages[0]!.header),
    footer: clone(pages[0]!.footer),
    main: pages.flatMap((page, index) => {
      const body = clone(page.main).filter(
        (element) =>
          element.value !== "" ||
          (element.type !== undefined && element.type !== "text") ||
          Object.keys(element).some((key) => key !== "value" && key !== "type"),
      );
      return [
        ...(index ? [{ type: "pageBreak", value: "\n", rowMargin: 0 }] : []),
        ...(body.length ? body : [{ value: "\n" }]),
      ];
    }),
  };
}
