//! Bounded media metadata probes for resource item technical facts.
//!
//! Probes read only container/header prefixes. They never decode payloads,
//! extract archives, launch binaries, or follow links from untrusted sources.

use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

use yichen_contracts::ResourceManagerTechnicalFacet;

const MAX_IMAGE_HEADER_BYTES: usize = 64 * 1_024;
const MAX_MP3_TAG_BYTES: usize = 512 * 1_024;
const MAX_MP3_AUDIO_SCAN_BYTES: usize = 64 * 1_024;
const MAX_MP4_METADATA_READ_BYTES: usize = 4 * 1_024 * 1_024;
const MAX_MP4_BOXES: usize = 4_096;
const MAX_WAV_HEADER_BYTES: usize = 4_096;
const MAX_FLAC_HEADER_BYTES: usize = 4_096;

#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct TechnicalFacetProbeResult {
    pub facets: Vec<ResourceManagerTechnicalFacet>,
    pub complete: bool,
}

impl TechnicalFacetProbeResult {
    pub(crate) fn no_probe() -> Self {
        Self {
            facets: Vec::new(),
            complete: true,
        }
    }

    fn complete(facets: Vec<ResourceManagerTechnicalFacet>) -> Self {
        Self {
            facets,
            complete: true,
        }
    }
}

#[must_use]
pub(crate) fn probe_resource_item_technical_facets(
    path: &Path,
    extension: Option<&str>,
    file_size: u64,
) -> TechnicalFacetProbeResult {
    let Some(extension) = extension else {
        return TechnicalFacetProbeResult::no_probe();
    };
    match extension {
        "png" => probe_png(path),
        "jpg" | "jpeg" => probe_jpeg(path),
        "gif" => probe_gif(path),
        "webp" => probe_webp(path),
        "bmp" => probe_bmp(path),
        "wav" => probe_wav(path, file_size),
        "flac" => probe_flac(path, file_size),
        "mp3" => probe_mp3(path, file_size),
        "m4a" | "m4v" | "mov" | "mp4" => probe_mp4(path, file_size),
        _ => TechnicalFacetProbeResult::no_probe(),
    }
}

fn probe_png(path: &Path) -> TechnicalFacetProbeResult {
    let Some(bytes) = read_prefix(path, 26) else {
        return TechnicalFacetProbeResult::default();
    };
    if bytes.len() < 26 || bytes[..8] != [0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a] {
        return TechnicalFacetProbeResult::default();
    }
    if &bytes[12..16] != b"IHDR" {
        return TechnicalFacetProbeResult::default();
    }
    let Some(width) = be_u32(&bytes[16..20]) else {
        return TechnicalFacetProbeResult::default();
    };
    let Some(height) = be_u32(&bytes[20..24]) else {
        return TechnicalFacetProbeResult::default();
    };
    if width == 0 || height == 0 {
        return TechnicalFacetProbeResult::default();
    }
    let bit_depth = bytes[24];
    let color_type = bytes[25];
    let has_alpha = matches!(color_type, 4 | 6);
    let color_space = match color_type {
        0 => Some("gray"),
        2 => Some("rgb"),
        3 => Some("palette"),
        4 => Some("gray_alpha"),
        6 => Some("rgba"),
        _ => None,
    }
    .map(str::to_owned);
    TechnicalFacetProbeResult::complete(vec![ResourceManagerTechnicalFacet::Image {
        width_px: width,
        height_px: height,
        bit_depth: Some(u16::from(bit_depth)).filter(|value| *value > 0),
        color_space,
        has_alpha: Some(has_alpha),
        frame_count: None,
    }])
}

fn probe_jpeg(path: &Path) -> TechnicalFacetProbeResult {
    let Some(bytes) = read_prefix(path, MAX_IMAGE_HEADER_BYTES) else {
        return TechnicalFacetProbeResult::default();
    };
    if bytes.len() < 4 || bytes[..2] != [0xff, 0xd8] {
        return TechnicalFacetProbeResult::default();
    }
    let mut offset = 2_usize;
    while offset + 4 <= bytes.len() {
        if bytes[offset] != 0xff {
            offset += 1;
            continue;
        }
        let marker = bytes[offset + 1];
        if matches!(marker, 0xd8 | 0xd9 | 0x01) || (0xd0..=0xd7).contains(&marker) {
            offset += 2;
            continue;
        }
        if offset + 4 > bytes.len() {
            break;
        }
        let Some(segment_length_bytes) = be_u16(&bytes[offset + 2..offset + 4]) else {
            return TechnicalFacetProbeResult::default();
        };
        let segment_length = usize::from(segment_length_bytes);
        if segment_length < 2 {
            return TechnicalFacetProbeResult::default();
        }
        if matches!(
            marker,
            0xc0 | 0xc1
                | 0xc2
                | 0xc3
                | 0xc5
                | 0xc6
                | 0xc7
                | 0xc9
                | 0xca
                | 0xcb
                | 0xcd
                | 0xce
                | 0xcf
        ) && segment_length >= 7
            && offset + 4 + 7 <= bytes.len()
        {
            let precision = bytes[offset + 4];
            let Some(height) = be_u16(&bytes[offset + 5..offset + 7]) else {
                return TechnicalFacetProbeResult::default();
            };
            let Some(width) = be_u16(&bytes[offset + 7..offset + 9]) else {
                return TechnicalFacetProbeResult::default();
            };
            let components = bytes[offset + 9];
            if width == 0 || height == 0 {
                return TechnicalFacetProbeResult::default();
            }
            let color_space = match components {
                1 => Some("gray"),
                3 => Some("ycbcr"),
                4 => Some("cmyk"),
                _ => None,
            }
            .map(str::to_owned);
            return TechnicalFacetProbeResult::complete(vec![
                ResourceManagerTechnicalFacet::Image {
                    width_px: u32::from(width),
                    height_px: u32::from(height),
                    bit_depth: Some(u16::from(precision)).filter(|value| *value > 0),
                    color_space,
                    has_alpha: Some(false),
                    frame_count: None,
                },
            ]);
        }
        offset = offset.saturating_add(2 + segment_length);
    }
    TechnicalFacetProbeResult::default()
}

