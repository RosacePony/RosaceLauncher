"""Launcher icons from the Rosace Logic studio mark.

Source: the user's white quatrefoil rosette (white mark, thin dark outline, transparent),
default `C:/Users/lorri/Documents/RosaceBrand/rosace_logo_white.png` (or argv[1]).
The white mark vanishes on light taskbars, so the app icon puts it on a dark Selene-violet
disc with a thin Auroria-gold ring; the in-app sidebar logo stays the plain white mark.

Writes:
  icons/logo_source.png        cropped full-resolution mark (square, small margin)
  assets/logo.png              256 px plain white mark (sidebar)
  app-icon.png, icons/app_icon_source.png   1024 px app icon
  icons/128x128@2x.png, assets/window-icon.png   256 px app icon (window/taskbar)
  assets/icon.ico (+ icons/icon.ico)   16/24/32/48/64/128/256, each size rendered on its own

Run: python tools/make_icons.py [source.png]
"""
import sys
from pathlib import Path

from PIL import Image, ImageDraw

ROOT = Path(__file__).resolve().parents[1]
SRC = Path(sys.argv[1]) if len(sys.argv) > 1 else Path("C:/Users/lorri/Documents/RosaceBrand/rosace_logo_white.png")
PLATE = (20, 13, 57, 255)  # Selene violet
GOLD = (202, 162, 73, 255)  # Auroria gold
ICO_SIZES = [16, 24, 32, 48, 64, 128, 256]


def mark() -> Image.Image:
    """The source mark, RGBA, cropped to its content in a centred square with a 2% margin."""
    im = Image.open(SRC).convert("RGBA")
    x0, y0, x1, y1 = im.getchannel("A").point(lambda a: 255 if a > 8 else 0).getbbox()
    side = round(max(x1 - x0, y1 - y0) * 1.04)
    out = Image.new("RGBA", (side, side))
    crop = im.crop((x0, y0, x1, y1))
    out.paste(crop, ((side - crop.width) // 2, (side - crop.height) // 2))
    return out


def app_icon(m: Image.Image, size: int) -> Image.Image:
    """Mark on a violet disc + gold ring, drawn 4x and downsampled (smooth edges at any size)."""
    ss = 4
    n = size * ss
    im = Image.new("RGBA", (n, n))
    d = ImageDraw.Draw(im)
    pad = max(1, round(n * 0.01))
    small = size <= 24
    d.ellipse((pad, pad, n - 1 - pad, n - 1 - pad), fill=PLATE)
    if not small:
        ring = max(ss, round(n * 0.028))
        inset = pad + round(n * 0.035)
        d.ellipse((inset, inset, n - 1 - inset, n - 1 - inset), outline=GOLD, width=ring)
    # Tiny sizes: the mark fills more of the disc so the quatrefoil stays legible.
    frac = 0.86 if small else 0.74
    ms = round(n * frac)
    im.alpha_composite(m.resize((ms, ms), Image.LANCZOS), ((n - ms) // 2, (n - ms) // 2))
    return im.resize((size, size), Image.LANCZOS)


def main() -> None:
    m = mark()
    m.save(ROOT / "icons/logo_source.png", optimize=True)
    m.resize((256, 256), Image.LANCZOS).save(ROOT / "assets/logo.png", optimize=True)
    big = app_icon(m, 1024)
    big.save(ROOT / "app-icon.png", optimize=True)
    big.save(ROOT / "icons/app_icon_source.png", optimize=True)
    i256 = app_icon(m, 256)
    i256.save(ROOT / "icons/128x128@2x.png", optimize=True)
    i256.save(ROOT / "assets/window-icon.png", optimize=True)
    frames = [app_icon(m, s) for s in ICO_SIZES]
    for out in (ROOT / "assets/icon.ico", ROOT / "icons/icon.ico"):
        frames[-1].save(out, format="ICO", sizes=[(s, s) for s in ICO_SIZES], append_images=frames[:-1])
    print(f"mark {m.size} -> icons written; ico sizes {ICO_SIZES}")


if __name__ == "__main__":
    main()
