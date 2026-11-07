# Bundled Asset Sources

This inventory records the origin and distribution basis of the reviewed
project assets. It does not relicense them under the software license or cover
later additions, user-imported assets, or optional model dependencies.

## Project artwork

The project maintainer confirmed that the following existing artwork may be
distributed with YiChen:

- **Pixel Room:** the eight built-in character sets (428 PNG frames in
  `apps/yichen-desktop-ui/public/pixel-room/v3/characters/frames/01` through
  `08` and eight matching portable JSON packs in `characters/packs`), and
  the ten existing furniture and terrain atlases in `art-v3`.
- **YiChen branding:** `assets/branding/yichen-app-icon-source.png`,
  `apps/yichen-desktop-ui/public/brand/celestial-mark.png` and
  `celestial-shell-background.png`, and the five existing icons in
  `apps/yichen-desktop/src-tauri/icons` (`32x32.png`, `128x128.png`,
  `128x128@2x.png`, `icon.icns`, and `icon.ico`).

The following default artwork was created for the project:

- **Xiaochen pixel character:** the two generation sheets, 32 PNG frames,
  and portable JSON package recorded in the [pixel character source record](ai-avatar/pixel-room/xiaochen/SOURCE.md).
- **Xiaochen desktop pet:** the original sprite sheet and its runtime copy,
  documented in the [desktop pet source record](ai-avatar/desktop-pet/xiaochen/SOURCE.md).
- **Research reader:** `classroom-default.png` and `guide-default.png` in
  `components/system/yichen.research_reader/frontend/assets`, generated for
  the project rather than taken from an external character library.

## Synthetic test media

`apps/yichen-desktop-ui/tests/fixtures/multimedia/audio.wav` and
`landscape.mp4` are retained as project-generated synthetic test fixtures
according to the maintainer's source declaration. This record applies only to
these two fixtures, not to user voices, voice weights, or media attachments.

## Third-party VRM

`assets/ai-avatar/vrm/default/VRM1_Constraint_Twist_Sample.vrm` is a pixiv Inc.
sample, copyright 2022 pixiv Inc. The original v1.0.1 model carries its own
terms in its embedded VRM metadata. Those settings permit redistribution and
corporate commercial use under the [VRM Public License 1.0](https://vrm.dev/en/licenses/1.0/).
Preserve the original model and its metadata. The [upstream model directory](https://github.com/pixiv/three-vrm/tree/dev/packages/three-vrm/examples/models),
[source record](ai-avatar/vrm/default/SOURCE.md), and
[bundled notice](../apps/yichen-desktop-ui/public/ai-avatar/THIRD_PARTY_NOTICES.md)
identify the model and its applicable terms; they do not grant a new license.