fn probe_gif(path: &Path) -> TechnicalFacetProbeResult {
    let Some(bytes) = read_prefix(path, MAX_IMAGE_HEADER_BYTES) else {
        return TechnicalFacetProbeResult::default();
    };
    if bytes.len() < 13 || !bytes.starts_with(b"GIF87a") && !bytes.starts_with(b"GIF89a") {
        return TechnicalFacetProbeResult::default();
    }
    let Some(width) = le_u16(&bytes[6..8]) else {
        return TechnicalFacetProbeResult::default();
    };
    let Some(height) = le_u16(&bytes[8..10]) else {
        return TechnicalFacetProbeResult::default();
    };
    if width == 0 || height == 0 {
        return TechnicalFacetProbeResult::default();
    }
    let color_resolution = ((bytes[10] >> 4) & 0x07).saturating_add(1);
    TechnicalFacetProbeResult::complete(vec![ResourceManagerTechnicalFacet::Image {
        width_px: u32::from(width),
        height_px: u32::from(height),
        bit_depth: Some(u16::from(color_resolution)),
        color_space: Some("palette".to_owned()),
        has_alpha: None,
        frame_count: None,
    }])
}

fn probe_webp(path: &Path) -> TechnicalFacetProbeResult {
    let Some(bytes) = read_prefix(path, MAX_IMAGE_HEADER_BYTES) else {
        return TechnicalFacetProbeResult::default();
    };
    if bytes.len() < 20 || &bytes[..4] != b"RIFF" || &bytes[8..12] != b"WEBP" {
        return TechnicalFacetProbeResult::default();
    }
    let chunk_kind = &bytes[12..16];
    if chunk_kind == b"VP8X" && bytes.len() >= 30 {
        let width_minus_one =
            u32::from(bytes[24]) | (u32::from(bytes[25]) << 8) | (u32::from(bytes[26]) << 16);
        let height_minus_one =
            u32::from(bytes[27]) | (u32::from(bytes[28]) << 8) | (u32::from(bytes[29]) << 16);
        let width = width_minus_one.saturating_add(1);
        let height = height_minus_one.saturating_add(1);
        if width == 0 || height == 0 {
            return TechnicalFacetProbeResult::default();
        }
        let has_alpha = bytes[20] & 0x10 != 0;
        let frame_count = if bytes[20] & 0x20 != 0 { None } else { Some(1) };
        return TechnicalFacetProbeResult::complete(vec![ResourceManagerTechnicalFacet::Image {
            width_px: width,
            height_px: height,
            bit_depth: None,
            color_space: None,
            has_alpha: Some(has_alpha),
            frame_count,
        }]);
    }
    if chunk_kind == b"VP8L" && bytes.len() >= 25 && bytes[20] == 0x2f {
        let packed = u32::from(bytes[21])
            | (u32::from(bytes[22]) << 8)
            | (u32::from(bytes[23]) << 16)
            | (u32::from(bytes[24]) << 24);
        let width = (packed & 0x3fff).saturating_add(1);
        let height = ((packed >> 14) & 0x3fff).saturating_add(1);
        if width == 0 || height == 0 {
            return TechnicalFacetProbeResult::default();
        }
        return TechnicalFacetProbeResult::complete(vec![ResourceManagerTechnicalFacet::Image {
            width_px: width,
            height_px: height,
            bit_depth: None,
            color_space: None,
            has_alpha: None,
            frame_count: Some(1),
        }]);
    }
    TechnicalFacetProbeResult::default()
}

fn probe_bmp(path: &Path) -> TechnicalFacetProbeResult {
    let Some(bytes) = read_prefix(path, 30) else {
        return TechnicalFacetProbeResult::default();
    };
    if bytes.len() < 26 || &bytes[..2] != b"BM" {
        return TechnicalFacetProbeResult::default();
    }
    let Some(width_i32_bytes) = <[u8; 4]>::try_from(&bytes[18..22]).ok() else {
        return TechnicalFacetProbeResult::default();
    };
    let Some(height_i32_bytes) = <[u8; 4]>::try_from(&bytes[22..26]).ok() else {
        return TechnicalFacetProbeResult::default();
    };
    let width_i32 = i32::from_le_bytes(width_i32_bytes);
    let height_i32 = i32::from_le_bytes(height_i32_bytes);
    let width = width_i32.unsigned_abs();
    let height = height_i32.unsigned_abs();
    if width == 0 || height == 0 {
        return TechnicalFacetProbeResult::default();
    }
    let Some(bit_count) = le_u16(&bytes[28..30]) else {
        return TechnicalFacetProbeResult::default();
    };
    let has_alpha = (bit_count == 32).then_some(true);
    TechnicalFacetProbeResult::complete(vec![ResourceManagerTechnicalFacet::Image {
        width_px: width,
        height_px: height,
        bit_depth: Some(bit_count).filter(|value| *value > 0),
        color_space: None,
        has_alpha,
        frame_count: Some(1),
    }])
}

