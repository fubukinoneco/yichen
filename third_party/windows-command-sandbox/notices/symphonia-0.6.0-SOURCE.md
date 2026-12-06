# Symphonia 0.6.0 license and source index

This index applies to the standalone Windows x64 Codex App Server
`0.169.0-alpha.11` (EXE SHA-256
`673affa9804325a72721f76db9f2427d6549f30f3ad0da621f30eceed81df0bf`). The listed
package manifests declare Mozilla Public License 2.0. The exact upstream
[LICENSE](symphonia-0.6.0-LICENSE.txt) is retained here, and the source archives
preserve the upstream file notices.

## Obtain the source

The links below download the original crates.io Source Code Form archives.
A `.crate` is a gzip-compressed tar archive; verify its SHA-256, then open it
with a tar tool. The package files are from
[upstream commit `980bf5830a90e069fd64641d9c38f067ab772a24`](https://github.com/pdeljanov/Symphonia/tree/980bf5830a90e069fd64641d9c38f067ab772a24);
the archive hashes are from the
[exact Codex release Cargo.lock](https://github.com/openai/codex/blob/4ca5e9756092085ab0e250a8e69598d226446a94/codex-rs/Cargo.lock).

### Packages observed in the executable's registry source paths

| Source archive (0.6.0) | Bytes | SHA-256 | Rust files |
| --- | ---: | --- | ---: |
| [`symphonia-bundle-mp3`](https://static.crates.io/crates/symphonia-bundle-mp3/symphonia-bundle-mp3-0.6.0.crate) | 68037 | `350f1f2f2e19ad4dd315db94304d1eb361b29af070681f94e51b8fdaad769546` | 16 |
| [`symphonia-common`](https://static.crates.io/crates/symphonia-common/symphonia-common-0.6.0.crate) | 19078 | `8257891ffa7f05e02b58f4761e2abf7e5278c8744fd59e981559e050f86eef55` | 12 |
| [`symphonia-core`](https://static.crates.io/crates/symphonia-core/symphonia-core-0.6.0.crate) | 147360 | `95ec293b5f288383b72a7bffcade6b2860b642cf66f28b3bd5967349a49938b1` | 40 |
| [`symphonia-format-isomp4`](https://static.crates.io/crates/symphonia-format-isomp4/symphonia-format-isomp4-0.6.0.crate) | 53863 | `2d179a01305b3505940135a9f0180d6ef4b487912748fe97554756f120fbd05e` | 48 |
| [`symphonia-format-mkv`](https://static.crates.io/crates/symphonia-format-mkv/symphonia-format-mkv-0.6.0.crate) | 50172 | `fb17713e134f5ad316c2690fa3104590ccc85842cdbcf82c3cd1a845cb08aa74` | 8 |
| [`symphonia-format-ogg`](https://static.crates.io/crates/symphonia-format-ogg/symphonia-format-ogg-0.6.0.crate) | 33325 | `b05a67e02b1e4fca1a261ba4fe06910a9357489ad8c36aafdd2960e9c6559433` | 10 |
| [`symphonia-format-riff`](https://static.crates.io/crates/symphonia-format-riff/symphonia-format-riff-0.6.0.crate) | 29295 | `17424452a777666d3eaf09a5c651029b15b6a333812fcc5b5474f2a3f0cff3f0` | 6 |
| [`symphonia-metadata`](https://static.crates.io/crates/symphonia-metadata/symphonia-metadata-0.6.0.crate) | 59325 | `a31acf5cd623398a6208e2225d18f4b20f761c55098a796a5247ad516a4a8681` | 18 |

### Lockfile entry point included for conservative source coverage

`codex-utils-audio` depends on the `symphonia` entry-point crate in the release
lock. No separate registry source-path marker for this entry point was found
in the EXE. This is not evidence that it was absent from the linked code.

| Source archive (0.6.0) | Bytes | SHA-256 | Rust files |
| --- | ---: | --- | ---: |
| [`symphonia`](https://static.crates.io/crates/symphonia/symphonia-0.6.0.crate) | 17223 | `1758d6c853020a7244de03cc3e0185eaea3f58715122422dd3cc7452e6d4c16a` | 3 |

## What was verified

- All nine original downloads matched the release lock. Each package's
  `.cargo_vcs_info.json` identifies the pinned commit and its matching package
  directory. The 158 Rust files in the eight observed packages and the three
  in the published entry-point package matched the pinned Git blobs.
- All other original package members also matched Git blobs, including each
  `Cargo.toml.orig` against the source `Cargo.toml`. Cargo-generated metadata,
  the normalized manifest and package lock were verified as part of each
  archive's checksum, not compared to Git. The entry-point archive omits its
  separate upstream `fuzz/` tree.
- All nine `LICENSE` members and the upstream root `LICENSE` are the same
  16,725 bytes. The retained copy has SHA-256
  `c76f740d1521b9bed9ca7a04ad526c310493c62621b1341d623b431736533b30`
  and Git blob ID `f4bbcd200ad42bbb2fe2faf67e87e8619fafc17a`.

This index covers this Symphonia source set, not the entire App Server.
Before any redistribution, include this index and the original license in the
recipient-visible notices and verify recipient access to the exact archives.
If the referenced registry cannot be used by recipients, provide the same
archives through an approved accessible location and update the delivered
retrieval instructions. See [MPL-2.0 section 3.2](https://www.mozilla.org/en-US/MPL/2.0/#distribution-of-executable-form).
No source archive is currently staged or hosted by YiChen.
