#!/usr/bin/env python3
"""Draws the installer artwork from the app logo, in the same colours as the app.

    python3 -I tools/gen_installer_art.py <android drawable dir>

Writes:
  packaging/windows/linefacet.ico              exe / shortcut / uninstaller icon (16-256 px)
  packaging/windows/wizard-<w>.bmp             big image on the Welcome / Finished pages
  packaging/windows/wizard-small-<w>.bmp       logo in the top-right corner of the other pages
  packaging/linux/icons/<n>x<n>/linefacet.png  hicolor theme icons for the .deb / .rpm
  packaging/linefacet.png                      256 px icon (kept for older scripts)

Needs Pillow, cairosvg and the Noto Sans CJK font (fonts-noto-cjk).
"""
import io
import os
import sys

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import cairosvg  # noqa: E402
from PIL import Image, ImageDraw, ImageFilter, ImageFont  # noqa: E402
from gen_icons import to_svg  # noqa: E402

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
WIN = os.path.join(ROOT, 'packaging', 'windows')
LINUX = os.path.join(ROOT, 'packaging', 'linux', 'icons')

HEAD_A = (0x37, 0x6D, 0xE9)
HEAD_B = (0x80, 0x51, 0xF6)
DARK = (0x2B, 0x21, 0x63)
FONTS = ['/usr/share/fonts/opentype/noto/NotoSansCJK-Bold.ttc',
         '/usr/share/fonts/opentype/noto/NotoSansCJK-Regular.ttc']


def font(size, bold=True):
    path = FONTS[0] if bold else FONTS[1]
    return ImageFont.truetype(path, size, index=2)  # SC face; the text here is Latin anyway


def logo(svg, px):
    png = cairosvg.svg2png(bytestring=svg.encode(), output_width=px, output_height=px)
    return Image.open(io.BytesIO(png)).convert('RGBA')


def lerp(a, b, t):
    return tuple(round(x + (y - x) * t) for x, y in zip(a, b))


def gradient(w, h):
    """Diagonal blue -> violet, like the app header."""
    img = Image.new('RGB', (w, h))
    px = img.load()
    for y in range(h):
        for x in range(w):
            px[x, y] = lerp(HEAD_A, HEAD_B, min(1.0, (x / w) * 0.35 + (y / h) * 0.65))
    return img


def wizard(svg, w, h):
    s = 3  # draw large, then shrink for smooth edges
    W, H = w * s, h * s
    img = gradient(W // 4, H // 4).resize((W, H), Image.BICUBIC).convert('RGBA')

    # soft light circles in the background
    deco = Image.new('RGBA', (W, H), (0, 0, 0, 0))
    d = ImageDraw.Draw(deco)
    for cx, cy, r, a in [(0.95, 0.08, 0.55, 34), (0.05, 0.92, 0.65, 30), (0.85, 0.78, 0.25, 22)]:
        d.ellipse([W * cx - W * r, H * cy - W * r, W * cx + W * r, H * cy + W * r], fill=(255, 255, 255, a))
    img = Image.alpha_composite(img, deco.filter(ImageFilter.GaussianBlur(W * 0.02)))

    # white rounded tile with the logo, with a soft shadow
    tile = int(W * 0.50)
    tx, ty = (W - tile) // 2, int(H * 0.25)
    shadow = Image.new('RGBA', (W, H), (0, 0, 0, 0))
    ImageDraw.Draw(shadow).rounded_rectangle([tx, ty + tile * 0.06, tx + tile, ty + tile * 1.06],
                                             radius=tile * 0.26, fill=DARK + (110,))
    img = Image.alpha_composite(img, shadow.filter(ImageFilter.GaussianBlur(tile * 0.08)))
    d = ImageDraw.Draw(img)
    d.rounded_rectangle([tx, ty, tx + tile, ty + tile], radius=tile * 0.26, fill=(255, 255, 255, 255))
    mark = logo(svg, int(tile * 0.70))
    img.alpha_composite(mark, (tx + (tile - mark.width) // 2, ty + (tile - mark.height) // 2))

    # name and a short line under it
    d = ImageDraw.Draw(img)
    f1, f2 = font(int(W * 0.155)), font(int(W * 0.072), bold=False)
    y = ty + tile + int(H * 0.07)
    for text, f, fill in [('LineFacet', f1, (255, 255, 255, 255)),
                          ('Desktop Softphone', f2, (255, 255, 255, 215))]:
        box = d.textbbox((0, 0), text, font=f)
        d.text(((W - (box[2] - box[0])) // 2 - box[0], y - box[1]), text, font=f, fill=fill)
        y += (box[3] - box[1]) + int(H * 0.03)
    d.rounded_rectangle([W * 0.42, y + H * 0.02, W * 0.58, y + H * 0.02 + W * 0.018],
                        radius=W, fill=(255, 255, 255, 150))
    return img.resize((w, h), Image.LANCZOS).convert('RGB')


def small(svg, n):
    img = Image.new('RGBA', (n, n), (255, 255, 255, 255))
    mark = logo(svg, int(n * 0.86))
    img.alpha_composite(mark, ((n - mark.width) // 2, (n - mark.height) // 2))
    return img.convert('RGB')


def main():
    if len(sys.argv) != 2:
        sys.exit(__doc__)
    svg = to_svg(os.path.join(sys.argv[1], 'ic_linefacet.xml'), keep_colors=True)
    os.makedirs(WIN, exist_ok=True)

    # Inno picks the closest size for the screen's DPI (aspect 164:314 / square).
    for w in (164, 240, 410):
        wizard(svg, w, round(w * 314 / 164)).save(os.path.join(WIN, f'wizard-{w}.bmp'))
    for n in (58, 87, 147):
        small(svg, n).save(os.path.join(WIN, f'wizard-small-{n}.bmp'))

    sizes = [16, 20, 24, 32, 40, 48, 64, 128, 256]
    logo(svg, 256).save(os.path.join(WIN, 'linefacet.ico'), sizes=[(s, s) for s in sizes])

    for n in (16, 24, 32, 48, 64, 128, 256, 512):
        d = os.path.join(LINUX, f'{n}x{n}')
        os.makedirs(d, exist_ok=True)
        logo(svg, n).save(os.path.join(d, 'linefacet.png'), optimize=True)
    logo(svg, 256).save(os.path.join(ROOT, 'packaging', 'linefacet.png'), optimize=True)
    print('installer art ->', os.path.relpath(WIN, ROOT), 'and', os.path.relpath(LINUX, ROOT))


if __name__ == '__main__':
    main()
