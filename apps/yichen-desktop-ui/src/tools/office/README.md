# Office Capabilities Of The Standard Text Tool

This directory is the local workbook, finite-deck and Office exchange capability
of the existing `yichen.text_editor` package. It is not another tool package,
storage service, authorization system, or AI/provider entry.

## Public Boundaries

- `standard-tools/text-editor.ts` preserves the existing package ID, tool ID,
  compose contract and text contract version. Its host-only extension adds
  `officeCapabilities`, `loadOfficeWorkbook()`, `loadOfficeDeck()`,
  `loadOfficeExchange()` and `loadOfficeWriteBack()`.
- The existing `StandardTextEditorTool` base interface and the component wrapper
  are unchanged. The component buffer still exposes only `getSnapshot` and
  `replaceText`; components do not receive Office loaders or owner ports.
- Feature slices are `text.document.workbook`, `text.document.deck` and
  `text.document.exchange`. The old `text.document.presentation` slice remains
  distinct from a slide deck. These additions do not make `compose` accept an
  Office model.
- `index.ts` exports lightweight contracts, native codec, raster inspection,
  `createOfficeSession` and `copyNativeOfficeDocument`. Heavy implementations are
  behind the four dynamic loaders. Type-only consumers can use `contracts`.
- Workbook factories are `createWorkbookDocument` and `createWorkbookEditor`;
  deck factories are `createDeckDocument` and `createDeckEditor`. The common
  handle owns mount/unmount, read/flush, read-only/presentation, rename,
  undo/redo, generation, save acknowledgement and dispose. A closed view is not
  an instruction to destroy its owner-bound model or cancel accepted work.

`compat` reexports the original plain buffer, DocumentIO and random-access ZIP
interfaces. Existing rich text, paged document and canvas engines are not
rewritten or serialized as Office extensions.

## Models And Persistence

The inner format is `yichen.office`, `formatVersion: 1`, with a typed `workbook`
or `deck` model. The workbook engine is `univer.sheets` version `1.2.0`, snapshot
version `1`; the finite-deck engine is `yichen.finite-deck` version `1.0.0`,
snapshot version `1`. Konva is the deck geometry/rendering implementation, not
a second rich-text model.

The codec validates bounded inert JSON and embedded raster assets before an
editor is created. Unknown format or engine versions are refused; failed reads
return an untouched copy of the original bytes. There is no silent migration,
plugin activation, resource fetching or permissive version fallback. Workbook
runtime validation additionally requires envelope ID/title to match model
ID/name, and admits only its explicitly supported model fields and formulas.
Only `SHEET_FILTER_PLUGIN` is an admitted persisted workbook plugin resource.
Confirmed-empty default engine metadata is omitted only from fresh engine
snapshots; nonempty unsupported resources are refused, not silently discarded.

The host supplies an `OfficeOwnerPort` bound to the actual owner and native
writer. It owns CAS revisions, receipts, durable checkpoints and permissions.
This directory contains no IndexedDB, filesystem journal, cloud save or
production database. `copyNativeOfficeDocument` accepts a settled snapshot and
changes the document identity/title, including the workbook model ID/name,
without copying live engine history or owner receipts.

`createOfficeSession(editor, owner, revision, options)` serializes saves:

- With no `canSave`, the previous editor read-only save rule remains in force.
  A trusted host can supply `canSave` to separate a noneditable/closed view from
  an existing owner writer. It is checked around flush and before retry; it does
  not replace backend grants, native source access, or file write permission.
- Pending retries keep the exact captured operation, revision, generation and
  document. Only matching `not_found` or native-verified `staging` receipts make
  that same operation retryable. Unknown/effect-uncertain outcomes stay pending.
  Querying an operation does not write it.
- `durableCheckpoint` defaults to `true`. A source-backed host can explicitly
  set it to `false` when its native source journal, not Notebook checkpoints,
  owns persistence. That mode never calls checkpoint/load/clear and explicitly
  rejects `checkpoint()` or a recovered Notebook checkpoint. It does not claim
  a backed-up draft or cold-session source-draft recovery.
- Saved generations are acknowledged without clearing newer live edits.

The Notebook outer record, store migration and native authorization are owned
by the original Notebook layer, not by this inner format.

## Budgets And Exchange

Authoritative limits are `contracts/models.ts` (`OFFICE_BUDGETS`) and
`exchange/common.ts` (`EXCHANGE_LIMITS`). They currently include:

| Boundary | Limit |
| --- | --- |
| Native encoded document / imported package | 32 MiB |
| Source format detection only | 64 MiB; does not raise the Office import budget |
| Native JSON | Depth 64, 1,500,000 visited nodes |
| Embedded raster assets | 128, 8 MiB each, 24 MiB total |
| Raster geometry | 16,384 per dimension; 32M pixels each, 64M total |
| Workbook | 32 sheets; 100,000 rows, 1,000 columns per sheet; 250,000 populated cells |
| Deck | 200 pages, 500 objects per page, 1,000,000 text characters |
| Exchange ZIP | 2,048 entries, 16 MiB per entry, 96 MiB expanded total |
| XML / converted HTML | 8 MiB per input; explicit structural complexity bounds |
| Conversion | 30-second worker timeout; cancellation terminates the worker |

