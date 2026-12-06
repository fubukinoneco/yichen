# Local Speech Third-Party Notices

This directory contains pinned model artifacts used by the `local_speech`
channel. Exact byte sizes, SHA-256 digests, upstream revisions, and download
URLs are recorded in `../speech_models.json`.

## SenseVoice Small INT8 (2024-07-17)

- Bundled model name: `sensevoice_zh_int8`
- Upstream model: `SenseVoiceSmall`, INT8 export dated 2024-07-17
- Author and copyright holder: Alibaba Group / FunASR contributors
- Model source: <https://huggingface.co/csukuangfj/sherpa-onnx-sense-voice-zh-en-ja-ko-yue-2024-07-17>
- Upstream project: <https://github.com/modelscope/FunASR>
- License: FunASR Model Open Source License Agreement Version 1.1
- License text: <https://github.com/modelscope/FunASR/blob/main/MODEL_LICENSE>

The complete upstream agreement is bundled as
`sensevoice-zh-int8/MODEL_LICENSE` and is verified by the speech model manifest.

The FunASR model license permits use, copying, modification, and sharing under
its terms. It requires attribution of the source and author information and
retention of the relevant model name. YiChen therefore retains the upstream
model name in this notice, the channel manifest, runtime health output, and
generated metadata. The model is supplied without a warranty from its upstream
authors; users remain responsible for their use of the model.

## VITS AISHELL-3 INT8

- Bundled model name: `vits_aishell3_zh_int8`
- Upstream model: `vits-zh-aishell3`, INT8 ONNX conversion
- Model source: <https://huggingface.co/csukuangfj/vits-zh-aishell3>
- Runtime/project source: <https://github.com/k2-fsa/sherpa-onnx>
- Dataset source: <https://www.openslr.org/93/>
- Model card license: Apache License 2.0
- AISHELL-3 dataset license: Apache License 2.0

The complete Apache License 2.0 text is bundled as
`vits-aishell3-zh-int8/LICENSE-APACHE-2.0.txt` and is verified by the speech
model manifest.

The bundled voice identifiers `speaker-0` through `speaker-173` are upstream
speaker indices. They are not claims about a person's identity and must not be
used to impersonate a person.

## Runtime

The speech runtime is `sherpa-onnx` 1.13.4 and `sherpa-onnx-core` 1.13.4,
distributed under the Apache License 2.0. NumPy 2.3.5 is distributed under its
BSD license. Their packaged license metadata remains part of the Python runtime
distribution.