fn probe_wav(path: &Path, file_size: u64) -> TechnicalFacetProbeResult {
    let Some(bytes) = read_prefix(path, MAX_WAV_HEADER_BYTES) else {
        return TechnicalFacetProbeResult::default();
    };
    if bytes.len() < 44 || &bytes[..4] != b"RIFF" || &bytes[8..12] != b"WAVE" {
        return TechnicalFacetProbeResult::default();
    }
    let mut offset = 12_usize;
    let mut audio_format = None;
    let mut channels = None;
    let mut sample_rate_hz = None;
    let mut byte_rate = None;
    let mut bits_per_sample = None;
    let mut data_size = None;
    while offset + 8 <= bytes.len() {
        let kind = &bytes[offset..offset + 4];
        let Some(size_u32) = le_u32(&bytes[offset + 4..offset + 8]) else {
            return TechnicalFacetProbeResult::default();
        };
        let Ok(size) = usize::try_from(size_u32) else {
            return TechnicalFacetProbeResult::default();
        };
        let payload_start = offset + 8;
        if kind == b"fmt " && payload_start + 16 <= bytes.len() {
            let Some(format_value) = le_u16(&bytes[payload_start..payload_start + 2]) else {
                return TechnicalFacetProbeResult::default();
            };
            let Some(channel_count) = le_u16(&bytes[payload_start + 2..payload_start + 4]) else {
                return TechnicalFacetProbeResult::default();
            };
            let Some(rate) = le_u32(&bytes[payload_start + 4..payload_start + 8]) else {
                return TechnicalFacetProbeResult::default();
            };
            let Some(rate_bytes) = le_u32(&bytes[payload_start + 8..payload_start + 12]) else {
                return TechnicalFacetProbeResult::default();
            };
            let Some(depth) = le_u16(&bytes[payload_start + 14..payload_start + 16]) else {
                return TechnicalFacetProbeResult::default();
            };
            audio_format = Some(format_value);
            channels = Some(channel_count);
            sample_rate_hz = Some(rate);
            byte_rate = Some(rate_bytes);
            bits_per_sample = Some(depth);
        } else if kind == b"data" {
            let Some(data_size_u32) = le_u32(&bytes[offset + 4..offset + 8]) else {
                return TechnicalFacetProbeResult::default();
            };
            data_size = Some(u64::from(data_size_u32));
        }
        offset = payload_start.saturating_add(size);
        if size == 0 {
            break;
        }
    }
    let Some(sample_rate) = sample_rate_hz else {
        return TechnicalFacetProbeResult::default();
    };
    if sample_rate == 0 {
        return TechnicalFacetProbeResult::default();
    }
    let byte_rate = byte_rate.unwrap_or(0);
    let data_bytes = data_size
        .filter(|size| *size > 0)
        .unwrap_or(file_size.saturating_sub(u64::try_from(bytes.len()).unwrap_or_default()));
    let duration_ms = (byte_rate > 0)
        .then(|| {
            data_bytes
                .checked_mul(1_000)
                .and_then(|v| v.checked_div(u64::from(byte_rate)))
        })
        .flatten()
        .filter(|value| *value > 0);
    let codec = match audio_format {
        Some(1) => "pcm",
        Some(6) => "alaw",
        Some(7) => "mulaw",
        Some(0xfffe) => "extensible",
        _ => "unknown",
    };
    TechnicalFacetProbeResult::complete(vec![ResourceManagerTechnicalFacet::Audio {
        duration_ms,
        container: Some("wav".to_owned()),
        codec: Some(codec.to_owned()),
        sample_rate_hz: Some(sample_rate),
        bit_depth: bits_per_sample,
        channels,
        bitrate_bps: (byte_rate > 0).then(|| u64::from(byte_rate) * 8),
        lossless: Some(audio_format == Some(1)),
    }])
}

fn probe_flac(path: &Path, file_size: u64) -> TechnicalFacetProbeResult {
    let Some(bytes) = read_prefix(path, MAX_FLAC_HEADER_BYTES) else {
        return TechnicalFacetProbeResult::default();
    };
    if bytes.len() < 42 || &bytes[..4] != b"fLaC" {
        return TechnicalFacetProbeResult::default();
    }
    let block_length = usize::try_from(
        (u32::from(bytes[5]) << 16) | (u32::from(bytes[6]) << 8) | u32::from(bytes[7]),
    )
    .unwrap_or(0);
    if block_length < 34 || bytes.len() < 8 + block_length {
        return TechnicalFacetProbeResult::default();
    }
    let body = &bytes[8..8 + block_length];
    let sample_rate =
        (u32::from(body[10]) << 12) | (u32::from(body[11]) << 4) | (u32::from(body[12]) >> 4);
    let channels = u16::from(((body[12] >> 1) & 0x07) + 1);
    let bits_per_sample = u16::from(((body[12] & 0x01) << 4) | ((body[13] >> 4) + 1));
    let total_samples = (u64::from(body[13] & 0x0f) << 32)
        | (u64::from(body[14]) << 24)
        | (u64::from(body[15]) << 16)
        | (u64::from(body[16]) << 8)
        | u64::from(body[17]);
    if sample_rate == 0 {
        return TechnicalFacetProbeResult::default();
    }
    let duration_ms = (total_samples > 0)
        .then(|| {
            total_samples
                .checked_mul(1_000)
                .and_then(|v| v.checked_div(u64::from(sample_rate)))
        })
        .flatten()
        .filter(|value| *value > 0);
    let bitrate_bps = duration_ms
        .filter(|duration| *duration > 0)
        .and_then(|duration| {
            file_size
                .checked_mul(8_000)
                .and_then(|v| v.checked_div(duration))
        });
    TechnicalFacetProbeResult::complete(vec![ResourceManagerTechnicalFacet::Audio {
        duration_ms,
        container: Some("flac".to_owned()),
        codec: Some("flac".to_owned()),
        sample_rate_hz: Some(sample_rate).filter(|value| *value > 0),
        bit_depth: Some(bits_per_sample).filter(|value| *value > 0),
        channels: Some(channels).filter(|value| *value > 0),
        bitrate_bps,
        lossless: Some(true),
    }])
}

fn probe_mp3(path: &Path, file_size: u64) -> TechnicalFacetProbeResult {
    let parsed = File::open(path)
        .ok()
        .and_then(|mut file| parse_mp3(&mut file, file_size).ok());
    let Some(parsed) = parsed else {
        return TechnicalFacetProbeResult::default();
    };
    TechnicalFacetProbeResult {
        facets: vec![ResourceManagerTechnicalFacet::Audio {
            duration_ms: parsed.duration_ms,
            container: Some("mp3".to_owned()),
            codec: Some("mp3".to_owned()),
            sample_rate_hz: parsed.sample_rate_hz,
            bit_depth: None,
            channels: parsed.channels,
            bitrate_bps: parsed.bitrate_bps,
            lossless: Some(false),
        }],
        complete: parsed.complete,
    }
}

