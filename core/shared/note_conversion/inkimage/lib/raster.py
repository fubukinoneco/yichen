"""Photo detection and colour-preserving document rectification."""

from __future__ import annotations

import io

from .core import MAX_IMAGE_EDGE, MAX_IMAGE_PIXELS, ConversionError, page_numbers, require


def open_image(path):
    require("PIL")
    from PIL import Image

    with path.open("rb") as f:
        head = f.read(36)
    if head[4:8] == b"ftyp" and b"avif" not in head and b"avis" not in head:
        require("pillow_heif").register_heif_opener()
    try:
        return Image.open(path)
    except (ValueError, OSError, Image.DecompressionBombError) as e:
        raise ConversionError("Image could not be decoded.", code="image_decode_failed") from e


def validate_dimensions(width, height):
    if min(width, height) < 1 or max(width, height) > MAX_IMAGE_EDGE or width * height > MAX_IMAGE_PIXELS:
        raise ConversionError("Image dimensions exceed the supported limit.", code="limits_exceeded")


def thumbnail_rgb(image, limit):
    from PIL import Image
    np = require("numpy")

    small = (
        image.copy()
        if max(image.size) <= limit
        else image.resize(
            tuple(max(1, round(n * limit / max(image.size))) for n in image.size),
            Image.Resampling.BOX,
        )
    )
    return np.asarray(small.convert("RGB"))


def paper_quad(image):
    """Return four oriented source-pixel coordinates and evidence of a camera scene."""
    cv2 = require("cv2")
    np = require("numpy")

    rgb = thumbnail_rgb(image, 1000)
    h, w = rgb.shape[:2]
    if min(h, w) < 60:
        return None, False
    gray = cv2.cvtColor(rgb, cv2.COLOR_RGB2GRAY)
    smoothed = cv2.GaussianBlur(gray, (5, 5), 0)
    edge = cv2.Canny(smoothed, 24, 82)
    kernel = cv2.getStructuringElement(cv2.MORPH_RECT, (5, 5))
    edge = cv2.morphologyEx(edge, cv2.MORPH_CLOSE, kernel)
    _, bright = cv2.threshold(smoothed, 0, 255, cv2.THRESH_BINARY + cv2.THRESH_OTSU)
    bright = cv2.morphologyEx(bright, cv2.MORPH_CLOSE, kernel)
    picks = []
    for mask in (edge, bright):
        contours, _ = cv2.findContours(mask, cv2.RETR_LIST, cv2.CHAIN_APPROX_SIMPLE)
        for contour in sorted(contours, key=cv2.contourArea, reverse=True)[:24]:
            hull = cv2.convexHull(contour)
            peri = cv2.arcLength(hull, True)
            for tolerance in (0.015, 0.025, 0.04):
                poly = cv2.approxPolyDP(hull, tolerance * peri, True)
                if len(poly) == 4:
                    break
            if len(poly) != 4 or not cv2.isContourConvex(poly):
                continue
            quad = poly.reshape(4, 2).astype(np.float64)
            if cv2.contourArea(poly, oriented=True) < 0:
                quad = quad[::-1]
            quad = np.roll(quad, -int(np.argmin(quad.sum(axis=1))), axis=0)
            area = abs(cv2.contourArea(poly)) / (w * h)
            if not 0.15 < area < 0.98 or cv2.contourArea(contour) < 0.84 * area * w * h:
                continue
            sides = np.roll(quad, -1, axis=0) - quad
            lengths = np.linalg.norm(sides, axis=1)
            if min(lengths) < 0.13 * min(w, h):
                continue
            tangents = sides / lengths[:, None]
            if (
                np.max(np.abs((tangents * np.roll(tangents, 1, axis=0)).sum(axis=1)))
                > 0.76
            ):
                continue
            # Sample strips on both sides. A quad around an ink drawing usually
            # has no coherent paper-to-table transition along three edges.
            contrast = []
            gap = max(3, round(min(w, h) * 0.012))
            for p, side, t in zip(quad, sides, tangents):
                mid = p + np.linspace(0.12, 0.88, 28)[:, None] * side
                normal = np.array([-t[1], t[0]])
                inside, outside = (
                    np.rint(mid + s * gap * normal).astype(int) for s in (1, -1)
                )
                valid = (
                    (outside[:, 0] >= 0)
                    & (outside[:, 0] < w)
                    & (outside[:, 1] >= 0)
                    & (outside[:, 1] < h)
                    & (inside[:, 0] >= 0)
                    & (inside[:, 0] < w)
                    & (inside[:, 1] >= 0)
                    & (inside[:, 1] < h)
                )
                if valid.sum() >= 8:
                    a, b = inside[valid], outside[valid]
                    contrast.append(
                        float(
                            np.median(
                                gray[a[:, 1], a[:, 0]].astype(float)
                                - gray[b[:, 1], b[:, 0]]
                            )
                        )
                    )
            if len(contrast) < 3 or sum(c > 7 for c in contrast) < 3:
                continue
            # Require perspective or photographic texture before automatic cropping.
            mask = np.zeros((h, w), np.uint8)
            cv2.fillConvexPoly(mask, quad.astype(np.int32), 255)
            exterior = cv2.dilate(mask, kernel, iterations=2) == 0
            noise = np.abs(gray.astype(float) - smoothed)
            textured = exterior.any() and np.percentile(noise[exterior], 75) >= 1.0
            skewed = (
                np.max(np.minimum(abs(tangents[:, 0]), abs(tangents[:, 1]))) > 0.035
            )
            score = area * (0.65 + min(1.0, np.median(contrast) / 48))
            picks.append((score, quad, bool(textured or skewed)))
    if not picks:
        return None, False
    _, quad, photo = max(picks, key=lambda entry: entry[0])
    scale = np.array([(image.width - 1) / (w - 1), (image.height - 1) / (h - 1)])
    return (quad * scale).tolist(), photo