Only embedded PNG, JPEG and WebP are accepted. Raster headers are checked
before browser decoding. Active content, external relationships, unsafe ZIP
paths, unsupported ZIP compression and over-budget inputs are refused.

`loadOfficeExchange()` provides XLSX/PPTX import and copy export, DOCX import and
copy export, loss inspection and a lazy exchange panel. Browser package parsing
uses the self-hosted `assets/office-exchange-worker.js` with no main-thread
fallback. ZIP parsing already inside that worker passes the optional
`useWebWorkers: false`; all other ZIP callers retain the default worker policy.
This option does not change ZIP safety limits, CRC checks or global zip.js
configuration. The independent `assets/office-writeback-worker.js` belongs to
the strict source-writeback profile implementation.

`detectOfficeSourceFormat(name, bytes, options?)` uses the same conversion worker
and the original `detectDocumentFormat` implementation, returning its original
`DocumentDetection` shape. Options are `ExchangeOptions` plus optional
`mimeType`. Only this action accepts the existing Notebook source budget of
64 MiB, so moving ZIP identification off the DOM thread does not reduce EPUB or
CBZ source support. The worker sets `zipUseWebWorkers: false`; shared detector
defaults and ZIP safety budgets remain unchanged. File names and MIME hints do
not substitute for actual package detection. A detection result is not source
writeback permission or full Office-model admission. Import/export retain their
separate 32 MiB boundary, and detection has no main-thread fallback.

`createPagedDocumentFromOfficeText(imported, options)` lazily maps a bounded,
sanitized DOCX text import to the existing paged `NotebookDocument`. It uses
canvas-editor's `getElementListByHTML`, original DocIO sanitation and original
document factories/validation. It preserves source bytes and explicit losses,
accepts structural paragraphs/tables/embedded raster images, and never performs
owner IO. The caller must review additional paged-copy losses before saving.
It does not flatten the whole document to text or claim Word pagination fidelity.

General exchange eligibility remains copy-only. A writeback loader is not
permission to overwrite an arbitrary XLSX/PPTX/DOCX. Only an independently
validated source/package/model profile can produce a writeback candidate, and
the original native writer still decides whether that candidate can be saved.
Macros, arbitrary plugins, external data, arbitrary Office fidelity and DOCX
original-place writeback are not promised.

## Dependencies And Build Integration

New direct dependencies are pinned to the versions verified in the isolated
implementation and installed by the root integrator:

| Dependencies | Version | Upstream license |
| --- | --- | --- |
| `@univerjs/core`, `engine-formula`, `presets`, `preset-sheets-core`, `preset-sheets-filter`, `preset-sheets-sort` | 1.2.0 | Apache-2.0 |
| `rxjs` | 7.8.2 | Apache-2.0 |
| `konva` | 10.9.0 | MIT |
| `pptxtojson` | 2.2.0 | MIT |
| `pptxgenjs` | 4.0.1 | MIT |
| `fast-xml-parser` | 5.3.6 | MIT |
| `image-size` | 1.2.1 | MIT |

Existing ExcelJS 4.4.0 (MIT), canvas-editor 1.0.5 (MIT), Mammoth 1.11.0
(BSD-2-Clause), zip.js 2.8.31 (BSD-3-Clause), DocIO sanitation and plain buffers
are reused. Raster inspection imports only browser-safe image header handlers,
not the filesystem-based image-size entry. Upstream notices/licenses must be
retained by the normal product distribution process.

Workbook/deck/panel CSS uses the existing reference-counted
`installComponentStyleSheet`. The initial old text/report path must not acquire
new Office JS or CSS. The CSS inline plugin admits exactly these upstream
Univer 1.2.0 files in addition to its existing local paths:

- `@univerjs/preset-sheets-core/lib/index.css`
- `@univerjs/preset-sheets-filter/lib/index.css`
- `@univerjs/preset-sheets-sort/lib/index.css`

The build uses esbuild's CSS parser and resource resolver. The verified unused
Tailwind example URL `https://example.com/a-b.svg` maps to `data:,`; other
unregistered resource references fail the build. No installed dependency is
patched and no general node_modules CSS bypass is added.

The workbook preset retains DocsUI for cell input, but its local `menu` config
hides standalone `doc.*` ribbon entries identified from the exported upstream
`DocsUIMenuSchema`. This avoids an upstream no-focused-unit visibility fallback
showing both standalone Doc and sheet controls in an inactive instance. It
does not unregister Docs commands or alter cross-instance focus/keyboard
isolation. The original sheet-format commands still delegate to Docs inline
formatting while a cell is being edited. Two-instance UI input, font/size/bold,
independent toolbar history and internal rich text runs are covered by
`tests/office-workbook-toolbar.browser.test.mjs`.

The migration uses the then-current isolated worktree, not an older Git HEAD.
Its exact source list and initial hashes are in
`.validation/office-production-tools-20261027-a01/migration-manifest.json`.
Subsequent production adaptations are recorded in the adjacent report.