struct ParsedMp3 {
    duration_ms: Option<u64>,
    sample_rate_hz: Option<u32>,
    channels: Option<u16>,
    bitrate_bps: Option<u64>,
    complete: bool,
}

fn parse_mp3(file: &mut File, file_size: u64) -> Result<ParsedMp3, ()> {
    if file_size < 4 {
        return Err(());
    }
    let mut header = [0_u8; 10];
    file.read_exact(&mut header).map_err(|_| ())?;
    let mut audio_offset = 0_u64;
    let mut complete = true;
    if &header[..3] == b"ID3" {
        let tag_bytes = u64::from(synchsafe_u32(&header[6..10]).ok_or(())?);
        audio_offset = 10_u64.saturating_add(tag_bytes);
        if header[3] == 4 && header[5] & 0x10 != 0 {
            audio_offset = audio_offset.saturating_add(10);
        }
        complete &= tag_bytes <= u64::try_from(MAX_MP3_TAG_BYTES).unwrap_or(u64::MAX);
    }
    if audio_offset >= file_size {
        return Err(());
    }
    file.seek(SeekFrom::Start(audio_offset)).map_err(|_| ())?;
    let scan_len = usize::try_from((file_size - audio_offset).min(MAX_MP3_AUDIO_SCAN_BYTES as u64))
        .map_err(|_| ())?;
    let mut scan = vec![0_u8; scan_len];
    file.read_exact(&mut scan).map_err(|_| ())?;
    let (frame_offset, frame) = scan
        .windows(4)
        .enumerate()
        .find_map(|(offset, bytes)| parse_mpeg_audio_header(bytes).map(|frame| (offset, frame)))
        .ok_or(())?;
    let encoded_audio_bytes = file_size
        .saturating_sub(audio_offset.saturating_add(u64::try_from(frame_offset).map_err(|_| ())?));
    let xing_duration = xing_duration_ms(&scan, frame_offset, frame);
    let cbr_verified =
        xing_duration.is_none() && validate_consecutive_cbr_frames(&scan, frame_offset, frame, 3);
    let duration_ms = xing_duration.or_else(|| {
        cbr_verified
            .then(|| {
                encoded_audio_bytes
                    .checked_mul(8_000)?
                    .checked_div(frame.bitrate_bps)
            })
            .flatten()
    });
    let bitrate_bps = if cbr_verified {
        Some(frame.bitrate_bps)
    } else {
        duration_ms.and_then(|duration| {
            (duration > 0)
                .then(|| {
                    encoded_audio_bytes
                        .checked_mul(8_000)?
                        .checked_div(duration)
                })
                .flatten()
        })
    };
    complete &= xing_duration.is_some() || cbr_verified;
    Ok(ParsedMp3 {
        duration_ms: duration_ms.filter(|value| *value > 0),
        sample_rate_hz: Some(frame.sample_rate_hz),
        channels: Some(frame.channels),
        bitrate_bps,
        complete,
    })
}

#[derive(Clone, Copy)]
struct MpegAudioFrame {
    version: u8,
    bitrate_bps: u64,
    sample_rate_hz: u32,
    channels: u16,
    samples_per_frame: u64,
    padded: bool,
}

fn parse_mpeg_audio_header(bytes: &[u8]) -> Option<MpegAudioFrame> {
    if bytes.len() < 4 || bytes[0] != 0xff || bytes[1] & 0xe0 != 0xe0 {
        return None;
    }
    let version_bits = (bytes[1] >> 3) & 0x03;
    let version = match version_bits {
        0 => 25,
        2 => 2,
        3 => 1,
        _ => return None,
    };
    let layer_bits = (bytes[1] >> 1) & 0x03;
    if layer_bits != 1 {
        return None;
    }
    let bitrate_index = usize::from(bytes[2] >> 4);
    let sample_rate_index = usize::from((bytes[2] >> 2) & 0x03);
    if bitrate_index == 0 || bitrate_index == 15 || sample_rate_index == 3 {
        return None;
    }
    const MPEG1_LAYER3: [u16; 16] = [
        0, 32, 40, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320, 0,
    ];
    const MPEG2_LAYER3: [u16; 16] = [
        0, 8, 16, 24, 32, 40, 48, 56, 64, 80, 96, 112, 128, 144, 160, 0,
    ];
    const SAMPLE_RATES: [u32; 3] = [44_100, 48_000, 32_000];
    let bitrate_kbps = if version == 1 {
        MPEG1_LAYER3[bitrate_index]
    } else {
        MPEG2_LAYER3[bitrate_index]
    };
    let divisor = match version {
        1 => 1,
        2 => 2,
        _ => 4,
    };
    Some(MpegAudioFrame {
        version,
        bitrate_bps: u64::from(bitrate_kbps) * 1_000,
        sample_rate_hz: SAMPLE_RATES[sample_rate_index] / divisor,
        channels: if bytes[3] >> 6 == 3 { 1 } else { 2 },
        samples_per_frame: if version == 1 { 1_152 } else { 576 },
        padded: bytes[2] & 0x02 != 0,
    })
}

fn validate_consecutive_cbr_frames(
    bytes: &[u8],
    first_offset: usize,
    first: MpegAudioFrame,
    required_frames: usize,
) -> bool {
    let mut offset = first_offset;
    for _ in 0..required_frames {
        let Some(header) = bytes.get(offset..offset.saturating_add(4)) else {
            return false;
        };
        let Some(frame) = parse_mpeg_audio_header(header) else {
            return false;
        };
        if frame.version != first.version
            || frame.sample_rate_hz != first.sample_rate_hz
            || frame.bitrate_bps != first.bitrate_bps
        {
            return false;
        }
        let coefficient = if frame.version == 1 { 144_u64 } else { 72_u64 };
        let Some(frame_bytes) = coefficient
            .checked_mul(frame.bitrate_bps)
            .and_then(|value| value.checked_div(u64::from(frame.sample_rate_hz)))
            .and_then(|value| value.checked_add(u64::from(frame.padded)))
            .and_then(|value| usize::try_from(value).ok())
        else {
            return false;
        };
        if frame_bytes < 4 || offset.saturating_add(frame_bytes) > bytes.len() {
            return false;
        }
        offset = offset.saturating_add(frame_bytes);
    }
    true
}

