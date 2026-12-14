"""Generate the Crafthost app icon.

The mark is a flat amber tile with three dark server rails and a small amber
status square on each rail. Every Windows size is drawn at its own pixel size,
so the small taskbar and Explorer icons stay sharp and are not a stretched
copy of the 256px bitmap.

Run with Pillow installed:
    py -3 tools/make_icon.py
"""

from pathlib import Path

from PIL import Image, ImageDraw

ROOT = Path(__file__).resolve().parent.parent
ASSETS = ROOT / "assets"
# Windows asks for these sizes in Explorer, the taskbar and Alt-Tab.
SIZES = [16, 20, 24, 32, 40, 48, 64, 128, 256]
# Every PNG the Linux packages install under hicolor/apps. 64 and 128 are the
# sizes a GNOME dock asks for at 1x and 2x scaling.
REPORTED = [16, 32, 48, 64, 128, 256]

AMBER = (217, 164, 65, 255)
# The rails use the same near-black as the app's console surfaces.
DARK = (23, 20, 16, 255)


def draw_mark(size: int) -> Image.Image:
    image = Image.new("RGBA", (size, size), (0, 0, 0, 0))
    draw = ImageDraw.Draw(image)

    # A sharp tile keeps the flat, angular look of the app. The smallest icon
    # uses the full canvas, so Windows does not soften the mark with margins.
    margin = 0 if size <= 16 else max(1, round(size * 0.05))
    draw.rectangle(
        (margin, margin, size - 1 - margin, size - 1 - margin), fill=AMBER
    )

    # Three thick rails with a status square each. The geometry is computed for
    # this exact size, never scaled from another bitmap.
    left = round(size * 0.19)
    right = size - 1 - left
    height = max(2, round(size * 0.13))
    gap = max(1, round(size * 0.05))
    total = 3 * height + 2 * gap
    top = (size - total) // 2
    # At 16px a status square is one pixel and cuts a notch that reads as a
    # checkmark. The smallest icon keeps the three clean rails instead.
    status = 0 if size <= 16 else max(1, round(size * 0.05))
    inset = max(1, round(size * 0.035))
    for rail in range(3):
        y = top + rail * (height + gap)
        draw.rectangle((left, y, right, y + height - 1), fill=DARK)
        if status:
            status_y = y + (height - status) // 2
            draw.rectangle(
                (
                    left + inset,
                    status_y,
                    left + inset + status - 1,
                    status_y + status - 1,
                ),
                fill=AMBER,
            )
    return image


def main() -> None:
    ASSETS.mkdir(exist_ok=True)
    frames = {size: draw_mark(size) for size in SIZES}
    for size in REPORTED:
        frames[size].save(ASSETS / f"crafthost-{size}.png")

    # ICO entries are written in the order Windows expects. Pillow stores the
    # 256px entry as PNG and the smaller entries as uncompressed bitmaps.
    frames[SIZES[-1]].save(
        ASSETS / "crafthost.ico",
        format="ICO",
        sizes=[(size, size) for size in SIZES],
        append_images=[frames[size] for size in SIZES[:-1]],
    )


if __name__ == "__main__":
    main()
