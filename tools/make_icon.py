"""Generate the Crafthost app icon.

The mark is a green server block: a rounded square with three dark drive bays
and a small power light. It stays readable when Windows downsamples it to 16px
and still has clean geometry at 256px.

Run with Pillow installed:
    py -3 tools/make_icon.py
"""

from pathlib import Path

from PIL import Image, ImageDraw

ROOT = Path(__file__).resolve().parent.parent
ASSETS = ROOT / "assets"
SIZES = [16, 20, 24, 32, 40, 48, 64, 128, 256]
MASTER = 1024


def rounded(draw, box, radius, fill):
    draw.rounded_rectangle(box, radius=radius, fill=fill)


def draw_mark() -> Image.Image:
    image = Image.new("RGBA", (MASTER, MASTER), (0, 0, 0, 0))
    draw = ImageDraw.Draw(image)

    # Green body. The slight inset leaves a transparent margin so the rounded
    # corners read cleanly against both light and dark taskbars.
    rounded(draw, (54, 54, 970, 970), 210, "#68C45C")

    # A darker bottom edge gives the flat mark a little depth without adding
    # detail that disappears at 16px.
    rounded(draw, (54, 760, 970, 970), 210, "#4F9F47")
    rounded(draw, (54, 54, 970, 900), 210, "#68C45C")

    # Three drive bays. They are deliberately thick and widely spaced so the
    # 16px rendering still reads as a server rather than a texture.
    for top in (252, 438, 624):
        rounded(draw, (198, top, 826, top + 142), 46, "#15181C")

    # Power light, bottom right.
    draw.ellipse((716, 806, 800, 890), fill="#B9F3A9")

    return image


def main() -> None:
    ASSETS.mkdir(exist_ok=True)
    master = draw_mark()
    master.resize((256, 256), Image.Resampling.LANCZOS).save(
        ASSETS / "crafthost-256.png"
    )

    frames = [
        master.resize((size, size), Image.Resampling.LANCZOS) for size in SIZES
    ]
    frames[-1].save(
        ASSETS / "crafthost.ico",
        format="ICO",
        sizes=[(size, size) for size in SIZES],
        append_images=frames[:-1],
    )


if __name__ == "__main__":
    main()
