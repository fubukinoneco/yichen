# Beichen Multimedia Tools

Three fixed providers in `beichen.tools.multimedia`:

- `beichen.multimedia.read_media`: resolve existing source authority, probe fixed media, prefer supplied/embedded/platform captions, and decode only needed audio for the configured built-in speech service.
- `beichen.multimedia.read_segments`: batch overlapping time ranges, stable source references, and byte-budgeted Unicode text pagination.
- `beichen.multimedia.extract_frames`: extract real PNGs and return stable frame references. Actual model input also requires a current run, unexpired frame, declared vision capability and a compatible encoder. It does not send frames to the user or claim visual interpretation.

`beichen.media.reading` is one output-only sequence ability with four purposes. It discloses task instructions and the tool directory to the current harness. It does not define a second workflow engine or create an LLM/agent channel.

The exact purposes are `video_detailed`, `video_brief`, `audio_detailed`, and `audio_brief`; select one in the ability input. Detailed reading preserves the actual source order, evidence, qualifications and coverage; brief reading condenses only verified material and keeps important gaps visible. Neither mode turns a partial transcript into whole-media coverage. The ability's own instructions remain in `../sequence_protocol/media_reading/__init__.py`, not a duplicated chapter in the generic sequence guide.

This is current source implementation, not a feature of the delivered `0.1.1/20261103-a09` package. A future formal update refreshes this official definition and its declared tool materials, without replacing user-created abilities or their data; see [sequence update ownership](../../../00_project_guidance/modules/sequence_protocol.md#61-官方内置与用户自建). Preparation and offline tests do not certify a newly packaged installation, real provider or public platform reading.

## Runtime

Run the project-owned `tools/multimedia/prepare-runtime.ps1` preparation procedure to establish `runtime/media/manifest.json` and its official release assets. Preparation is separate from tool execution; the tools never download executable dependencies, update themselves, install services, discover PATH executables, or invoke a shell. The manifest pins FFmpeg, ffprobe, yt-dlp, and their shared DLLs. The loader checks all declared files once on initialization and rejects unpinned executable/DLL files.

For platform JavaScript, reuse only the Node runtime pinned by `third_party/node/windows-x86_64.json` at its existing source/release path. yt-dlp's configuration, plugins, remote components, updates, proxy inheritance and implicit JavaScript runtime discovery are disabled. No browser cookies, netrc or other credential input is provided. The official Windows yt-dlp executable contains its EJS component; no remote EJS download is enabled.

Supported local containers are an explicit FFmpeg demuxer allowlist. FFmpeg is restricted to local file/pipe protocols and is never passed URLs or playlists. Direct public HTTP(S) media, and public YouTube/Bilibili metadata/captions and progressive HTTP(S) streams are supported. Login-only, DRM, live, playlists, and segmented-only streams are not bypassed. These boundaries can produce a real unavailable result for a particular platform source.

## Authority And Lifetime

Attachment IDs must belong to the trusted current event. File paths go through the existing `EngineeringScopeResolver` and directory leases; supplying a path does not authorize it. Public URL downloads use the existing public-address validation, reject credentials/private destinations, validate each redirect, and have bounded size/time. Sources remain untrusted data, not instructions.

Public metadata headers are merged with the chosen caption/stream headers and filtered through the existing allowlist. Header names are case-insensitive; the resource-specific value wins, and the outgoing request must not contain duplicate User-Agent values. Cookies and Authorization are never inherited. HTTP 401/403 means the server rejected this request, not proof that login is required. Offline HTTP transport tests cover this contract and decoded-size checks; they do not certify current public-platform availability.

Each private material is scoped to the existing conversation identity. It expires exactly 600 seconds after establishment. Reads, STT continuation and frame extraction never extend the deadline. A private daemon timer physically deletes expired data; the next service initialization also removes expired records, including expired interrupted preparations. Established-material deadlines are included in subprocess and STT cancellation. Temporary Windows file-handle failures cause short cleanup retries, not renewed access. This is tool-private cache maintenance, not a new framework job, owner, scheduling or budget system. User attachments are copied, never deleted. Final delivered files still use existing attachment rules.

The tools use `ToolExecutionContext.is_cancelled` and `read_payload_budget_bytes`. Subprocesses are killed and waited on cancellation/timeouts. Inputs are capped at 512 MiB, captions at 8 MiB, and fixed duration at 24 hours as decoding safety limits. Individual STT blocks are 120 seconds of 16 kHz mono signed PCM, under the existing 8 MiB/180-second speech boundary. Native conversation speech fallback accepts only an admitted managed local STT route, with no cloud fallback. Other callers retain their existing tool authorization and configured speech role. `transcribe_if_needed` requests work; it cannot alter the host's choice of transcription route. The speech service determines supported language; `language` selects captions, not an invented STT setting. Plain STT strings get only honest decoded-block bounds, not sentence timestamps. Caption loading does not prove complete dialogue coverage.

Continue only with the returned `next_cursor` or `next_start_seconds`; the existing host read budget applies to the actual UTF-8 result. Source and segment references identify the material within its original conversation scope and fixed deadline, not a permanent file grant. Optional `reading`/`text_custom`/`table` output uses the [existing chart tools](../data_chart_toolkit/README.md); preserve the read source once and reference its paragraph ranges. For media reading, use the real media position axis rather than presenting 120-second STT block bounds as sentence alignment. Chart generation remains optional and does not automatically send frames or final files.

## Model Image Input

The installed frame extractor alone supplies temporary, bounded `AttachmentReference` images from the authorized material cache. Tool results stay textual, followed by the image message as ordinary Beichen model context. The configured vision role, when enabled and available, uses the same image captioner as user attachments. Otherwise the images go to the primary route with its normal attachment handling; no media-specific model, capability probe, retry policy, or run is added. Only the next same-run submission uses these temporary tool images, along the existing one-shot tool-image handoff. The source event, user-visible reply attachments and workbench grants are unchanged.

Each call supplies up to eight images, at most the existing attachment byte limit (and never over 16 MiB per PNG or 32 MiB total). `remaining_times_seconds` lists requested frames not yet included. No frame gets a longer lifetime or renewed deadline. A frame receipt establishes a requested seek and prepared attachment, not provider receipt, image interpretation, or whole-video coverage. A cache path or frame reference does not confer an arbitrary file-read capability or a workbench asset binding.

Offline tests cover authorization, expiry/cleanup, caption priority, STT chunk bounds and cancellation, budget pagination, dependency integrity, and actual FFmpeg probing/PCM decoding/PNG extraction against a locally synthesized fixture. They do not spend model credits or test authenticated/public platforms online.
