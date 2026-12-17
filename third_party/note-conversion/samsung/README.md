# Samsung Notes renderer

These standalone executables, the matching source archive, and the GPL-3.0
license came from the supplied InkImage conversion package. The documented
upstream release is [sdocx-cli v1.0.1](https://github.com/twangodev/sdocx/releases/tag/sdocx-cli-v1.0.1).
YiChen starts the renderer as a separate process. It does not import or link
its implementation and never looks for an executable on PATH.

| File | SHA-256 |
| --- | --- |
| `sdocx-cli-x86_64-windows.exe` | `71ae03512e33696529f7ced96ca72bf4ef8837a93593797c32bf52ecaf4d7af6` |
| `sdocx-cli-x86_64-linux` | `678d22e4b2c6e4b7a65fa19da5bedc37ca720ad44e7e154ab0d0fca5f4e14dca` |
| `sdocx-cli-aarch64-macos` | `3cb539a0e840a1ba13d78047ec5db2da412d260a89bb397c984f548c16f76d3c` |
| `sdocx-cli-1.0.1-source.zip` | `0445861f257cad676a09184e66add1f7978b33d362a96142ca92db29f76d797e` |

Keep the license and matching source with distributions of the executable.
Use the platform-specific executable name under `note-conversion/samsung` in
the frozen utility runtime. On Unix, the installer must set the executable bit;
the application does not change install permissions at runtime.