fn xing_duration_ms(bytes: &[u8], frame_offset: usize, frame: MpegAudioFrame) -> Option<u64> {
    let side_info = match (frame.version, frame.channels) {
        (1, 1) => 17,
        (1, _) => 32,
        (_, 1) => 9,
        _ => 17,
    };
    let start = frame_offset.checked_add(4 + side_info)?;
    if bytes.get(start..start + 4)? != b"Xing" && bytes.get(start..start + 4)? != b"Info" {
        return None;
    }
    let flags = u32::from_be_bytes(bytes.get(start + 4..start + 8)?.try_into().ok()?);
    if flags & 0x01 == 0 {
        return None;
    }
    let frames = u32::from_be_bytes(bytes.get(start + 8..start + 12)?.try_into().ok()?);
    u64::from(frames)
        .checked_mul(frame.samples_per_frame)?
        .checked_mul(1_000)?
        .checked_div(u64::from(frame.sample_rate_hz))
}

fn synchsafe_u32(bytes: &[u8]) -> Option<u32> {
    if bytes.len() != 4 || bytes.iter().any(|value| value & 0x80 != 0) {
        return None;
    }
    Some(
        (u32::from(bytes[0]) << 21)
            | (u32::from(bytes[1]) << 14)
            | (u32::from(bytes[2]) << 7)
            | u32::from(bytes[3]),
    )
}

fn probe_mp4(path: &Path, file_size: u64) -> TechnicalFacetProbeResult {
    let parsed = File::open(path)
        .ok()
        .and_then(|mut file| parse_mp4(&mut file, file_size).ok());
    let Some(parsed) = parsed else {
        return TechnicalFacetProbeResult::default();
    };
    let facets = if parsed.video_codec.is_some() {
        vec![ResourceManagerTechnicalFacet::Video {
            duration_ms: parsed.duration_ms,
            width_px: parsed.width_px,
            height_px: parsed.height_px,
            container: Some(parsed.container.clone()),
            video_codec: parsed.video_codec.clone(),
            audio_codec: parsed.audio_codec.clone(),
            frame_rate_numerator: None,
            frame_rate_denominator: None,
            bitrate_bps: parsed.bitrate_bps,
            hdr: None,
        }]
    } else if parsed.audio_codec.is_some() {
        vec![ResourceManagerTechnicalFacet::Audio {
            duration_ms: parsed.duration_ms,
            container: Some(parsed.container.clone()),
            codec: parsed.audio_codec.clone(),
            sample_rate_hz: None,
            bit_depth: None,
            channels: None,
            bitrate_bps: parsed.bitrate_bps,
            lossless: None,
        }]
    } else {
        Vec::new()
    };
    TechnicalFacetProbeResult {
        facets,
        complete: parsed.complete,
    }
}

struct ParsedMp4 {
    duration_ms: Option<u64>,
    width_px: Option<u32>,
    height_px: Option<u32>,
    video_codec: Option<String>,
    audio_codec: Option<String>,
    bitrate_bps: Option<u64>,
    container: String,
    complete: bool,
}

#[derive(Clone, Copy)]
struct Mp4Box {
    kind: [u8; 4],
    payload_start: u64,
    end: u64,
}

struct Mp4Budget {
    remaining_read_bytes: usize,
    remaining_boxes: usize,
}

#[derive(Default)]
struct Mp4Track {
    handler: Option<[u8; 4]>,
    duration_ms: Option<u64>,
    width_px: Option<u32>,
    height_px: Option<u32>,
    codec: Option<String>,
}

fn parse_mp4(file: &mut File, file_size: u64) -> Result<ParsedMp4, ()> {
    let mut budget = Mp4Budget {
        remaining_read_bytes: MAX_MP4_METADATA_READ_BYTES,
        remaining_boxes: MAX_MP4_BOXES,
    };
    let top = list_mp4_boxes(file, 0, file_size, &mut budget)?;
    let mut duration_ms = None;
    let mut major_brand = None;
    let mut tracks = Vec::new();
    let mut found_moov = false;
    for atom in top {
        match &atom.kind {
            b"ftyp" => {
                let bytes = read_mp4_prefix(file, atom, 4, &mut budget)?;
                if bytes.len() == 4 {
                    major_brand = Some(fourcc(&bytes));
                }
            }
            b"moov" => {
                found_moov = true;
                let children = list_mp4_boxes(file, atom.payload_start, atom.end, &mut budget)?;
                for child in children {
                    match &child.kind {
                        b"mvhd" => duration_ms = parse_mp4_duration(file, child, &mut budget)?,
                        b"trak" => tracks.push(parse_mp4_track(file, child, &mut budget)?),
                        _ => {}
                    }
                }
            }
            _ => {}
        }
    }
    let video = tracks
        .iter()
        .find(|track| track.handler.as_ref() == Some(b"vide"));
    let audio = tracks
        .iter()
        .find(|track| track.handler.as_ref() == Some(b"soun"));
    duration_ms = duration_ms.or_else(|| tracks.iter().filter_map(|track| track.duration_ms).max());
    let bitrate_bps = duration_ms.and_then(|duration| {
        (duration > 0)
            .then(|| file_size.checked_mul(8_000)?.checked_div(duration))
            .flatten()
    });
    let container = if major_brand.as_deref() == Some("qt  ") {
        "mov"
    } else {
        "mp4"
    };
    Ok(ParsedMp4 {
        duration_ms,
        width_px: video.and_then(|track| track.width_px),
        height_px: video.and_then(|track| track.height_px),
        video_codec: video.and_then(|track| track.codec.clone()),
        audio_codec: audio.and_then(|track| track.codec.clone()),
        bitrate_bps,
        container: container.to_owned(),
        complete: found_moov && (video.is_some() || audio.is_some()),
    })
}