def rectify(image, corners):
    np = require("numpy")
    from PIL import Image

    if not corners:
        return image.copy()
    p = np.asarray(corners, dtype=float)
    if (
        p.shape != (4, 2)
        or not np.isfinite(p).all()
        or np.any(p < 0)
        or np.any(p[:, 0] > image.width - 1)
        or np.any(p[:, 1] > image.height - 1)
    ):
        raise ConversionError("四角坐标超出转正后的原图边界。", code="invalid_option")
    edges = np.roll(p, -1, axis=0) - p
    following = np.roll(edges, -1, axis=0)
    if np.any(edges[:, 0] * following[:, 1] - edges[:, 1] * following[:, 0] <= 0):
        raise ConversionError(
            "四角须按左上 → 右上 → 右下 → 左下排列，且不能重合或交叉。",
            code="invalid_option",
        )
    lengths = np.linalg.norm(edges, axis=1)
    w = round(max(lengths[0], lengths[2])) + 1
    h = round(max(lengths[1], lengths[3])) + 1
    if min(w, h) < 8:
        raise ConversionError("四角产生的图像过小。", code="invalid_option")
    validate_dimensions(w, h)
    dest = [(0, 0), (w - 1, 0), (w - 1, h - 1), (0, h - 1)]
    rows, values = [], []
    for (x, y), (u, v) in zip(dest, p):
        rows.extend(
            [[x, y, 1, 0, 0, 0, -u * x, -u * y], [0, 0, 0, x, y, 1, -v * x, -v * y]]
        )
        values.extend([u, v])
    try:
        coeffs = np.linalg.solve(rows, values)
    except np.linalg.LinAlgError as e:
        raise ConversionError("四个点不能确定透视变换。") from e
    return image.transform(
        (w, h), Image.Transform.PERSPECTIVE, coeffs, Image.Resampling.BICUBIC
    )


