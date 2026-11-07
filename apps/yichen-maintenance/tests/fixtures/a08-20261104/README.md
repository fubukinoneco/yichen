# A08 Public Metadata Fixture

`yichen-release-manifest.json.gz` is a lossless gzip of the public sealed A08
manifest. It contains package inventory and declarations, not user Data,
identities, credentials or model assets. It is metadata-only test input and
does not substitute for installed-program byte or runtime evidence.

- Build: `f402a63ede9a9832020692912bdd34073e6fcd06e00096a83f6103d254466bb8`
- Original manifest SHA256: `3d7a708d712a43f8368c753188fa55ccfdf3c7c9ed44f83ef3d939c052711fea`
- Canonical catalog SHA256: `be140773b031d83eb1108979fff898ca9e6e0192940c33fe62273d0713b46ac9`

The canonical catalog encoding recursively sorts object keys, preserves arrays,
and emits compact UTF-8 JSON. The round-specific rule pins the complete source;
only the target's separately trusted declaration delta is projected for comparison.
