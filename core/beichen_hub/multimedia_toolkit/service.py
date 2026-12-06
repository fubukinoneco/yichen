"""Decode evidence, not conclusions: source captions, coarse STT, and real frames."""

from __future__ import annotations

from datetime import datetime, timezone
import hashlib
import json
import math
from pathlib import Path
import stat
import struct
import time
from typing import Any, Callable

from jsonschema import Draft202012Validator, ValidationError

from ..capabilities.engineering.scope import EngineeringScopeResolver
from ..capabilities.provider import CapabilityHandlerResult, ToolExecutionContext
from ..connectors.native import NATIVE_CONNECTOR_ID, NATIVE_RUNTIME_ADAPTER
from ..contracts import AttachmentLocator, AttachmentLocatorKind, AttachmentMediaType, AttachmentReference
from ..contracts.capability import (
    MAX_TOOL_MODEL_ATTACHMENTS,
    MAX_TOOL_MODEL_ATTACHMENT_BYTES,
    MAX_TOOL_MODEL_BATCH_BYTES,
    ToolModelAttachment,
)
from ..errors import HubRuntimeError
from ..speech import SpeechServiceError
from .cache import MaterialCache, caller_scope
from .runtime import MediaRuntime, MediaToolError, check_cancelled
from .schema import extract_frames_input_schema, read_media_input_schema, read_segments_input_schema
from .sources import MAX_SUBTITLE_BYTES, MediaSources
from .subtitles import parse_subtitles


_SCHEMAS = {"read_media": read_media_input_schema(), "read_segments": read_segments_input_schema(),
            "extract_frames": extract_frames_input_schema()}
_INPUT_OPTIONS = ["-protocol_whitelist", "file,pipe", "-format_whitelist",
                  "mov,matroska,webm,wav,mp3,ogg,flac,aac,avi,aiff,asf,mpeg,mpegts"]
_STT_BLOCK_SECONDS = 120
_STT_MAX_BYTES = 8 * 1024 * 1024
_FRAME_MAX_HEIGHT = 4096


class _DeadlineContext:
    def __init__(self, context, expires_at: float, clock) -> None:
        self._context, self._expires_at, self._clock = context, expires_at, clock

    def __getattr__(self, name):
        return getattr(self._context, name)

    def is_cancelled(self) -> bool:
        return self._context.is_cancelled() or self._clock() >= self._expires_at


def _json_size(value: Any) -> int:
    return len(json.dumps(value, ensure_ascii=False, separators=(",", ":")).encode("utf-8"))


def _timestamp(value: float) -> str:
    milliseconds = round(value * 1000)
    return f"{milliseconds // 3600000:02}:{milliseconds // 60000 % 60:02}:{milliseconds // 1000 % 60:02}.{milliseconds % 1000:03}"


