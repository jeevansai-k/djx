#!/usr/bin/env python3
"""Generate every DJX app icon from one definition (the "Twin waveforms" design).

Outputs: master SVGs, Android adaptive (vector foreground + themed monochrome) and legacy PNGs,
Windows .ico, macOS AppIcon set, Linux window/desktop icon and the in-app logo.
Requires ImageMagick (`convert`). Run from anywhere:  python3 tool/generate_icons.py
"""
import json
import os
import subprocess
import tempfile

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
BG = "#13151A"
LOW, MID, HIGH, PLAYHEAD = "#2F62E6", "#E0873A", "#F8FAFC", "#22C55E"


def art(small=False):
    """Shapes in a 100x100 box: (kind, params..., colour).

    Top lane = outgoing track fading out, bottom lane = incoming track building in, green
    playhead in the exact centre gap. The small variant (<= 48 px) has fewer, wider bars and no
    white core so it stays legible.
    """
    shapes = []
    if small:
        count, pitch, width = 4, 13.0, 8.0
        top, bottom = [27, 22, 16, 10], [10, 16, 22, 27]
        layers = ((1.0, LOW), (0.55, MID))
        playhead_w, dot_r = 4.2, 5.5
    else:
        count, pitch, width = 8, 8.0, 4.6
        top, bottom = [24, 27, 22, 24, 17, 15, 11, 9], [9, 12, 14, 18, 22, 25, 23, 27]
        layers = ((1.0, LOW), (0.62, MID), (0.28, HIGH))
        playhead_w, dot_r = 2.6, 4.0
    span = (count - 1) * pitch + width
    x0 = 50 - span / 2
    # Open the centre gap so the playhead has clear air on both sides.
    gap = 1.8 if not small else 1.6
    for cy, heights in ((33.0, top), (67.0, bottom)):
        for i, h in enumerate(heights):
            x = x0 + i * pitch + (-gap if i < count // 2 else gap)
            for frac, col in layers:
                hh = h * frac
                shapes.append(("rrect", x, cy - hh / 2, width, hh, min(width, hh) * 0.3, col))
    shapes.append(("rrect", 50 - playhead_w / 2, 17.0, playhead_w, 67.0, playhead_w / 2, PLAYHEAD))
    shapes.append(("circle", 50.0, 17.5, dot_r, PLAYHEAD))
    return shapes


def svg(shapes, size=1024, background=True, radius=0.0, inset=0.0):
    """Square SVG. radius > 0 draws a rounded tile; inset shrinks the tile (macOS margins)."""
    scale = 1 - 2 * inset / 100
    parts = [f'<svg xmlns="http://www.w3.org/2000/svg" width="{size}" height="{size}" viewBox="0 0 100 100">']
    parts.append(f'<g transform="translate({inset} {inset}) scale({scale})">')
    if background:
        parts.append(f'<rect width="100" height="100" rx="{radius}" fill="{BG}"/>')
    for s in shapes:
        if s[0] == "rrect":
            _, x, y, w, h, r, c = s
            parts.append(f'<rect x="{x:.2f}" y="{y:.2f}" width="{w:.2f}" height="{h:.2f}" rx="{r:.2f}" fill="{c}"/>')
        else:
            _, cx, cy, r, c = s
            parts.append(f'<circle cx="{cx}" cy="{cy}" r="{r}" fill="{c}"/>')
    parts.append("</g></svg>")
    return "".join(parts)


def rrect_path(x, y, w, h, r):
    r = min(r, w / 2, h / 2)
    return (
        f"M{x + r:.2f},{y:.2f} h{w - 2 * r:.2f} a{r:.2f},{r:.2f} 0 0 1 {r:.2f},{r:.2f} "
        f"v{h - 2 * r:.2f} a{r:.2f},{r:.2f} 0 0 1 {-r:.2f},{r:.2f} h{-(w - 2 * r):.2f} "
        f"a{r:.2f},{r:.2f} 0 0 1 {-r:.2f},{-r:.2f} v{-(h - 2 * r):.2f} a{r:.2f},{r:.2f} 0 0 1 {r:.2f},{-r:.2f} z"
    )


def circle_path(cx, cy, r):
    return f"M{cx - r:.2f},{cy:.2f} a{r:.2f},{r:.2f} 0 1 0 {2 * r:.2f},0 a{r:.2f},{r:.2f} 0 1 0 {-2 * r:.2f},0 z"


def vector_drawable(shapes, monochrome=False):
    """Android adaptive-icon layer: 108dp viewport, art scaled into the 66dp safe zone."""
    out = [
        '<?xml version="1.0" encoding="utf-8"?>',
        '<vector xmlns:android="http://schemas.android.com/apk/res/android"',
        '    android:width="108dp" android:height="108dp"',
        '    android:viewportWidth="108" android:viewportHeight="108">',
        '  <group android:pivotX="50" android:pivotY="50" android:scaleX="0.74" android:scaleY="0.74"',
        '      android:translateX="4" android:translateY="4">',
    ]
    seen = set()
    for s in shapes:
        if s[0] == "rrect":
            _, x, y, w, h, r, c = s
            if monochrome and c != LOW and c != PLAYHEAD:
                continue  # one silhouette per bar
            d = rrect_path(x, y, w, h, r)
        else:
            _, cx, cy, r, c = s
            d = circle_path(cx, cy, r)
        if d in seen:
            continue
        seen.add(d)
        colour = "#FFFFFFFF" if monochrome else "#FF" + c[1:]
        out.append(f'    <path android:fillColor="{colour}" android:pathData="{d}"/>')
    out += ["  </group>", "</vector>", ""]
    return "\n".join(out)


def status_drawable(shapes):
    """Notification small icon: white silhouette, 24dp, full bleed (Android tints it)."""
    out = [
        '<?xml version="1.0" encoding="utf-8"?>',
        '<vector xmlns:android="http://schemas.android.com/apk/res/android"',
        '    android:width="24dp" android:height="24dp"',
        '    android:viewportWidth="100" android:viewportHeight="100">',
    ]
    for s in shapes:
        if s[0] == "rrect":
            _, x, y, w, h, r, c = s
            if c not in (LOW, PLAYHEAD):
                continue
            d = rrect_path(x, y, w, h, r)
        else:
            _, cx, cy, r, c = s
            d = circle_path(cx, cy, r)
        out.append(f'  <path android:fillColor="#FFFFFFFF" android:pathData="{d}"/>')
    out += ["</vector>", ""]
    return "\n".join(out)


def render(svg_text, out_path, size):
    os.makedirs(os.path.dirname(out_path), exist_ok=True)
    with tempfile.NamedTemporaryFile("w", suffix=".svg", delete=False) as f:
        f.write(svg_text)
        tmp = f.name
    try:
        # Render large, then downsample for clean anti-aliasing.
        subprocess.run(
            ["convert", "-background", "none", "-density", "1200", tmp, "-resize", f"{size}x{size}",
             "-define", "png:color-type=6", out_path],
            check=True,
        )
    finally:
        os.unlink(tmp)


def write(path, text):
    full = os.path.join(ROOT, path)
    os.makedirs(os.path.dirname(full), exist_ok=True)
    with open(full, "w") as f:
        f.write(text)


def main():
    big, small = art(False), art(True)
    pick = lambda size: small if size <= 48 else big
    rounded = 22.0  # squircle-like corner for platforms that do not mask

    # Masters (full-bleed square: stores and OS masks apply their own shape).
    write("assets/icon/djx_icon.svg", svg(big))
    write("assets/icon/djx_icon_small.svg", svg(small))
    render(svg(big), f"{ROOT}/assets/icon/djx_icon_1024.png", 1024)
    render(svg(big, radius=rounded), f"{ROOT}/assets/icon/djx_logo.png", 256)

    # Android: adaptive icon (API 26+) with themed monochrome layer, plus legacy PNGs.
    res = "android/app/src/main/res"
    write(f"{res}/drawable/ic_launcher_foreground.xml", vector_drawable(big))
    write(f"{res}/drawable/ic_launcher_monochrome.xml", vector_drawable(big, monochrome=True))
    write(f"{res}/values/ic_launcher_background.xml",
          f'<?xml version="1.0" encoding="utf-8"?>\n<resources>\n  <color name="ic_launcher_background">{BG}</color>\n</resources>\n')
    adaptive = (
        '<?xml version="1.0" encoding="utf-8"?>\n'
        '<adaptive-icon xmlns:android="http://schemas.android.com/apk/res/android">\n'
        '  <background android:drawable="@color/ic_launcher_background"/>\n'
        '  <foreground android:drawable="@drawable/ic_launcher_foreground"/>\n'
        '  <monochrome android:drawable="@drawable/ic_launcher_monochrome"/>\n'
        '</adaptive-icon>\n'
    )
    write(f"{res}/mipmap-anydpi-v26/ic_launcher.xml", adaptive)
    # Media notification small icon (kept through resource shrinking by raw/keep.xml).
    write(f"{res}/drawable/ic_stat_djx.xml", status_drawable(small))
    write(f"{res}/raw/keep.xml",
          '<?xml version="1.0" encoding="utf-8"?>\n<resources xmlns:tools="http://schemas.android.com/tools"\n'
          '    tools:keep="@drawable/ic_stat_djx,@drawable/ic_launcher_foreground,@drawable/ic_launcher_monochrome" />\n')
    for density, size in (("mdpi", 48), ("hdpi", 72), ("xhdpi", 96), ("xxhdpi", 144), ("xxxhdpi", 192)):
        render(svg(pick(size), radius=rounded), f"{ROOT}/{res}/mipmap-{density}/ic_launcher.png", size)

    # Windows: multi-resolution .ico.
    with tempfile.TemporaryDirectory() as tmp:
        layers = []
        for size in (16, 24, 32, 48, 64, 128, 256):
            p = f"{tmp}/{size}.png"
            render(svg(pick(size), radius=rounded), p, size)
            layers.append(p)
        subprocess.run(["convert", *layers, f"{ROOT}/windows/runner/resources/app_icon.ico"], check=True)

    # macOS: Big Sur-style tile (inset with transparent margin), every AppIcon size.
    mac = f"{ROOT}/macos/Runner/Assets.xcassets/AppIcon.appiconset"
    for size in (16, 32, 64, 128, 256, 512, 1024):
        render(svg(pick(size), radius=rounded, inset=9.8), f"{mac}/app_icon_{size}.png", size)

    # Linux: window + desktop-entry icon.
    render(svg(big, radius=rounded), f"{ROOT}/linux/runner/resources/app_icon.png", 256)

    print(json.dumps({"ok": True, "root": ROOT}))


if __name__ == "__main__":
    main()
