# Local Inference Third-Party Notices

This bundle includes the pinned CPU inference runtime and selected text-only
chat model weights for the YiChen LLM Workbench. Intended use is managed local
conversation and optional approval review. Asset availability does not enable
a channel or change default model selection. Exact revisions, byte sizes,
SHA-256 digests, and download URLs are recorded in `local_llm_assets.json`.

## llama.cpp b10082

- Upstream project: <https://github.com/ggml-org/llama.cpp>
- Pinned release: `b10082`
- Pinned commit: `fb0e6b621917488d623437349fb5361e0ac21c70`
- Distribution: official Windows x64 CPU release
- License: MIT

The upstream MIT license is bundled as `licenses/llama.cpp-MIT.txt`.

## Qwen3.5-0.8B Q8_0

- Upstream model: `Qwen/Qwen3.5-0.8B`
  (<https://huggingface.co/Qwen/Qwen3.5-0.8B>)
- GGUF converter/distributor: `lmstudio-community/Qwen3.5-0.8B-GGUF`
  (<https://huggingface.co/lmstudio-community/Qwen3.5-0.8B-GGUF>)
- Pinned GGUF revision: `6360f5fcd27180f8877eb60baaece5fd0fbd8e92`
- Selected file: `Qwen3.5-0.8B-Q8_0.gguf`
- Quantization: `Q8_0`
- License: Apache-2.0

The upstream Apache-2.0 license is bundled as
`licenses/Qwen3.5-Apache-2.0.txt`. Only the text GGUF is selected; no vision
projector is included.

All artifacts are supplied without warranty.
