# AI Avatar Assets

This directory contains development-time default assets, source records, QA
evidence, and import-contract examples for AI Avatar Settings. It is not the
installed custom-model library.

The installed application creates these managed directories below Tauri's
`app_local_data_dir()`:

```text
ai-avatar/models/live2d/
ai-avatar/models/vrm3d/
ai-avatar/models/desktop-pet/
```

Only one renderer may own a character window at a time:

- `live2d`: one Cubism `*.model3.json` package per child directory
- `vrm3d`: one VRM `*.vrm` package per child directory
- `desktop-pet`: one unmodified Codex hatch-pet v2 package per child directory

The native scanner opens and refreshes only those three fixed directories. It
never executes package code, accepts a caller-supplied path, or follows a link
outside the managed root. Passing structural validation does not make a model
selectable: the matching production runtime format must also be registered.
The managed-resource runtime currently registers `live2d-cubism3` and
`codex-pet-v2`; the native 3D runtime registers `vrm0` and `vrm1` and resolves
them by managed model ID without exposing filesystem paths to the browser.

Default-asset records:

- Live2D Hiyori Momose is stored under the frontend `public/live2d` tree. Its
  bundled official manifest contains all ten supplied motions and no expression
  files. The applicable Live2D notice is
  `apps/yichen-desktop-ui/public/live2d/THIRD_PARTY_NOTICES.md`.
- The default VRM and its embedded VRM 1.0 permission metadata are recorded in
  `vrm/default/SOURCE.md`.
- Xiaochen is an original Codex hatch-pet v2 package. `xiaochen` is only the
  model name and stable ID; no character lore is attached. Its generation and
  validation record is `desktop-pet/xiaochen/SOURCE.md`; the independent
  direction/continuity review is under `desktop-pet/xiaochen/qa`.
