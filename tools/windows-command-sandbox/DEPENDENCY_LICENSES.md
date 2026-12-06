# Windows Command Sandbox Dependencies

The Windows helper links source from [Microsoft MXC at
6cd3d58f05d3447e67109cfb75e042803b843ca4](https://github.com/microsoft/mxc/tree/6cd3d58f05d3447e67109cfb75e042803b843ca4)
under MIT, including the generated PSEC/SBOX wire layouts. The archive is
SHA-256-pinned in the build script; the local changes are in
the mxc-psec-only.patch file. Staging includes the upstream copyright/license.

OpenAI Codex rust-v0.162.1's mxc-sandbox is a design reference only. No
Codex source, binaries, settings, identity, setup scripts, or services are
shipped or invoked.

The independent Cargo.lock pins the registry sources and their checksums.
The Windows dependency metadata was checked for MIT, Apache-2.0, Unicode-3.0,
and Unlicense, including permissively dual-licensed variants and the
unicode-ident Unicode-3.0 obligation in addition to MIT/Apache. Staging
copies the packaged license/notice texts and emits their versioned catalog.
The official FlatBuffers 25.12.19 crate lacks a standalone license text in
the archive; the build fetches its Apache-2.0 license from its exact source
commit and verifies the SHA-256 before packaging it. FlatBuffers carries
copyright (c) 2018 Google Inc. The helper builds MXC's telemetry crate as a
no-op, with no TraceLogging dependency or provider registration.
