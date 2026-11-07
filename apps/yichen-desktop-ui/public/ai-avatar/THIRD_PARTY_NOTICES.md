# AI Avatar Third-Party Notices

## Default VRM model

`VRM1_Constraint_Twist_Sample.vrm`

- Author and copyright: pixiv Inc., `(c) 2022 pixiv Inc.`
- Upstream: <https://github.com/pixiv/three-vrm/tree/dev/packages/three-vrm/examples/models>
- Embedded version: `v1.0.1`
- Embedded license URL: <https://vrm.dev/licenses/1.0/>
- SHA-256: `12C2B97E95E700783A6A550DC0EEE2D7880AEEDCCEF9AE67BC4C5A2F0F2631A2`

The model's embedded VRM 1.0 metadata permits use by everyone, corporate
commercial use, redistribution, and redistribution of modifications. Credit is
marked unnecessary. Antisocial or hate usage is not permitted. The original
embedded metadata remains inside the model and is controlling; this notice does
not grant a new license.

The source-side transcription and integrity record is
`assets/ai-avatar/vrm/default/SOURCE.md`.

## VRM renderer libraries

The native VRM renderer directly uses the following libraries:

- `wgpu` 26.0.1: MIT OR Apache-2.0
- `winit` 0.30.13: Apache-2.0
- `gltf` 1.4.1: MIT OR Apache-2.0
- `image` 0.25.10: MIT OR Apache-2.0
- `glam` 0.30.10: MIT OR Apache-2.0
- `bytemuck` 1.25.2: Zlib OR Apache-2.0 OR MIT
- `pollster` 0.4.0: MIT OR Apache-2.0
- `raw-window-handle` 0.6.2: MIT OR Apache-2.0 OR Zlib
- `serde` 1.0.229 and `serde_json` 1.0.151: MIT OR Apache-2.0
- `windows` 0.61.3: MIT OR Apache-2.0

The complete resolved transitive inventory is maintained at
`tools/ai-avatar-renderer-probe/DEPENDENCY_LICENSES.md`. It is generated from
the active normal and build dependency graph for the
`x86_64-pc-windows-msvc` target and currently records 115 resolved packages.
The corresponding 84 unique license/notice texts are shipped as
`ai-avatar/VRM_RENDERER_THIRD_PARTY_LICENSES.txt`. Both files are regenerated
with:

```text
node tools/ai-avatar-renderer-probe/generate-dependency-licenses.mjs
```

## Other avatar assets

- Live2D Hiyori notices and current official agreement links are recorded in
  `live2d/THIRD_PARTY_NOTICES.md`; the bundled MIT dependency texts are under
  `live2d/licenses/`.
- Xiaochen is an original Codex-generated asset for this project. Its
  generation and validation record is maintained at
  `assets/ai-avatar/desktop-pet/xiaochen/SOURCE.md`.