fn list_mp4_boxes(
    file: &mut File,
    mut position: u64,
    end: u64,
    budget: &mut Mp4Budget,
) -> Result<Vec<Mp4Box>, ()> {
    let mut boxes = Vec::new();
    while position.saturating_add(8) <= end {
        if budget.remaining_boxes == 0 {
            return Err(());
        }
        budget.remaining_boxes -= 1;
        let header = read_mp4_at(file, position, 8, budget)?;
        let size32 = u32::from_be_bytes(header[..4].try_into().map_err(|_| ())?);
        let kind = header[4..8].try_into().map_err(|_| ())?;
        let (header_size, size) = match size32 {
            0 => (8_u64, end.saturating_sub(position)),
            1 => {
                let extended = read_mp4_at(file, position + 8, 8, budget)?;
                (16, u64::from_be_bytes(extended.try_into().map_err(|_| ())?))
            }
            value => (8, u64::from(value)),
        };
        if size < header_size {
            return Err(());
        }
        let atom_end = position.checked_add(size).ok_or(())?;
        if atom_end > end || atom_end <= position {
            return Err(());
        }
        boxes.push(Mp4Box {
            kind,
            payload_start: position + header_size,
            end: atom_end,
        });
        position = atom_end;
    }
    Ok(boxes)
}

fn parse_mp4_track(file: &mut File, atom: Mp4Box, budget: &mut Mp4Budget) -> Result<Mp4Track, ()> {
    let mut track = Mp4Track::default();
    for child in list_mp4_boxes(file, atom.payload_start, atom.end, budget)? {
        match &child.kind {
            b"tkhd" => {
                let bytes = read_mp4_prefix(file, child, 96, budget)?;
                let version = *bytes.first().ok_or(())?;
                let offset = if version == 1 { 88 } else { 76 };
                if bytes.len() >= offset + 8 {
                    track.width_px = Some(
                        u32::from_be_bytes(bytes[offset..offset + 4].try_into().map_err(|_| ())?)
                            >> 16,
                    )
                    .filter(|value| *value > 0);
                    track.height_px = Some(
                        u32::from_be_bytes(
                            bytes[offset + 4..offset + 8].try_into().map_err(|_| ())?,
                        ) >> 16,
                    )
                    .filter(|value| *value > 0);
                }
            }
            b"mdia" => parse_mp4_media(file, child, budget, &mut track)?,
            _ => {}
        }
    }
    Ok(track)
}

fn parse_mp4_media(
    file: &mut File,
    atom: Mp4Box,
    budget: &mut Mp4Budget,
    track: &mut Mp4Track,
) -> Result<(), ()> {
    for child in list_mp4_boxes(file, atom.payload_start, atom.end, budget)? {
        match &child.kind {
            b"mdhd" => track.duration_ms = parse_mp4_duration(file, child, budget)?,
            b"hdlr" => {
                let bytes = read_mp4_prefix(file, child, 12, budget)?;
                if bytes.len() >= 12 {
                    track.handler = Some(bytes[8..12].try_into().map_err(|_| ())?);
                }
            }
            b"minf" => parse_mp4_media_info(file, child, budget, track)?,
            _ => {}
        }
    }
    Ok(())
}

fn parse_mp4_media_info(
    file: &mut File,
    atom: Mp4Box,
    budget: &mut Mp4Budget,
    track: &mut Mp4Track,
) -> Result<(), ()> {
    for child in list_mp4_boxes(file, atom.payload_start, atom.end, budget)? {
        if &child.kind != b"stbl" {
            continue;
        }
        for table in list_mp4_boxes(file, child.payload_start, child.end, budget)? {
            if &table.kind == b"stsd" {
                let bytes = read_mp4_prefix(file, table, 16, budget)?;
                if bytes.len() >= 16 {
                    track.codec = Some(codec_name(bytes[12..16].try_into().map_err(|_| ())?));
                }
            }
        }
    }
    Ok(())
}

fn parse_mp4_duration(
    file: &mut File,
    atom: Mp4Box,
    budget: &mut Mp4Budget,
) -> Result<Option<u64>, ()> {
    let bytes = read_mp4_prefix(file, atom, 40, budget)?;
    let version = *bytes.first().ok_or(())?;
    let (timescale, duration) = if version == 1 {
        if bytes.len() < 32 {
            return Ok(None);
        }
        (
            u32::from_be_bytes(bytes[20..24].try_into().map_err(|_| ())?),
            u64::from_be_bytes(bytes[24..32].try_into().map_err(|_| ())?),
        )
    } else {
        if bytes.len() < 20 {
            return Ok(None);
        }
        (
            u32::from_be_bytes(bytes[12..16].try_into().map_err(|_| ())?),
            u64::from(u32::from_be_bytes(
                bytes[16..20].try_into().map_err(|_| ())?,
            )),
        )
    };
    if timescale == 0 || duration == 0 || duration == u64::MAX {
        return Ok(None);
    }
    Ok(duration
        .checked_mul(1_000)
        .and_then(|value| value.checked_div(u64::from(timescale))))
}

fn read_mp4_prefix(
    file: &mut File,
    atom: Mp4Box,
    maximum: usize,
    budget: &mut Mp4Budget,
) -> Result<Vec<u8>, ()> {
    let length =
        usize::try_from((atom.end - atom.payload_start).min(maximum as u64)).map_err(|_| ())?;
    read_mp4_at(file, atom.payload_start, length, budget)
}

