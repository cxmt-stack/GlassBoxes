"""Draws the GlassBoxes icon and writes assets/glassboxes.ico (16-256 px)
plus a 256 px PNG preview. Run: python assets/make_icon.py"""

from pathlib import Path

from PIL import Image, ImageChops, ImageDraw, ImageFilter

S = 1024  # drawn large, then scaled down for each size
HERE = Path(__file__).resolve().parent


def rounded(size, box, radius, fill=255):
    m = Image.new("L", size, 0)
    ImageDraw.Draw(m).rounded_rectangle(box, radius=radius, fill=fill)
    return m


def gradient(size, top, bottom, diagonal=False):
    w, h = size
    g = Image.new("RGBA", size)
    px = g.load()
    for y in range(h):
        for x in range(w):
            t = ((x + y) / (w + h)) if diagonal else y / h
            px[x, y] = tuple(int(top[i] + (bottom[i] - top[i]) * t) for i in range(4))
    return g


def draw():
    img = Image.new("RGBA", (S, S), (0, 0, 0, 0))

    # Background: a deep blue-to-violet squircle, like a dark desktop.
    pad = 40
    bg_box = (pad, pad, S - pad, S - pad)
    bg = gradient((S, S), (40, 72, 190, 255), (88, 40, 160, 255), diagonal=True)
    bg_mask = rounded((S, S), bg_box, 230)
    img.paste(bg, (0, 0), bg_mask)

    # A soft glow in the upper left, as if lit from above.
    glow = Image.new("L", (S, S), 0)
    ImageDraw.Draw(glow).ellipse((-200, -260, 640, 520), fill=120)
    glow = glow.filter(ImageFilter.GaussianBlur(120))
    glow = ImageChops.multiply(glow, bg_mask)
    img = Image.alpha_composite(img, Image.merge("RGBA", (*[Image.new("L", (S, S), 255)] * 3, glow)))

    # Four frosted glass tiles: the boxes.
    gap = 52
    inner = 168
    tile = (S - 2 * inner - gap) // 2
    for row in range(2):
        for col in range(2):
            x0 = inner + col * (tile + gap)
            y0 = inner + row * (tile + gap)
            box = (x0, y0, x0 + tile, y0 + tile)
            r = 64
            # Drop shadow under each tile.
            sh = rounded((S, S), (box[0], box[1] + 18, box[2], box[3] + 18), r, 110)
            sh = sh.filter(ImageFilter.GaussianBlur(22))
            img = Image.alpha_composite(img, Image.merge("RGBA", (*[Image.new("L", (S, S), 10)] * 3, sh)))
            # Glass body: brighter in the top-left tile, like the active box.
            strength = 120 if (row, col) == (0, 0) else 78
            body = gradient((S, S), (255, 255, 255, strength), (255, 255, 255, int(strength * 0.45)))
            m = rounded((S, S), box, r)
            layer = Image.new("RGBA", (S, S), (0, 0, 0, 0))
            layer.paste(body, (0, 0), m)
            img = Image.alpha_composite(img, layer)
            # Sheen across the top third of the glass.
            sheen = rounded((S, S), (box[0] + 10, box[1] + 10, box[2] - 10, box[1] + tile // 2), r - 10, 70)
            sheen = sheen.filter(ImageFilter.GaussianBlur(10))
            sheen = ImageChops.multiply(sheen, m)
            img = Image.alpha_composite(img, Image.merge("RGBA", (*[Image.new("L", (S, S), 255)] * 3, sheen)))
            # Hairline edge.
            edge = Image.new("L", (S, S), 0)
            ImageDraw.Draw(edge).rounded_rectangle(box, radius=r, outline=170, width=7)
            img = Image.alpha_composite(img, Image.merge("RGBA", (*[Image.new("L", (S, S), 255)] * 3, edge)))
            # Little "app icon" dots inside the active tile.
            if (row, col) == (0, 0):
                d = ImageDraw.Draw(img)
                s = tile // 5
                for i in range(2):
                    for j in range(2):
                        cx = x0 + tile // 2 + (i - 0.5) * s * 1.6
                        cy = y0 + tile // 2 + (j - 0.5) * s * 1.6
                        d.rounded_rectangle((cx - s / 2, cy - s / 2, cx + s / 2, cy + s / 2), radius=s // 3,
                                            fill=(255, 255, 255, 235))

    # Outer hairline on the squircle.
    edge = Image.new("L", (S, S), 0)
    ImageDraw.Draw(edge).rounded_rectangle(bg_box, radius=230, outline=90, width=6)
    img = Image.alpha_composite(img, Image.merge("RGBA", (*[Image.new("L", (S, S), 255)] * 3, edge)))
    return img


def main():
    big = draw()
    sizes = [16, 20, 24, 32, 40, 48, 64, 128, 256]
    frames = [big.resize((n, n), Image.LANCZOS) for n in sizes]
    frames[-1].save(HERE / "glassboxes.png")
    frames[-1].save(HERE / "glassboxes.ico", format="ICO", sizes=[(n, n) for n in sizes], append_images=frames[:-1])
    print("wrote", HERE / "glassboxes.ico")


if __name__ == "__main__":
    main()
