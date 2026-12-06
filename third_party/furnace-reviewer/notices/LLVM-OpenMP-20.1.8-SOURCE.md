# LLVM OpenMP 20.1.8 in the Windows x64 Furnace reviewer

This package includes the unchanged `bin/libomp.dll` from the LLVM Project's
[LLVM 20.1.8 release](https://github.com/llvm/llvm-project/releases/tag/llvmorg-20.1.8).
Its source is the [OpenMP tree at the same tag](https://github.com/llvm/llvm-project/tree/llvmorg-20.1.8/openmp).
The accompanying `LLVM-OpenMP-20.1.8-LICENSE.txt` is the upstream OpenMP license,
including its notices and the LLVM exception.

YiChen installs the DLL bytes under the import name `libomp140.x86_64.dll` in
the llama.cpp b10082 CPU runtime and in the Beichen sidecar's library directory.
Only the filename changes. These copies are not the Microsoft MSVC debug
OpenMP binary bundled by the original b10082 archive. All other llama.cpp
runtime binaries are unchanged and retain their accompanying MIT notice.

| Reference | SHA-256 |
| --- | --- |
| `LLVM-20.1.8-win64.exe` (GitHub asset 271333229) | `3197846a2b19063687dd56e93e34cd941e3548d907f23a6131571321bdf9fe7b` |
| `bin/libomp.dll` | `a12116ba72d1d6820407cf30be23da04ce79d6bb8a71a5ee71759c5a1faa6f1c` |
| `openmp/LICENSE.TXT` | `fdad1758a9e1f9d5a81e18879b3406772115edc92c24bfa36b70c654f325e8e4` |
