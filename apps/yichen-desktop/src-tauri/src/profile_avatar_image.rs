use std::fs::File;
use std::io::{Cursor, Read};
use std::path::Path;
use std::sync::Mutex;

use image::{DynamicImage, ImageDecoder, ImageFormat, ImageReader, Limits};
use yichen_contracts::{VISUAL_ASSET_MAX_BYTES, VisualAssetAvatarCrop};

pub(super) const MAX_SOURCE_BYTES: u64 = 64 * 1024 * 1024;
const MAX_SIDE: u32 = 8192;
const MAX_PIXELS: u64 = 32_000_000;
const MAX_DECODE_ALLOCATION: u64 = 192 * 1024 * 1024;
const CROPPED_AVATAR_SIDE: u32 = 512;
static PREPARE_LOCK: Mutex<()> = Mutex::new(());

pub(super) struct PreparedAvatar {
    pub bytes: Vec<u8>,
    pub mime_type: &'static str,
}

fn decode(bytes: &[u8]) -> Result<(DynamicImage, ImageFormat), &'static str> {
    let format = image::guess_format(bytes).map_err(|_| "profile.avatar_content_invalid")?;
    if !matches!(
        format,
        ImageFormat::Png | ImageFormat::Jpeg | ImageFormat::WebP | ImageFormat::Gif
    ) {
        return Err("profile.avatar_format_unsupported");
    }
    let mut limits = Limits::default();
    limits.max_image_width = Some(MAX_SIDE);
    limits.max_image_height = Some(MAX_SIDE);
    limits.max_alloc = Some(MAX_DECODE_ALLOCATION);
    let mut reader = ImageReader::with_format(Cursor::new(bytes), format);
    reader.limits(limits);
    let mut decoder = reader
        .into_decoder()
        .map_err(|_| "profile.avatar_decode_failed")?;
    let (width, height) = decoder.dimensions();
    if width == 0 || height == 0 || u64::from(width) * u64::from(height) > MAX_PIXELS {
        return Err("profile.avatar_dimensions_exceeded");
    }
    let orientation = decoder
        .orientation()
        .map_err(|_| "profile.avatar_decode_failed")?;
    let mut image =
        DynamicImage::from_decoder(decoder).map_err(|_| "profile.avatar_decode_failed")?;
    image.apply_orientation(orientation);
    Ok((image, format))
}

pub(super) fn prepare(
    source: &Path,
    avatar_crop: Option<&VisualAssetAvatarCrop>,
) -> Result<PreparedAvatar, &'static str> {
    // Background imports share one decode budget, rather than multiplying peak memory.
    let _permit = PREPARE_LOCK
        .lock()
        .map_err(|_| "profile.avatar_processing_unavailable")?;
    let file = File::open(source).map_err(|_| "visual_asset.source_unavailable")?;
    let mut bytes = Vec::new();
    file.take(MAX_SOURCE_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| "visual_asset.source_unavailable")?;
    prepare_bytes(bytes, avatar_crop)
}

fn prepare_bytes(
    bytes: Vec<u8>,
    avatar_crop: Option<&VisualAssetAvatarCrop>,
) -> Result<PreparedAvatar, &'static str> {
    if bytes.is_empty() || bytes.len() as u64 > MAX_SOURCE_BYTES {
        return Err("visual_asset.size_invalid");
    }
    let (image, format) = decode(&bytes)?;
    if let Some(crop) = avatar_crop {
        drop(bytes);
        return prepare_cropped(image, crop);
    }
    let mime_type = match format {
        ImageFormat::Png => "image/png",
        ImageFormat::Jpeg => "image/jpeg",
        ImageFormat::WebP => "image/webp",
        ImageFormat::Gif => "image/gif",
        _ => unreachable!(),
    };
    if bytes.len() as u64 <= VISUAL_ASSET_MAX_BYTES {
        return Ok(PreparedAvatar { bytes, mime_type });
    }
    // Only oversized avatars are normalized. Animated inputs become their first frame.
    let jpeg = format == ImageFormat::Jpeg;
    let mut side = 2048.min(image.width().max(image.height()));
    for _ in 0..8 {
        let resized = image.resize(side, side, image::imageops::FilterType::Triangle);
        let mut encoded = Vec::new();
        if jpeg {
            image::codecs::jpeg::JpegEncoder::new_with_quality(&mut encoded, 88)
                .encode_image(&resized.to_rgb8())
                .map_err(|_| "profile.avatar_encode_failed")?;
        } else {
            resized
                .to_rgba8()
                .write_to(&mut Cursor::new(&mut encoded), ImageFormat::Png)
                .map_err(|_| "profile.avatar_encode_failed")?;
        }
        if !encoded.is_empty() && encoded.len() as u64 <= VISUAL_ASSET_MAX_BYTES {
            let (verified, verified_format) = decode(&encoded)?;
            if verified.width() != resized.width()
                || verified.height() != resized.height()
                || verified_format
                    != if jpeg {
                        ImageFormat::Jpeg
                    } else {
                        ImageFormat::Png
                    }
            {
                return Err("profile.avatar_encode_failed");
            }
            return Ok(PreparedAvatar {
                bytes: encoded,
                mime_type: if jpeg { "image/jpeg" } else { "image/png" },
            });
        }
        side = side * 3 / 4;
    }
    Err("profile.avatar_compression_failed")
}