def remove_shadow(image):
    """Estimate illumination from paper; apply a common RGB gain to preserve hues."""
    cv2 = require("cv2")
    np = require("numpy")
    from PIL import Image

    small = thumbnail_rgb(image, 1100)
    light = cv2.cvtColor(small, cv2.COLOR_RGB2GRAY)
    radius = max(3, min(41, round(min(light.shape) * 0.032))) | 1
    kernel = cv2.getStructuringElement(cv2.MORPH_ELLIPSE, (radius, radius))
    field = cv2.morphologyEx(light, cv2.MORPH_CLOSE, kernel)
    field = cv2.GaussianBlur(field.astype(np.float32), (0, 0), max(2, radius * 0.45))
    # Preserve the brightest paper tone (including cream/coloured paper).
    target = float(np.percentile(field, 94))
    gain = np.clip(target / np.maximum(field, 1), 1.0, 2.8).astype("float32")
    gain_img = Image.fromarray(gain)
    out = Image.new("RGB", image.size)
    # Bounded scratch memory even on high-resolution phone photos.
    band = max(1, min(256, 1_000_000 // image.width))
    for y in range(0, image.height, band):
        end = min(y + band, image.height)
        box = (
            0,
            y * gain_img.height / image.height,
            gain_img.width,
            end * gain_img.height / image.height,
        )
        local = np.asarray(
            gain_img.resize((image.width, end - y), Image.Resampling.BILINEAR, box=box)
        )
        pixels = np.asarray(image.crop((0, y, image.width, end))).astype(np.float32)
        corrected = np.uint8(np.clip(pixels * local[:, :, None] + 0.5, 0, 255))
        out.paste(Image.fromarray(corrected), (0, y))
    return out


def color_rgb(image, info):
    from PIL import ImageCms

    profile = info.get("icc_profile")
    if profile:
        try:
            srgb = ImageCms.ImageCmsProfile(ImageCms.createProfile("sRGB"))
            image = ImageCms.profileToProfile(
                image,
                ImageCms.ImageCmsProfile(io.BytesIO(profile)),
                srgb,
                outputMode="RGB",
            )
            info["icc_profile"] = srgb.tobytes()
            return image
        except (ImageCms.PyCMSError, OSError, ValueError) as e:
            raise ConversionError(f"无法读取或转换照片的 ICC 色彩配置：{e}") from e
    return image.convert("RGB")


def raster_frames(path, opts, log, *, process):
    from PIL import ImageOps

    with open_image(path) as src:
        frames = getattr(src, "n_frames", 1)
        selected = page_numbers(opts.pages, frames)
        if process and opts.corners and len(selected) > 1:
            raise ConversionError("手动四角对应单帧，请选择一个页码。", code="invalid_option")
        for n in selected:
            src.seek(n - 1)
            info = dict(src.info)
            validate_dimensions(*src.size)
            if not process:
                src.load()
                if frames == 1 and src.format in ("PNG", "JPEG"):
                    yield n, src, info, "jpg" if src.format == "JPEG" else "png"
                else:
                    # Re-encode only when DOCX needs a portable picture part, without rotating.
                    bitmap = color_rgb(src, info) if src.mode == "CMYK" else src
                    yield n, bitmap, info, None
                continue
            exif = src.getexif()
            camera = bool(exif.get(271) or exif.get(272))
            oriented = ImageOps.exif_transpose(src)
            quad, evidence = None, False
            mode = "photo" if opts.corners or opts.full_page else opts.mode
            if (
                mode != "image"
                and not opts.corners
                and not opts.full_page
                and (
                    mode == "photo"
                    or camera
                    or (
                        frames == 1
                        and "transparency" not in info
                        and "A" not in oriented.getbands()
                        and min(oriented.size) >= 60
                        and oriented.mode not in ("1", "P", "I;16")
                    )
                )
            ):
                quad, evidence = paper_quad(oriented)
            photo = mode == "photo" or (mode == "auto" and (camera or evidence))
            if photo:
                corners = opts.corners or quad
                if not corners and not opts.full_page:
                    raise ConversionError(
                        "未能可靠定位纸张边界。请手动指定四角，或选择整张为纸面。",
                        code="paper_edges_not_found",
                    )
                rgb = color_rgb(oriented, info)
                bitmap = remove_shadow(
                    rectify(rgb, None if opts.full_page else corners)
                )
                log(
                    f"第 {n} 页：照片，已校正光照"
                    + ("及四角透视。" if corners else "，使用整张纸面。")
                )
            else:
                bitmap = oriented
                if oriented.mode == "CMYK":
                    bitmap = color_rgb(oriented, info)
                log(f"第 {n} 页：普通图片，保留原色与边界。")
            yield n, bitmap, info, None
