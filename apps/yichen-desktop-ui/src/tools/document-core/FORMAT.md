# Native Notebook Format

`.ycnote` is UTF-8 JSON with media type `application/vnd.yichen.notebook+json`.
Its envelope is `{format:"yichen-notebook",version:1,documentVersion:1,document}`.
Neither the file extension nor the envelope claims to be an Office format or an
experimental review snapshot. There is no rendering-engine version in the format.

`contracts.ts` defines version-one `NotebookDocument`. The `content.main` array is
one continuous structured flow, not an array of rendered pages. `pageUnit.pages`
is a frozen template source used only by explicit stamps. Pagination and natural
blank continuation belong to the renderer. A surface is either paged or canvas;
mixed active bodies are invalid. Leaf books are independent flat records with
reference locations, including explicit empty locations and cyclic reference
graphs. References do not transfer ownership or recursively expand content.

Document extensions are namespaced JSON in `document.extensions`. New business
metadata must use a declared field or this extension location. Existing unknown
JSON fields and unknown object payload versions are retained rather than removed
or executed. Known active fields, including image fallbacks and links, remain
validated even when an object's source payload is unknown. Unknown fields are
data, not renderer commands or filesystem capabilities.

`decodeNativeSnapshot` and `encodeNativeSnapshot` preserve unknown envelope fields.
The document-only `decodeNative` rejects such envelopes because returning only a
document would silently lose them. Unsupported envelope or document versions
fail closed. Explicit `inspectExperimentalSnapshot` previews supported review
snapshots; `importExperimentalSnapshot` creates an independent identity graph and
keeps exact original UTF-8 bytes in an embedded asset. It does not touch the source.

Assets are embedded canonical base64 bytes with verified lengths. Optional names
are basenames, not source paths. Asset records cannot contain path or external URL
locators; assets are never automatically executed, extracted, or fetched. The
document has a 32 MiB serialized budget, 20 levels of nesting, 100000 elements,
500 leaf books, 10000 references, and at most 1000 assets totaling 16 MiB decoded.
Tables, canvas nodes, semantic constructions and ink have additional local limits.
Non-JSON values, accessors, cycles, active blocks, external images and unsafe SVG
are rejected before consumers receive the validated detached document.

`DocumentHistory.transact` validates one complete draft before recording its prior
state. Identity and persistence revision cannot change in an edit transaction.
Undo and redo restore document data and metadata together while retaining the
current persistence revision. Persistence authority remains with the module.