fn read_mp4_at(
    file: &mut File,
    position: u64,
    length: usize,
    budget: &mut Mp4Budget,
) -> Result<Vec<u8>, ()> {
    if length > budget.remaining_read_bytes {
        return Err(());
    }
    budget.remaining_read_bytes -= length;
    file.seek(SeekFrom::Start(position)).map_err(|_| ())?;
    let mut bytes = vec![0_u8; length];
    file.read_exact(&mut bytes).map_err(|_| ())?;
    Ok(bytes)
}

fn fourcc(value: &[u8]) -> String {
    value.iter().map(|byte| char::from(*byte)).collect()
}

fn codec_name(value: [u8; 4]) -> String {
    match &value {
        b"avc1" | b"avc3" => "h264".to_owned(),
        b"hvc1" | b"hev1" => "hevc".to_owned(),
        b"av01" => "av1".to_owned(),
        b"vp09" => "vp9".to_owned(),
        b"mp4a" => "aac".to_owned(),
        b"ac-3" => "ac3".to_owned(),
        b"ec-3" => "eac3".to_owned(),
        b"Opus" => "opus".to_owned(),
        _ => fourcc(&value),
    }
}

fn be_u16(bytes: &[u8]) -> Option<u16> {
    Some(u16::from_be_bytes(bytes.try_into().ok()?))
}

fn be_u32(bytes: &[u8]) -> Option<u32> {
    Some(u32::from_be_bytes(bytes.try_into().ok()?))
}

fn le_u16(bytes: &[u8]) -> Option<u16> {
    Some(u16::from_le_bytes(bytes.try_into().ok()?))
}

fn le_u32(bytes: &[u8]) -> Option<u32> {
    Some(u32::from_le_bytes(bytes.try_into().ok()?))
}

