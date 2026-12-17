"""Real SVG paths for raster sources. Never wrap a PNG in an SVG image element."""

from __future__ import annotations

import itertools
from collections import defaultdict
from .core import MAX_VECTOR_BYTES, ConversionError, require
from .output import dimensions, svg_frame, tiles


def pixel_paths(image, write):
    # Merge horizontal runs and extend identical runs on subsequent rows.
    # Flush compound paths in small batches so noisy photographs need no full-page path list.
    active = {}
    pending = defaultdict(list)
    count = 0

    def flush():
        for (r, g, b, a), rects in pending.items():
            opacity = "" if a == 255 else f' fill-opacity="{a / 255:.8f}"'
            write(
                f'<path fill="#{r:02x}{g:02x}{b:02x}"{opacity} d="{"".join(rects)}"/>\n'
            )
        pending.clear()

    for y in range(image.height + 1):
        next_runs = {}
        x = 0
        if y < image.height:
            row = image.crop((0, y, image.width, y + 1))
            pixels = row.getdata()
            for color, group in itertools.groupby(pixels):
                width = sum(1 for _ in group)
                if color[3]:
                    key = (x, width, color)
                    next_runs[key] = active.pop(key, y)
                x += width
        for (left, width, color), start in active.items():
            pending[color].append(f"M{left} {start}h{width}v{y - start}h-{width}z")
            count += 1
            if count % 4096 == 0:
                flush()
        active = next_runs
    flush()


def spline_paths(image, quality, write):
    from PIL import Image
    vtracer = require("vtracer")

    precision, difference, subpixel = {
        "original": (8, 1, 2),
        "high": (8, 3, 2),
        "balanced": (7, 8, 1),
        "preview": (6, 16, 1),
    }[quality]
    config = vtracer.Config(
        mode="spline",
        clustering="color-cluster",
        hierarchical="stacked",
        filter_speckle=0,
        color_precision=precision,
        layer_difference=difference,
        corner_threshold=60,
        length_threshold=3.5,
        max_iterations=12,
        splice_threshold=45,
        path_precision=4,
        optimize=0,
    )
    edge = 1024 if subpixel == 2 else 2048
    for x, y, w, h, _ in tiles(image.width, image.height, edge):
        # Neighbours across a tile edge inform its curve fit. Clip only after tracing.
        left, top = max(0, x - 16), max(0, y - 16)
        part = image.crop(
            (left, top, min(image.width, x + w + 16), min(image.height, y + h + 16))
        )
        if not part.getchannel("A").getbbox():
            continue
        if subpixel > 1:
            # At 1x even an unfiltered spline fit can collapse a one-pixel full stop.
            part = part.resize(
                (part.width * subpixel, part.height * subpixel),
                Image.Resampling.NEAREST,
            )
        src = config.convert_pixels(part.tobytes(), part.width, part.height)
        _, _, _, body = svg_frame(src)
        paths = body.rsplit("</svg>", 1)[0]
        write(
            f'<svg x="{x}" y="{y}" width="{w}" height="{h}" '
            f'viewBox="{(x - left) * subpixel} {(y - top) * subpixel} {w * subpixel} {h * subpixel}" '
            f'overflow="hidden">{paths}</svg>\n'
        )


def trace_bitmap(image, destination, opts, method, log):
    from PIL import Image
    from .raster import color_rgb

    if image.mode.startswith("I;16") or image.mode == "I":
        np = require("numpy")

        image = Image.fromarray(
            np.rint(np.clip(np.asarray(image), 0, 65535) / 257).astype(np.uint8)
        )
        log("SVG 以 8 位 sRGB 表示颜色，16 位原图可从 PNG 路径保留。")
    alpha = image.convert("RGBA").getchannel("A")
    if image.info.get("icc_profile"):
        base = image.convert("RGB") if image.mode in ("RGBA", "P") else image
        rgb = color_rgb(base, dict(image.info))
        image = rgb.convert("RGBA")
        image.putalpha(alpha)
    else:
        image = image.convert("RGBA")
    if method == "color" and sum(alpha.histogram()[1:255]):
        log("发现半透明像素，已使用像素边界路径以保留原透明度。")
        method = "pixel"
    original = image.size
    if method == "color" and opts.quality != "original":
        # Explicit PNG width is independent of outline fitting.
        from dataclasses import replace

        size = dimensions(*image.size, replace(opts, width=None))
        if size != image.size:
            image = image.resize(size, Image.Resampling.LANCZOS)
    if image.width * image.height > 8_000_000:
        raise ConversionError(
            "This image is too large for bounded vector tracing; use a smaller image or disable tracing.",
            code="limits_exceeded",
        )
    with destination.open("w", encoding="utf-8", newline="\n") as stream:
        size = 0

        def write(value):
            nonlocal size
            size += len(value)
            if size > MAX_VECTOR_BYTES:
                raise ConversionError("Traced vector page is too large.", code="limits_exceeded")
            stream.write(value)

        crisp = ' shape-rendering="crispEdges"' if method == "pixel" else ""
        write(
            f'<svg xmlns="http://www.w3.org/2000/svg" width="{original[0]}" '
            f'height="{original[1]}" viewBox="0 0 {image.width} {image.height}" '
            f'data-inkimage-trace="{method}"{crisp}>\n'
        )
        if method == "pixel":
            pixel_paths(image, write)
        else:
            spline_paths(image, opts.quality, write)
        write("</svg>\n")
    log(
        "已写出 SVG 路径："
        + ("彩色曲线轮廓。" if method == "color" else "原像素边界与透明度。")
    )