class MultimediaService:
    def __init__(self, project_root: Path, cache_root: Path, resolver: EngineeringScopeResolver,
                 transcribe_file: Callable[..., str], *, runtime: MediaRuntime | None = None,
                 cache: MaterialCache | None = None,
                 transcribe_local_file: Callable[..., str] | None = None,
                 model_image_max_bytes: int = MAX_TOOL_MODEL_ATTACHMENT_BYTES) -> None:
        self.runtime = runtime or MediaRuntime(project_root / "runtime" / "media")
        self.cache = cache or MaterialCache(cache_root)
        self.sources = MediaSources(resolver, self.runtime, project_root)
        self.transcribe_file = transcribe_file
        self._transcribe_local_file = transcribe_local_file
        self.model_image_max_bytes = min(model_image_max_bytes, MAX_TOOL_MODEL_ATTACHMENT_BYTES)

    def execute(self, operation: str, arguments: dict, context: ToolExecutionContext) -> dict | CapabilityHandlerResult:
        try:
            try:
                json.dumps(arguments, allow_nan=False)
            except (ValueError, TypeError) as exc:
                raise MediaToolError("invalid_arguments", "Media arguments must be finite, ordinary JSON values.") from exc
            Draft202012Validator(_SCHEMAS[operation]).validate(arguments)
            check_cancelled(context.is_cancelled)
            result = getattr(self, operation)(arguments, context)
            output = result.output if isinstance(result, CapabilityHandlerResult) else result
            if _json_size(output) > context.read_payload_budget_bytes():
                return {"status": "error", "code": "read_budget_exceeded",
                        "message": "Use a smaller media batch or a narrower time range within the host read budget."}
            return result
        except ValidationError:
            return {"status": "error", "code": "invalid_arguments", "message": "Arguments do not match the disclosed media tool contract."}
        except (MediaToolError, SpeechServiceError, HubRuntimeError) as exc:
            result = {"status": "error", "code": exc.code,
                      "message": str(exc) if isinstance(exc, MediaToolError) else "The existing source authorization or speech service rejected this operation."}
            return result
        except (OSError, ValueError, KeyError, TypeError, OverflowError):
            return {"status": "error", "code": "media_invalid", "message": "Material is unavailable, changed, or is not a supported bounded audio/video source."}

    def _probe(self, source: Path, context) -> dict:
        data = json.loads(self.runtime.run("ffprobe", ["-v", "error", *_INPUT_OPTIONS,
            "-show_format", "-show_streams", "-of", "json", str(source)], cancelled=context.is_cancelled))
        streams = data.get("streams", [])
        duration = float(data.get("format", {}).get("duration", 0))
        if not math.isfinite(duration) or duration <= 0 or duration > 24 * 3600:
            raise MediaToolError("media_duration_invalid", "Fixed reading material needs a finite positive duration no longer than 24 hours.")
        video = [item for item in streams if item.get("codec_type") == "video" and not item.get("disposition", {}).get("attached_pic")]
        audio = [item for item in streams if item.get("codec_type") == "audio"]
        if not video and not audio:
            raise MediaToolError("media_stream_unavailable", "The material has no supported audio or video track.")
        return {"duration_seconds": duration, "has_video": bool(video), "has_audio": bool(audio),
                "width": int(video[0].get("width") or 0) if video else None,
                "height": int(video[0].get("height") or 0) if video else None,
                "subtitle_streams": [{"index": item["index"], "codec": item.get("codec_name"),
                    "language": item.get("tags", {}).get("language", "")}
                    for item in streams if item.get("codec_type") == "subtitle"]}

    def _establish(self, arguments: dict, context) -> tuple[str, Path]:
        self.runtime.ensure()
        reference, path = self.cache.new()
        try:
            info = self.sources.materialize(arguments["source"], path / "source.media", context)
            record = {"material_ref": reference, "scope": caller_scope(context), "source": info,
                      "segments": [], "warnings": [], "frames": {}, "transcription_ranges": []}
            language = arguments.get("language", "zh")
            if info["kind"] == "public_platform":
                metadata = info["platform_metadata"]
                record["media"] = self._platform_probe(metadata)
                try:
                    caption = self.sources.platform_caption(metadata, language, path / "captions.txt", context)
                    if caption:
                        record["segments"] = caption
                except MediaToolError as exc:
                    if exc.code == "cancelled":
                        raise
                    record["warnings"].append(exc.code)
                if not info["javascript_runtime_available"]:
                    record["warnings"].append("platform_javascript_runtime_unavailable")
            else:
                record["media"] = self._probe(path / "source.media", context)
            if "subtitle_source" in arguments:
                self.sources.materialize(arguments["subtitle_source"], path / "provided-captions.txt", context,
                                         maximum=MAX_SUBTITLE_BYTES, platform=False)
                record["segments"] = parse_subtitles((path / "provided-captions.txt").read_bytes(), origin="provided_subtitle")
            if not record["segments"] and info["kind"] != "public_platform":
                self._embedded_captions(path, record, language, context)
            record["text_source"] = "subtitles" if record["segments"] else "unavailable"
            for segment in record["segments"]:
                self._reference_segment(reference, segment)
            self.cache.establish(path, record)
            return reference, path
        except BaseException:
            self.cache.discard(path)
            raise

    @staticmethod
    def _platform_probe(metadata: dict) -> dict:
        duration = float(metadata.get("duration") or 0)
        if not math.isfinite(duration) or not 0 < duration <= 24 * 3600:
            raise MediaToolError("media_duration_invalid", "Platform did not provide a finite fixed media duration.")
        formats = metadata.get("formats", [])
        return {"duration_seconds": duration,
                "has_video": any(item.get("vcodec") not in {None, "none"} for item in formats),
                "has_audio": any(item.get("acodec") not in {None, "none"} for item in formats),
                "width": metadata.get("width"), "height": metadata.get("height"), "subtitle_streams": []}

    def _embedded_captions(self, path: Path, record: dict, language: str, context) -> None:
        streams = sorted(record["media"]["subtitle_streams"],
                         key=lambda item: not item["language"].startswith(language))
        for stream in streams:
            if stream["codec"] not in {"subrip", "webvtt", "ass", "ssa", "mov_text", "text"}:
                continue
            try:
                raw = self.runtime.run("ffmpeg", ["-nostdin", "-v", "error", *_INPUT_OPTIONS,
                    "-i", str(path / "source.media"), "-map", f"0:{stream['index']}",
                    "-f", "webvtt", "pipe:1"], cancelled=context.is_cancelled, max_output=MAX_SUBTITLE_BYTES)
                segments = parse_subtitles(raw, origin="embedded_subtitle")
                if segments:
                    record["segments"] = segments
                    return
            except MediaToolError as exc:
                if exc.code == "cancelled":
                    raise
                record["warnings"].append(exc.code)

    @staticmethod
    def _reference_segment(reference: str, segment: dict) -> None:
        identity = json.dumps(segment, ensure_ascii=False, sort_keys=True, separators=(",", ":")).encode()
        segment["segment_ref"] = f"{reference}:segment:{hashlib.sha256(identity).hexdigest()[:24]}"
        segment["position"] = f"{_timestamp(segment['start_seconds'])}-{_timestamp(segment['end_seconds'])}"

    def _local_media(self, path: Path, record: dict, context, *, video: bool = False) -> Path:
        filename = "platform-video.media" if video else "source.media"
        target = path / filename
        if not target.is_file():
            metadata = record["source"].get("platform_metadata")
            if metadata is None:
                raise MediaToolError("material_unavailable", "The temporary media source is no longer available.")
            self.sources.platform_media(metadata, target, context, video=video)
        return target

    def _transcribe(self, path: Path, record: dict, arguments: dict, context) -> None:
        transcribe = self.transcribe_file
        # Source identity comes from the existing tool authorization and cache
        # owner, never from a model argument or the spelling of a source path.
        if context.source.adapter == NATIVE_RUNTIME_ADAPTER and context.source.module_id == NATIVE_CONNECTOR_ID:
            transcribe = self._transcribe_local_file
            if transcribe is None:
                raise SpeechServiceError("speech.local_transcription_unavailable")
        duration = record["media"]["duration_seconds"]
        start = float(arguments.get("start_seconds", 0))
        stop = min(duration, start + float(arguments.get("max_audio_seconds", 600)))
        if not math.isfinite(start) or start >= duration:
            raise MediaToolError("media_range_invalid", "The requested transcription start is outside the material.")
        local = self._local_media(path, record, context)
        deadline = time.monotonic() + 540
        while start < stop:
            check_cancelled(context.is_cancelled)
            if self.cache.clock() >= record["expires_at"]:
                raise MediaToolError("material_expired", "The fixed material cache deadline elapsed during transcription.")
            if time.monotonic() > deadline:
                record["warnings"].append("transcription_batch_time_limit")
                break
            end = min(stop, start + _STT_BLOCK_SECONDS)
            if any(left <= start and right >= end for left, right in record["transcription_ranges"]):
                start = end
                continue
            block = path / "stt-block.wav"
            try:
                self.runtime.run("ffmpeg", ["-nostdin", "-v", "error", "-y", *_INPUT_OPTIONS,
                    "-ss", str(start), "-i", str(local), "-t", str(end - start),
                    "-map", "0:a:0", "-vn", "-ac", "1", "-ar", "16000", "-c:a", "pcm_s16le",
                    "-f", "wav", str(block)], cancelled=context.is_cancelled)
                if not 44 < block.stat().st_size <= _STT_MAX_BYTES:
                    raise MediaToolError("speech_block_invalid", "Decoded PCM block does not satisfy the existing 8 MiB speech contract.")
                text = transcribe(block, cancellation_check=context.is_cancelled)
                if not isinstance(text, str):
                    raise MediaToolError("speech_result_invalid", "The existing speech service did not return text.")
                segment = {"start_seconds": start, "end_seconds": end, "text": text.strip(),
                           "origin": "builtin_stt", "timing_precision": "audio_block",
                           "timing_notice": "The existing STT returns plain text. These are decoded block bounds, not sentence or word timestamps."}
                self._reference_segment(record["material_ref"], segment)
                record["segments"].append(segment)
                record["segments"].sort(key=lambda item: (item["start_seconds"], item["end_seconds"]))
                record["transcription_ranges"].append([start, end])
                record["text_source"] = "builtin_stt"
                # Preserve completed evidence even if a later block fails or cancels.
                self.cache.save(path, record)
            finally:
                block.unlink(missing_ok=True)
            start = end

    def _receipt(self, record: dict) -> dict:
        media = {key: value for key, value in record["media"].items() if key != "subtitle_streams"}
        ranges = sorted(record["transcription_ranges"])
        covered = 0.0
        for left, right in ranges:
            if left > covered + 0.001:
                break
            covered = max(covered, right)
        subtitles = record["text_source"] == "subtitles"
        complete = covered >= media["duration_seconds"] - 0.001
        return {"status": "ready", "material_ref": record["material_ref"],
                "source": {key: value for key, value in record["source"].items() if key != "platform_metadata"},
                "media": media, "text_source": record["text_source"],
                "segment_count": len(record["segments"]), "text_complete": None if subtitles else complete,
                "coverage_notice": "Caption file loaded; caption completeness and unspoken/visual content are not established." if subtitles else "STT coverage is decoded block coverage, not a guarantee of recognition accuracy.",
                "subtitle_time_extent": [min(item["start_seconds"] for item in record["segments"]), max(item["end_seconds"] for item in record["segments"])] if subtitles else None,
                "transcription_ranges": ranges,
                "next_start_seconds": None if subtitles or complete or not media["has_audio"] else covered,
                "expires_at": datetime.fromtimestamp(record["expires_at"], timezone.utc).isoformat(),
                "cache_ttl_seconds": 600, "reads_renew_expiry": False,
                "visual_reading": "frame_attachments_available" if media["has_video"] else "not_applicable",
                "warnings": list(dict.fromkeys(record["warnings"]))}

    def read_media(self, arguments: dict, context) -> dict:
        if "source" in arguments:
            reference, _ = self._establish(arguments, context)
        else:
            reference = arguments["material_ref"]
            if "subtitle_source" in arguments:
                raise MediaToolError("invalid_arguments", "Subtitle inputs are fixed when establishing a new material.")
        with self.cache.open(reference, context) as (path, record):
            context = _DeadlineContext(context, record["expires_at"], self.cache.clock)
            if record["text_source"] != "subtitles" and record["media"]["has_audio"] and arguments.get("transcribe_if_needed", True):
                try:
                    self._transcribe(path, record, arguments, context)
                except (MediaToolError, SpeechServiceError) as exc:
                    if exc.code in {"cancelled", "material_expired"}:
                        raise
                    record["warnings"].append(exc.code)
                    result = self._receipt(record)
                    result.update(status="partial", code=exc.code)
                    return result
            result = self._receipt(record)
            if record["media"]["has_video"]:
                result["visual_notice"] = "Use extract_frames only for needed visual evidence. Text and frame references alone do not establish visual understanding."
            if not record["segments"]:
                result["status"] = "partial"
                result["code"] = "text_unavailable"
            return result

    def read_segments(self, arguments: dict, context) -> dict:
        ranges = [(float(item["start_seconds"]), float(item["end_seconds"])) for item in arguments.get("ranges", [])]
        if any(not math.isfinite(left) or not math.isfinite(right) or left >= right for left, right in ranges):
            raise MediaToolError("media_range_invalid", "Each requested range needs finite start < end.")
        with self.cache.open(arguments["material_ref"], context) as (_, record):
            context = _DeadlineContext(context, record["expires_at"], self.cache.clock)
            references = arguments.get("segment_refs")
            known = {item["segment_ref"] for item in record["segments"]}
            if references is not None and not set(references) <= known:
                raise MediaToolError("segment_reference_invalid", "Use known segment references from this exact material, not a different or expired source.")
            selected = [item for item in record["segments"] if item["segment_ref"] in references] if references is not None else [item for item in record["segments"] if any(item["end_seconds"] > left and item["start_seconds"] < right for left, right in ranges)]
            fingerprint = hashlib.sha256(json.dumps([record["material_ref"], references if references is not None else ranges, selected],
                sort_keys=True, ensure_ascii=False, separators=(",", ":")).encode()).hexdigest()[:16]
            if "cursor" in arguments:
                claimed, index, offset = arguments["cursor"].split(":")
                if claimed != fingerprint:
                    raise MediaToolError("media_cursor_invalid", "Cursor no longer matches these exact ranges/references and source segments; restart this read.")
                index, offset = int(index), int(offset)
            else:
                index, offset = 0, 0
            if index > len(selected) or index == len(selected) and offset or index < len(selected) and offset > len(selected[index]["text"]):
                raise MediaToolError("media_cursor_invalid", "Cursor is outside the selected source segments.")
            result = {"status": "partial", "material_ref": record["material_ref"], "segments": [],
                      "selected_segment_count": len(selected), "next_cursor": None,
                      "text_source": record["text_source"], "range_boundary": "overlapping source cues or blocks; no invented alignment"}
            budget = context.read_payload_budget_bytes()
            limit = arguments.get("max_segments", 40)
            while index < len(selected) and len(result["segments"]) < limit:
                check_cancelled(context.is_cancelled)
                segment = selected[index]
                remaining = segment["text"][offset:]
                low, high = 0, len(remaining)
                # Fit Unicode codepoint slices without exceeding the actual host byte budget.
                while low < high:
                    middle = (low + high + 1) // 2
                    piece = {**{key: value for key, value in segment.items() if key != "text"},
                             "text": remaining[:middle], "text_start": offset, "text_end": offset + middle}
                    candidate = {**result, "segments": [*result["segments"], piece], "next_cursor": f"{fingerprint}:{index}:{offset + middle}"}
                    if _json_size(candidate) <= budget:
                        low = middle
                    else:
                        high = middle - 1
                if low == 0 and remaining:
                    break
                result["segments"].append({**{key: value for key, value in segment.items() if key != "text"},
                    "text": remaining[:low], "text_start": offset, "text_end": offset + low})
                offset += low
                if offset < len(segment["text"]):
                    break
                index, offset = index + 1, 0
            result["next_cursor"] = f"{fingerprint}:{index}:{offset}" if index < len(selected) else None
            if result["next_cursor"] is None:
                result["status"] = "ready"
            elif not result["segments"]:
                raise MediaToolError("read_budget_exceeded", "The host read budget cannot fit even one source codepoint with provenance.")
            return result

    def _frame_info(self, output: Path, *, width: int) -> tuple[int, int, int, str]:
        EngineeringScopeResolver._validate_existing_chain(output, self.cache.root)
        info = output.stat(follow_symlinks=False)
        if not stat.S_ISREG(info.st_mode) or not 24 <= info.st_size <= self.model_image_max_bytes:
            raise MediaToolError("frame_invalid", "Frame extraction did not produce a bounded PNG.")
        with output.open("rb") as stream:
            data = stream.read(info.st_size + 1)
        if len(data) != info.st_size or data[:16] != b"\x89PNG\r\n\x1a\n\x00\x00\x00\rIHDR":
            raise MediaToolError("frame_invalid", "Frame extraction did not produce a bounded PNG.")
        actual_width, actual_height = struct.unpack(">II", data[16:24])
        if not (0 < actual_width <= width and 0 < actual_height <= _FRAME_MAX_HEIGHT):
            raise MediaToolError("frame_invalid", "The decoded frame exceeds the bounded image dimensions.")
        return actual_width, actual_height, info.st_size, hashlib.sha256(data).hexdigest()

    def extract_frames(self, arguments: dict, context) -> CapabilityHandlerResult:
        times = [float(item) for item in arguments["times_seconds"]]
        with self.cache.open(arguments["material_ref"], context) as (path, record):
            context = _DeadlineContext(context, record["expires_at"], self.cache.clock)
            if not record["media"]["has_video"]:
                raise MediaToolError("video_stream_unavailable", "This material has no video track.")
            if any(not math.isfinite(item) or not 0 <= item < record["media"]["duration_seconds"] for item in times):
                raise MediaToolError("media_range_invalid", "Frame timestamps must be inside the fixed material duration.")
            local = self._local_media(path, record, context, video=record["source"]["kind"] == "public_platform")
            receipt = {"material_ref": record["material_ref"], "visual_reading": "frame_attachments_prepared",
                       "reads_renew_expiry": False}
            result: dict[str, Any] = {}
            frames: list[dict[str, Any]] = []
            attachments: list[ToolModelAttachment] = []
            total_bytes = 0
            width = arguments.get("max_width", 1280)
            budget = context.read_payload_budget_bytes()
            for index, timestamp in enumerate(times):
                check_cancelled(context.is_cancelled)
                if len(attachments) >= MAX_TOOL_MODEL_ATTACHMENTS:
                    break
                key = hashlib.sha256(f"{timestamp.hex()}:{width}".encode()).hexdigest()[:24]
                output = path / f"frame-{key}.png"
                if key not in record["frames"] or not output.is_file():
                    EngineeringScopeResolver._validate_existing_chain(output, self.cache.root)
                    try:
                        self.runtime.run("ffmpeg", ["-nostdin", "-v", "error", "-y", *_INPUT_OPTIONS,
                            "-ss", str(timestamp), "-i", str(local), "-map", "0:V:0", "-frames:v", "1",
                            "-vf", f"scale=min({width}\\,iw):-2", "-f", "image2", str(output)], cancelled=context.is_cancelled)
                        actual_width, actual_height, size, digest = self._frame_info(output, width=width)
                        record["frames"][key] = {"frame_ref": f"{record['material_ref']}:frame:{key}",
                            "requested_seconds": timestamp, "position": _timestamp(timestamp), "timing_precision": "requested_seek",
                            "width": actual_width, "height": actual_height, "mime_type": "image/png",
                            "size_bytes": size, "sha256": digest}
                    except BaseException:
                        output.unlink(missing_ok=True)
                        raise
                else:
                    frame = record["frames"][key]
                    if self._frame_info(output, width=width) != (frame["width"], frame["height"], frame["size_bytes"], frame["sha256"]):
                        raise MediaToolError("frame_invalid", "The cached frame does not match its recorded PNG.")
                check_cancelled(context.is_cancelled)
                frame = record["frames"][key]
                candidate = {**receipt, "status": "ready", "frames": [*frames, frame]}
                if index + 1 < len(times):
                    candidate.update(status="partial", remaining_times_seconds=times[index + 1:])
                if total_bytes + frame["size_bytes"] > MAX_TOOL_MODEL_BATCH_BYTES or _json_size(candidate) > budget:
                    if not attachments:
                        raise MediaToolError("read_budget_exceeded", "The host read budget cannot fit one frame reference with provenance.")
                    break
                ref = frame["frame_ref"]
                attachments.append(ToolModelAttachment(
                    attachment=AttachmentReference(
                        attachment_id=f"att_{hashlib.sha256(ref.encode()).hexdigest()[:32]}",
                        media_type=AttachmentMediaType.IMAGE,
                        filename=f"frame-{key}.png",
                        mime_type="image/png",
                        size_bytes=frame["size_bytes"],
                        locators=[AttachmentLocator(kind=AttachmentLocatorKind.LOCAL_PATH, value=str(output), temporary=True)],
                    ),
                    description=f"Video frame at requested seek {frame['position']} ({ref})",
                    expires_at_unix_ms=int(record["expires_at"] * 1000),
                ))
                total_bytes += frame["size_bytes"]
                frames.append(frame)
                result = candidate
            return CapabilityHandlerResult(output=result, model_attachments=tuple(attachments))
