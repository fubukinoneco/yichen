# Live2D third-party notices

YiChen uses the open-source Mochi2D renderer, version 0.24.1, from upstream
[commit `4378a87535b0b55101615e05892957b311cc2c5a`](https://github.com/waifucave/Mochi2D/tree/4378a87535b0b55101615e05892957b311cc2c5a).
The browser module at `mochi2d/mochi2d.min.js` is the upstream `dist/lib`
output of `npm ci` followed by `node scripts/build-lib.mjs` at that commit.
Only its source map reference was omitted. The upstream [MIT license](mochi2d/LICENSE)
and [third-party notices](mochi2d/THIRD_PARTY_NOTICES.md) ship alongside it.

YiChen does not bundle Live2D Cubism Core or any Live2D model. User-imported
models and the separately downloadable Live2D Hiyori Momose sample remain
subject to their own terms. The official sample is owned and copyrighted by
Live2D Inc. See the [Free Material License Agreement](https://www.live2d.com/eula/live2d-free-material-license-agreement_en.html)
and [Cubism sample data terms](https://www.live2d.com/en/learn/sample/model-terms/).
