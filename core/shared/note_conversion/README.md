# Local notebook conversion

`inspect_notes(paths)` detects file content, not the filename suffix. It
returns a conversion profile, source metadata when available, and a stable
reason code for unsupported input. It does not start a renderer or probe
optional paths. A missing bundled decoder on the actual conversion route
returns `runtime_unavailable`, not a request for the user to install a package.

`convert_notes(paths, output_path, options)` creates one DOCX at an authorized
caller-selected path. It stages source copies and publishes only a complete
document without overwriting an existing destination. It does not authorize
the paths itself. No source file changes, and no contents are sent to OCR,
LLM, or a network service.

| Source | Profile |
| --- | --- |
| Image, including supported HEIC/HEIF, PNG, JPEG, GIF, TIFF, WebP, BMP, AVIF | One drawing per frame in selection order. Single-frame PNG/JPEG retain their bytes and existing metadata, with no automatic pixel rotation. Other images use portable PNG frames without applying an EXIF transpose; animation timing is not retained. |
| Samsung Notes SDOCX | Standalone pinned CLI renders the notes. Default ordering keeps placed pictures below ink. Embedded PDF backgrounds need a verified page binding. |
| Huawei HiNote | Format adapter renders supported paper, ink, text, and embedded page imagery. It does not promise fidelity for every app version. |
| Classic OneNote section | Original stroke coordinates are rendered; complex layout, templates, and text may be approximate. Cloud envelopes and notebook index files are not section files. |
| PDF | Render existing visual pages. An encrypted PDF is unsupported. |

Image processing, including EXIF orientation correction, is opt-in through
`process_photos`. When enabled, `mode`
selects ordinary image processing, automatic detection, or paper processing.
Manual `corners` are in EXIF-oriented source pixels, clockwise from the
upper left, and require a single selected source frame. `full_page` adjusts
lighting across the whole paper without cropping. Quality controls the raster
bound; native vector geometry is kept. `trace` may generate exact pixel
boundaries or fitted color curves. The DOCX stores a PNG-compatible fallback
and the [Office SVG part](https://learn.microsoft.com/en-us/openspecs/office_standards/ms-odrawxml/2451f45e-5d77-4661-86d1-0a017fced779)
for native or traced pages. A picture is still a picture, not editable text.

`write_note_page(input, page, new_png, box=...)` renders one visible page
from an allowed source or this converter's album. The optional box is
`[left, top, right, bottom]` in full-page percentages. When vector material
is available the crop is rendered from it, not enlarged from a thumbnail.
Inspect the receipt for the page number/count, dimensions, crop and rendering
source. A PNG on disk is not evidence that a model received it: each host
must separately admit the image to the correct request and channel.
`load_note_page` is the byte-only helper; for a whole album page it retains
its bitmap fallback. Neither entry is a general-purpose DOCX renderer.
Pages are 1-based in the supplied file: selected-page albums can have
different page numbers than the original. Inputs and generated albums are
bounded to 64 sources/pages and a 160 MiB combined media budget. Individual
inputs are capped at 64 MiB.

## Development and Desktop Packaging

Source-only converter development and tests require
`python -m pip install -e ".[test,note-conversion]"` in a development environment.
The standard Windows build always installs the pinned offline converter wheels
into Beichen's freeze environment. The frozen Workbench uses the sibling
converter and does not carry a second copy of those wheels. OpenCV native
operators and notices are included; the unused `cv2.data` Haar classifier
helper is not part of the converter bundle. This does not affect the separate
OCR runtime.

The offline install checks the SHA-256 of each exact version against
[`note-conversion-wheels.lock.json`](../../../tools/sidecar/note-conversion-wheels.lock.json).
Package notices are not interchangeable with a source offer. In particular
[PyMuPDF](https://pypi.org/project/pymupdf/1.26.7/) has its own licensing
terms and the HEIF wheel includes native codec licenses separate from the
Python wrapper. A successful local freeze does not by itself authorize a
binary release.

## Source adapters

InkImage adapter code came from the supplied local converter package. With
the adapter imports and I/O constrained to this utility, the photo
rectification, illumination correction, and curve/pixel tracing algorithms
are reused. The Huawei and OneNote parser sources carry their MIT license and
notices in `inkimage/licenses`.

- [Huawei Notes Exporter](https://github.com/sduoafvuosbfsdad/Huawei-Notes-Exporter/tree/1c4c34142d40baefc1a11b96192912b6cd78f5fd)
- [Inkterop](https://github.com/cable729/inkterop/tree/f16eb8d2a425637aab629e6cc90c00a18f17009f)
- [Samsung Notes CLI provenance and GPL source](../../../third_party/note-conversion/samsung/README.md)
