# VRM1 Constraint Twist Sample

- File: `VRM1_Constraint_Twist_Sample.vrm`
- Source: https://github.com/pixiv/three-vrm/tree/dev/packages/three-vrm/examples/models
- Size: 10,776,032 bytes
- SHA-256: `12C2B97E95E700783A6A550DC0EEE2D7880AEEDCCEF9AE67BC4C5A2F0F2631A2`
- Embedded author: `pixiv Inc.`
- Embedded copyright: `(c) 2022 pixiv Inc.`
- Embedded version: `v1.0.1`
- Embedded license: https://vrm.dev/licenses/1.0/
- `avatarPermission`: `everyone`
- `commercialUsage`: `corporation`
- `creditNotation`: `unnecessary`
- `allowRedistribution`: `true`
- `modification`: `allowModificationRedistribution`
- `allowPoliticalOrReligiousUsage`: `true`
- `allowExcessivelyViolentUsage`: `true`
- `allowExcessivelySexualUsage`: `true`
- `allowAntisocialOrHateUsage`: `false`

These values are a transcription of the model's embedded `VRMC_vrm.meta`; they
are not a replacement license authored by YiChen. Preserve the original model,
its embedded metadata, the linked VRM Public License, and this source record
when packaging it.

The VRM renderer entry embedded in the current YiChen desktop binary
(`--vrm3d-renderer`) has loaded and rendered this exact file on a DX12 WARP CPU
adapter and a DX12 discrete-GPU adapter. That verified renderer path includes
actual humanoid skinning, morph expressions, a natural neutral pose, five fixed
actions, fixed `aa` mouth control, per-pixel transparent composition, native
hit testing, normal shutdown, and forced process cleanup. The separate visible
Tauri settings/coordinator GUI chain has not produced a trustworthy pass. A
prior attempt lacked desktop-launch permission, and the current normal candidate
still encounters WebView2 `RenderProcessGone`; this record does not claim that
gate passed. The latest direct embedded-renderer rerun is recorded at
`.tmp/vrm-production-verification-resume-current/report.json`.

This model declares `VRMC_materials_mtoon`, `VRMC_node_constraint`, and
`VRMC_springBone`. The current bounded runtime reports those extensions as
ignored: it uses base-color/unlit/basic-PBR material fallback and does not
execute MToon semantics, node constraints, or spring bones. The embedded
permissions make the asset redistributable under its VRM metadata; they are not
an OSI open-source software license.
