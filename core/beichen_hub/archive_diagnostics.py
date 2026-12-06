from __future__ import annotations


# Safe to use in result projections without importing the engineering provider.
MAX_ZIP_ENTRIES = 4096
ZIP_DIAGNOSTIC_STAGES = frozenset({"container", "metadata", "member"})
ZIP_DIAGNOSTIC_REASONS = frozenset({
    "invalid_zip",
    "unsupported_archive_format",
    "archive_io_error",
    "filename_encoding_invalid",
    "unsupported_zip_version",
    "container_size_limit",
    "entry_count_limit",
    "expanded_size_limit",
    "member_size_limit",
    "compression_ratio_limit",
    "empty_member_path",
    "member_path_nul",
    "absolute_member_path",
    "member_stream_or_drive",
    "parent_traversal",
    "windows_reserved_name",
    "windows_trailing_dot_or_space",
    "windows_invalid_character",
    "duplicate_member_path",
    "duplicate_member_header",
    "member_path_prefix_conflict",
    "encrypted_member",
    "linked_member",
    "unsupported_compression",
    "unsupported_member_feature",
    "invalid_member_data",
    "crc_mismatch",
    "text_encoding_invalid",
    "text_line_limit",
    "member_not_found",
    "member_size_mismatch",
})


def safe_zip_error_details(details: object) -> dict[str, str | int]:
    if not isinstance(details, dict):
        return {}
    stage = details.get("archive_stage")
    reason = details.get("archive_reason")
    if (
        not isinstance(stage, str)
        or stage not in ZIP_DIAGNOSTIC_STAGES
        or not isinstance(reason, str)
        or reason not in ZIP_DIAGNOSTIC_REASONS
    ):
        return {}
    result: dict[str, str | int] = {"archive_stage": stage, "archive_reason": reason}
    index = details.get("member_index")
    if stage != "container" and type(index) is int and 1 <= index <= MAX_ZIP_ENTRIES:
        result["member_index"] = index
    return result