fn prepare_cropped(
    image: DynamicImage,
    crop: &VisualAssetAvatarCrop,
) -> Result<PreparedAvatar, &'static str> {
    crop.validate().map_err(|_| "profile.avatar_crop_invalid")?;
    if (crop.source_width, crop.source_height) != (image.width(), image.height()) {
        return Err("profile.avatar_crop_source_mismatch");
    }
    // Resize a view so a large crop does not duplicate the decoded source buffer.
    let region = image::imageops::crop_imm(&image, crop.x, crop.y, crop.size, crop.size);
    let cropped = image::imageops::resize(
        &*region,
        CROPPED_AVATAR_SIDE,
        CROPPED_AVATAR_SIDE,
        image::imageops::FilterType::Triangle,
    );
    let mut encoded = Vec::new();
    cropped
        .write_to(&mut Cursor::new(&mut encoded), ImageFormat::Png)
        .map_err(|_| "profile.avatar_encode_failed")?;
    if encoded.is_empty() || encoded.len() as u64 > VISUAL_ASSET_MAX_BYTES {
        return Err("profile.avatar_encode_failed");
    }
    let (verified, format) = decode(&encoded)?;
    if (verified.width(), verified.height()) != (CROPPED_AVATAR_SIDE, CROPPED_AVATAR_SIDE)
        || format != ImageFormat::Png
    {
        return Err("profile.avatar_encode_failed");
    }
    Ok(PreparedAvatar {
        bytes: encoded,
        mime_type: "image/png",
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{ImageEncoder, Rgb, RgbImage, Rgba, RgbaImage};

    fn png_bytes(image: &RgbaImage) -> Vec<u8> {
        let mut bytes = Vec::new();
        image::codecs::png::PngEncoder::new(&mut bytes)
            .write_image(
                image.as_raw(),
                image.width(),
                image.height(),
                image::ExtendedColorType::Rgba8,
            )
            .expect("png fixture");
        bytes
    }

    fn jpeg_with_orientation(image: &RgbImage, orientation: u16) -> Vec<u8> {
        let mut jpeg = Vec::new();
        image::codecs::jpeg::JpegEncoder::new_with_quality(&mut jpeg, 95)
            .encode_image(image)
            .expect("jpeg");
        // EXIF IFD0 orientation only, without private metadata.
        let mut exif =
            b"Exif\0\0II\x2a\0\x08\0\0\0\x01\0\x12\x01\x03\0\x01\0\0\0".to_vec();
        exif.extend_from_slice(&orientation.to_le_bytes());
        exif.extend_from_slice(&[0; 6]);
        let mut oriented = jpeg[..2].to_vec();
        oriented.extend_from_slice(&[0xff, 0xe1]);
        oriented.extend_from_slice(&((exif.len() + 2) as u16).to_be_bytes());
        oriented.extend_from_slice(&exif);
        oriented.extend_from_slice(&jpeg[2..]);
        oriented
    }

    #[test]
    fn profile_avatar_decoder_applies_jpeg_orientation_and_rejects_dimensions() {
        let image = RgbImage::from_fn(12, 8, |x, _| {
            if x < 6 {
                Rgb([240, 0, 0])
            } else {
                Rgb([0, 0, 240])
            }
        });
        let mut oriented = jpeg_with_orientation(&image, 6);
        let (decoded, format) = decode(&oriented).expect("decode oriented jpeg");
        assert_eq!(format, ImageFormat::Jpeg);
        assert_eq!((decoded.width(), decoded.height()), (8, 12));
        assert!(decoded.to_rgb8().get_pixel(4, 1).0[0] > 180);
        assert!(decoded.to_rgb8().get_pixel(4, 10).0[2] > 180);

        let normal = prepare_bytes(oriented.clone(), None).expect("normal JPEG");
        assert_eq!(normal.bytes, oriented, "normal JPEG bytes remain untouched");
        oriented.resize(VISUAL_ASSET_MAX_BYTES as usize + 1, 0);
        let compressed = prepare_bytes(oriented, None).expect("compress oriented JPEG");
        assert_eq!(compressed.mime_type, "image/jpeg");
        assert!(compressed.bytes.len() as u64 <= VISUAL_ASSET_MAX_BYTES);
        let output = image::load_from_memory(&compressed.bytes).expect("output JPEG");
        assert_eq!((output.width(), output.height()), (8, 12));
        assert!(output.to_rgb8().get_pixel(4, 1).0[0] > 180);
        assert!(output.to_rgb8().get_pixel(4, 10).0[2] > 180);

        let bomb = RgbaImage::from_pixel(8193, 1, Rgba([0, 0, 0, 0]));
        let mut png = Vec::new();
        image::codecs::png::PngEncoder::new(&mut png)
            .write_image(bomb.as_raw(), 8193, 1, image::ExtendedColorType::Rgba8)
            .expect("dimension fixture");
        assert!(decode(&png).is_err());
        assert!(decode(b"\x89PNG\r\n\x1a\nnot pixels").is_err());
    }

    #[test]
    fn profile_avatar_decoder_supports_gif_and_webp_first_frames() {
        let frame = RgbaImage::from_pixel(4, 3, Rgba([10, 20, 30, 0]));
        let mut gif = Vec::new();
        {
            let mut encoder = image::codecs::gif::GifEncoder::new(&mut gif);
            encoder
                .encode_frame(image::Frame::new(frame.clone()))
                .expect("gif first frame");
            encoder
                .encode_frame(image::Frame::new(RgbaImage::from_pixel(
                    4,
                    3,
                    Rgba([255, 0, 0, 255]),
                )))
                .expect("gif second frame");
        }
        let (decoded, format) = decode(&gif).expect("gif decode");
        assert_eq!(format, ImageFormat::Gif);
        assert_eq!(decoded.to_rgba8().get_pixel(0, 0).0[3], 0);
        let normal = prepare_bytes(gif.clone(), None).expect("normal GIF");
        assert_eq!(normal.bytes, gif, "normal animation remains untouched");
        gif.resize(VISUAL_ASSET_MAX_BYTES as usize + 1, 0);
        let compressed = prepare_bytes(gif, None).expect("compressed GIF");
        assert_eq!(compressed.mime_type, "image/png");
        let output = image::load_from_memory(&compressed.bytes).expect("static GIF output");
        assert_eq!(
            output.to_rgba8().get_pixel(0, 0).0[3],
            0,
            "first frame transparency remains"
        );
        let mut webp = Vec::new();
        image::codecs::webp::WebPEncoder::new_lossless(&mut webp)
            .write_image(frame.as_raw(), 4, 3, image::ExtendedColorType::Rgba8)
            .expect("webp");
        let (decoded, format) = decode(&webp).expect("webp decode");
        assert_eq!(format, ImageFormat::WebP);
        assert_eq!((decoded.width(), decoded.height()), (4, 3));
        assert_eq!(decoded.to_rgba8().get_pixel(0, 0).0[3], 0);
        let normal = prepare_bytes(webp.clone(), None).expect("normal WebP");
        assert_eq!(normal.bytes, webp);
        webp.resize(VISUAL_ASSET_MAX_BYTES as usize + 1, 0);
        let compressed = prepare_bytes(webp, None).expect("compressed WebP");
        assert_eq!(compressed.mime_type, "image/png");
        let output = image::load_from_memory(&compressed.bytes).expect("static WebP output");
        assert_eq!(output.to_rgba8().get_pixel(0, 0).0[3], 0);
    }

    #[test]
    fn profile_avatar_crop_selects_each_corner_of_landscape_and_portrait_images() {
        let colors = [
            Rgba([240, 10, 20, 255]),
            Rgba([20, 220, 30, 255]),
            Rgba([30, 40, 230, 255]),
            Rgba([230, 210, 40, 255]),
        ];
        for (width, height) in [(12, 8), (8, 12)] {
            let image = RgbaImage::from_fn(width, height, |x, y| {
                colors[usize::from(x >= width / 2) + 2 * usize::from(y >= height / 2)]
            });
            let bytes = png_bytes(&image);
            for (index, (x, y)) in [
                (0, 0),
                (width - 4, 0),
                (0, height - 4),
                (width - 4, height - 4),
            ]
            .into_iter()
            .enumerate()
            {
                let crop = VisualAssetAvatarCrop {
                    source_width: width,
                    source_height: height,
                    x,
                    y,
                    size: 4,
                };
                let prepared = prepare_bytes(bytes.clone(), Some(&crop)).expect("crop corner");
                assert_eq!(prepared.mime_type, "image/png");
                assert!(prepared.bytes.len() as u64 <= VISUAL_ASSET_MAX_BYTES);
                let output = image::load_from_memory(&prepared.bytes)
                    .expect("cropped png")
                    .to_rgba8();
                assert_eq!(output.dimensions(), (512, 512));
                assert_eq!(*output.get_pixel(1, 1), colors[index]);
                assert_eq!(*output.get_pixel(256, 256), colors[index]);
                assert_eq!(*output.get_pixel(510, 510), colors[index]);
            }
        }
    }

    #[test]
    fn profile_avatar_crop_uses_oriented_coordinates_for_all_exif_directions() {
        let image = RgbImage::from_fn(12, 8, |x, _| {
            if x < 6 {
                Rgb([240, 0, 0])
            } else {
                Rgb([0, 0, 240])
            }
        });
        for (orientation, width, height, channel) in [
            (1, 12, 8, 0),
            (2, 12, 8, 2),
            (3, 12, 8, 2),
            (4, 12, 8, 0),
            (5, 8, 12, 0),
            (6, 8, 12, 0),
            (7, 8, 12, 2),
            (8, 8, 12, 2),
        ] {
            let bytes = jpeg_with_orientation(&image, orientation);
            let crop = VisualAssetAvatarCrop {
                source_width: width,
                source_height: height,
                x: 0,
                y: 0,
                size: 4,
            };
            let prepared = prepare_bytes(bytes.clone(), Some(&crop)).expect("oriented crop");
            assert_eq!(prepared.mime_type, "image/png");
            let output = image::load_from_memory(&prepared.bytes)
                .expect("oriented cropped png")
                .to_rgb8();
            assert_eq!(output.dimensions(), (512, 512));
            assert!(output.get_pixel(256, 256).0[channel] > 180);
            assert!(output.get_pixel(256, 256).0[2 - channel] < 40);
            if width != 12 {
                let wrong_dimensions = VisualAssetAvatarCrop {
                    source_width: 12,
                    source_height: 8,
                    ..crop
                };
                assert_eq!(
                    prepare_bytes(bytes, Some(&wrong_dimensions)).err(),
                    Some("profile.avatar_crop_source_mismatch")
                );
            }
        }
    }

    #[test]
    fn profile_avatar_crop_preserves_alpha_and_uncropped_original_bytes() {
        let image = RgbaImage::from_fn(8, 4, |x, _| {
            Rgba([20, 40, 80, [0, 64, 128, 255][(x % 4) as usize]])
        });
        let bytes = png_bytes(&image);
        let uncropped = prepare_bytes(bytes.clone(), None).expect("uncropped png");
        assert_eq!(uncropped.bytes, bytes, "existing byte-preserving path");
        let crop = VisualAssetAvatarCrop {
            source_width: 8,
            source_height: 4,
            x: 4,
            y: 0,
            size: 4,
        };
        let cropped = prepare_bytes(bytes, Some(&crop)).expect("transparent crop");
        assert_eq!(cropped.mime_type, "image/png");
        let output = image::load_from_memory(&cropped.bytes)
            .expect("transparent png")
            .to_rgba8();
        assert_eq!(output.dimensions(), (512, 512));
        for (x, alpha) in [(64, 0), (192, 64), (320, 128), (448, 255)] {
            assert_eq!(output.get_pixel(x, 256).0[3], alpha);
        }
    }

    #[test]
    fn profile_avatar_crop_rejects_invalid_geometry_and_changed_source_dimensions() {
        let bytes = png_bytes(&RgbaImage::from_pixel(12, 8, Rgba([20, 40, 80, 255])));
        let crop = VisualAssetAvatarCrop {
            source_width: 12,
            source_height: 8,
            x: 2,
            y: 2,
            size: 4,
        };
        for invalid in [
            VisualAssetAvatarCrop { size: 0, ..crop },
            VisualAssetAvatarCrop { x: 9, ..crop },
            VisualAssetAvatarCrop { y: 5, ..crop },
            VisualAssetAvatarCrop {
                x: u32::MAX,
                ..crop
            },
            VisualAssetAvatarCrop {
                y: u32::MAX,
                ..crop
            },
            VisualAssetAvatarCrop {
                source_width: 0,
                ..crop
            },
            VisualAssetAvatarCrop {
                source_height: 0,
                ..crop
            },
        ] {
            assert_eq!(
                prepare_bytes(bytes.clone(), Some(&invalid)).err(),
                Some("profile.avatar_crop_invalid")
            );
        }
        for changed_dimensions in [
            VisualAssetAvatarCrop {
                source_width: 13,
                ..crop
            },
            VisualAssetAvatarCrop {
                source_height: 9,
                ..crop
            },
        ] {
            assert_eq!(
                prepare_bytes(bytes.clone(), Some(&changed_dimensions)).err(),
                Some("profile.avatar_crop_source_mismatch")
            );
        }
    }
}