fn read_prefix(path: &Path, maximum: usize) -> Option<Vec<u8>> {
    let mut file = File::open(path).ok()?;
    let length = file.metadata().ok()?.len().min(maximum as u64);
    let mut bytes = vec![0_u8; usize::try_from(length).ok()?];
    file.read_exact(&mut bytes).ok()?;
    Some(bytes)
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::PathBuf;
    use std::time::{SystemTime, UNIX_EPOCH};

    use super::*;

    #[test]
    fn png_probe_reads_dimensions_and_alpha_without_decoding_pixels() {
        let root = fixture_root("png");
        fs::create_dir_all(&root).expect("fixture root");
        let path = root.join("cover.png");
        let mut bytes = vec![0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a];
        bytes.extend_from_slice(&13_u32.to_be_bytes());
        bytes.extend_from_slice(b"IHDR");
        bytes.extend_from_slice(&1_920_u32.to_be_bytes());
        bytes.extend_from_slice(&1_080_u32.to_be_bytes());
        bytes.extend_from_slice(&[8, 6, 0, 0, 0]);
        fs::write(&path, &bytes).expect("png fixture");

        let result = probe_resource_item_technical_facets(&path, Some("png"), bytes.len() as u64);
        assert!(result.complete);
        let ResourceManagerTechnicalFacet::Image {
            width_px,
            height_px,
            bit_depth,
            has_alpha,
            ..
        } = &result.facets[0]
        else {
            panic!("image facet");
        };
        assert_eq!(*width_px, 1_920);
        assert_eq!(*height_px, 1_080);
        assert_eq!(*bit_depth, Some(8));
        assert_eq!(*has_alpha, Some(true));
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn jpeg_probe_reads_sof_dimensions() {
        let root = fixture_root("jpeg");
        fs::create_dir_all(&root).expect("fixture root");
        let path = root.join("photo.jpg");
        let mut bytes = vec![0xff, 0xd8];
        bytes.extend_from_slice(&[0xff, 0xe0, 0x00, 0x04, 0x00, 0x00]);
        bytes.extend_from_slice(&[0xff, 0xc0, 0x00, 0x11, 0x08]);
        bytes.extend_from_slice(&(720_u16).to_be_bytes());
        bytes.extend_from_slice(&(1_280_u16).to_be_bytes());
        bytes.extend_from_slice(&[3, 1, 0x11, 0x00, 2, 0x11, 0x01, 3, 0x11, 0x01]);
        fs::write(&path, &bytes).expect("jpeg fixture");

        let result = probe_resource_item_technical_facets(&path, Some("jpg"), bytes.len() as u64);
        assert!(result.complete);
        let ResourceManagerTechnicalFacet::Image {
            width_px,
            height_px,
            bit_depth,
            color_space,
            ..
        } = &result.facets[0]
        else {
            panic!("image facet");
        };
        assert_eq!(*width_px, 1_280);
        assert_eq!(*height_px, 720);
        assert_eq!(*bit_depth, Some(8));
        assert_eq!(color_space.as_deref(), Some("ycbcr"));
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn wav_probe_reads_pcm_quality_facts() {
        let root = fixture_root("wav");
        fs::create_dir_all(&root).expect("fixture root");
        let path = root.join("voice.wav");
        let mut bytes = b"RIFF".to_vec();
        bytes.extend_from_slice(&36_u32.to_le_bytes());
        bytes.extend_from_slice(b"WAVEfmt ");
        bytes.extend_from_slice(&16_u32.to_le_bytes());
        bytes.extend_from_slice(&1_u16.to_le_bytes());
        bytes.extend_from_slice(&2_u16.to_le_bytes());
        bytes.extend_from_slice(&44_100_u32.to_le_bytes());
        bytes.extend_from_slice(&176_400_u32.to_le_bytes());
        bytes.extend_from_slice(&4_u16.to_le_bytes());
        bytes.extend_from_slice(&16_u16.to_le_bytes());
        bytes.extend_from_slice(b"data");
        bytes.extend_from_slice(&(44_100_u32 * 2).to_le_bytes());
        fs::write(&path, &bytes).expect("wav fixture");

        let result = probe_resource_item_technical_facets(&path, Some("wav"), bytes.len() as u64);
        assert!(result.complete);
        let ResourceManagerTechnicalFacet::Audio {
            duration_ms,
            sample_rate_hz,
            bit_depth,
            channels,
            bitrate_bps,
            lossless,
            ..
        } = &result.facets[0]
        else {
            panic!("audio facet");
        };
        assert_eq!(*sample_rate_hz, Some(44_100));
        assert_eq!(*bit_depth, Some(16));
        assert_eq!(*channels, Some(2));
        assert_eq!(*bitrate_bps, Some(1_411_200));
        assert_eq!(*lossless, Some(true));
        assert!(duration_ms.is_some());
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn flac_probe_reads_streaminfo_quality_facts() {
        let root = fixture_root("flac");
        fs::create_dir_all(&root).expect("fixture root");
        let path = root.join("track.flac");
        let mut body = vec![0_u8; 34];
        body[10] = (44_100 >> 12) as u8;
        body[11] = (44_100 >> 4) as u8;
        body[12] = ((44_100 & 0x0f) << 4) as u8 | (1 << 1);
        body[13] = (15 << 4) as u8;
        let total_samples = 44_100_u64 * 10;
        body[13] |= ((total_samples >> 32) & 0x0f) as u8;
        body[14] = ((total_samples >> 24) & 0xff) as u8;
        body[15] = ((total_samples >> 16) & 0xff) as u8;
        body[16] = ((total_samples >> 8) & 0xff) as u8;
        body[17] = (total_samples & 0xff) as u8;
        let mut bytes = b"fLaC".to_vec();
        bytes.push(0x80);
        bytes.extend_from_slice(&[0, 0, 34]);
        bytes.extend_from_slice(&body);
        fs::write(&path, &bytes).expect("flac fixture");

        let result = probe_resource_item_technical_facets(&path, Some("flac"), bytes.len() as u64);
        assert!(result.complete);
        let ResourceManagerTechnicalFacet::Audio {
            duration_ms,
            sample_rate_hz,
            bit_depth,
            channels,
            lossless,
            ..
        } = &result.facets[0]
        else {
            panic!("audio facet");
        };
        assert_eq!(*sample_rate_hz, Some(44_100));
        assert_eq!(*bit_depth, Some(16));
        assert_eq!(*channels, Some(2));
        assert_eq!(*lossless, Some(true));
        assert_eq!(*duration_ms, Some(10_000));
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn mp4_probe_reads_movie_and_track_headers() {
        let root = fixture_root("mp4");
        fs::create_dir_all(&root).expect("fixture root");
        let path = root.join("episode.mp4");
        let bytes = synthetic_mp4();
        fs::write(&path, &bytes).expect("mp4 fixture");

        let result = probe_resource_item_technical_facets(&path, Some("mp4"), bytes.len() as u64);
        assert!(result.complete);
        let ResourceManagerTechnicalFacet::Video {
            duration_ms,
            width_px,
            height_px,
            video_codec,
            audio_codec,
            ..
        } = &result.facets[0]
        else {
            panic!("video facet");
        };
        assert_eq!(*duration_ms, Some(5_000));
        assert_eq!(*width_px, Some(1_280));
        assert_eq!(*height_px, Some(720));
        assert_eq!(video_codec.as_deref(), Some("h264"));
        assert_eq!(audio_codec.as_deref(), Some("aac"));
        let _ = fs::remove_dir_all(root);
    }

    fn fixture_root(label: &str) -> PathBuf {
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock")
            .as_nanos();
        std::env::temp_dir().join(format!(
            "yichen-resource-technical-facets-{label}-{}-{nonce}",
            std::process::id()
        ))
    }

    fn atom(kind: &[u8; 4], payload: Vec<u8>) -> Vec<u8> {
        let mut value = Vec::new();
        value.extend_from_slice(
            &u32::try_from(payload.len() + 8)
                .expect("synthetic atom length")
                .to_be_bytes(),
        );
        value.extend_from_slice(kind);
        value.extend_from_slice(&payload);
        value
    }

    fn synthetic_mp4() -> Vec<u8> {
        let mut mvhd = vec![0_u8; 20];
        mvhd[12..16].copy_from_slice(&1_000_u32.to_be_bytes());
        mvhd[16..20].copy_from_slice(&5_000_u32.to_be_bytes());
        let mut video_tkhd = vec![0_u8; 84];
        video_tkhd[76..80].copy_from_slice(&(1_280_u32 << 16).to_be_bytes());
        video_tkhd[80..84].copy_from_slice(&(720_u32 << 16).to_be_bytes());
        let video_mdia = synthetic_mdia(b"vide", b"avc1");
        let audio_mdia = synthetic_mdia(b"soun", b"mp4a");
        let video_trak = atom(b"trak", [atom(b"tkhd", video_tkhd), video_mdia].concat());
        let audio_trak = atom(b"trak", audio_mdia);
        let moov = atom(
            b"moov",
            [atom(b"mvhd", mvhd), video_trak, audio_trak].concat(),
        );
        let mut ftyp = b"isom".to_vec();
        ftyp.extend_from_slice(&[0, 0, 0, 1]);
        [atom(b"ftyp", ftyp), moov, atom(b"mdat", vec![0; 32])].concat()
    }

    fn synthetic_mdia(handler: &[u8; 4], codec: &[u8; 4]) -> Vec<u8> {
        let mut mdhd = vec![0_u8; 20];
        mdhd[12..16].copy_from_slice(&1_000_u32.to_be_bytes());
        mdhd[16..20].copy_from_slice(&5_000_u32.to_be_bytes());
        let mut hdlr = vec![0_u8; 12];
        hdlr[8..12].copy_from_slice(handler);
        let mut stsd = vec![0_u8; 16];
        stsd[7] = 1;
        stsd[8..12].copy_from_slice(&16_u32.to_be_bytes());
        stsd[12..16].copy_from_slice(codec);
        let stbl = atom(b"stbl", atom(b"stsd", stsd));
        atom(
            b"mdia",
            [
                atom(b"mdhd", mdhd),
                atom(b"hdlr", hdlr),
                atom(b"minf", stbl),
            ]
            .concat(),
        )
    }
}
