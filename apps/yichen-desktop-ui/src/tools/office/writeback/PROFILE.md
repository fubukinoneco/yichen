# XLSX Scalar Source-Write Profile v1

This module proves a candidate byte sequence. It owns no file handle, source session,
write permission, database, operation id, or CAS writer. `supported` inspection is not
a source-write permission and is insufficient to make a source editable.

## API

```ts
const source = await inspectXlsxWriteBackSource({ sourceBytes, signal });
// Establish a real no-edit proof with the imported editor's flushed snapshot first.
const prepared = await prepareXlsxWriteBack({
  sourceBytes,
  expectedSourceFingerprint: { sha256, byteLength },
  document: flushed.document,
  generation: flushed.generation,
  signal,
});
```

The fixed profile is `yichen.xlsx.scalar-cell-writeback.v1`, validator `1.0.0`,
workbook engine `univer.sheets@1.2.0/snapshot-1`, cell serializer `exceljs@4.4.0`.
Every save reruns preparation against the actual source bytes, accepted baseline
fingerprint, and current flushed snapshot. A prior JavaScript proof object is never
an input that bypasses validation. Concurrent mutation of source bytes or the model
invalidates the candidate. `generation` is captured and returned unchanged.

Browser entry points require a same-origin module Worker. The default URL is
`assets/office-writeback-worker.js` relative to `document.baseURI`; a host may supply
`workerUrl`. There is no DOM-thread ZIP fallback, blob Worker, global ZIP setting,
external fetch, or remote converter. Abort terminates the dedicated Worker; the
30-second deadline does likewise. Core functions are for Node/Worker only.

## Admitted Source And Edits

- Existing scalar cells: string, finite number, boolean, or blank. Only their values
  may change; styled blank cells that already existed may be populated. Literal
  formula-looking text remains a typed string. All actual formulas are refused.
- Up to 8 sheets, 10,000 rows, 256 columns, 50,000 cells, 32,767 characters per text;
  input 8 MiB, ZIP entries 32, each XML part 4 MiB, total expanded parts 32 MiB.
- Explicit simple fonts and sizes, bold/italic/single underline, opaque RGB,
  default empty/solid fills, empty borders, Normal inheritance, and the enumerated
  number formats in `source.ts`. Styles cannot be edited in this profile.
- The exact pinned default theme is recognized. Default black theme font references
  require that theme; arbitrary themes and unsupported style inheritance are refused.
- Existing sheet order/names, ordinary hidden sheets, row/column sizes and visibility,
  merges, frozen panes, bare auto-filter range, recognized print metadata, and source
  document properties are known and immutable. All-hidden/veryHidden workbooks and
  hidden workbook windows are refused.
- The only recognized style extensions are the exact empty default slicer/timeline
  style declarations. They do not authorize slicers, timelines, or other extensions.

The source OPC part/content-type/relationship allowlists and XML element/attribute
allowlists run before admission. Unknown parts or namespaces, unused relationships,
macros, signatures, external relationships, drawings, pivots, embedded objects,
tables, comments, rich strings, validations, protection/sharing, custom properties,
defined names, unsupported plugin state and unknown extensions are refused. XML
comments and unproved `_xHHHH_` text escape forms are also outside this first profile.
The editor may support more for native storage or copy export; that does not widen
source-write eligibility.

## Proof Construction

1. Shared random-access ZIP validation enforces encryption/path/size/ratio/CRC and
   real-output bounds, with methods 0/8 only. It runs inside the dedicated Worker
   using `useWebWorkers:false`, not a nested blob worker.
2. Namespace-preserving XML validation inventories the original source independently
   of the existing copy importer. Source cell values must match the native import
   baseline and an independent ExcelJS consumer.
3. A no-edit package is generated and checked again. Every original file part must
   retain identical decompressed bytes, with scalar semantics and consumer layout
   unchanged. The ZIP container bytes need not be identical.
4. ExcelJS serializes changed scalar payloads. The XML builder patches only those
   existing cells, retaining original addresses/style references and original parts.
   Changed strings use standard inline strings; the original shared-string indexes
   and entries are not rebuilt. Optional SST count metadata is omitted when needed.
5. The edited candidate is reparsed through the strict feature checker and ExcelJS.
   Raw typed values match the requested native snapshot; original immutable parts,
   worksheet non-value XML, SST entries, consumer styles and layout are checked.
6. SHA-256 byte/model fingerprints and semantic/layout digests are returned, followed
   by synchronous input-mutation fences with no subsequent await.

Retaining the SST can leave unused old text in the package. The API always warns
when an SST is present. This is not secure erasure or document redaction.

The owner must still enforce source identity, OS authority, accepted baseline CAS,
chunks, receipts, and same-operation recovery. Once a candidate enters a source
operation, an Unknown result retains the exact candidate and operation; it must not
trigger recomputation or an unrelated second commit. DOCX and PPTX remain copy-only.
