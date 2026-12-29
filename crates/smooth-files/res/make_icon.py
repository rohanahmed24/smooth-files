#!/usr/bin/env python3
"""Generate the original Smooth Files icon. Pure artwork, no upstream assets.

Requires Pillow only to regenerate the committed .ico; the binary embeds the .ico directly.
"""
from PIL import Image, ImageDraw, ImageFilter

S = 1024
img = Image.new("RGBA", (S, S), (0, 0, 0, 0))

# Fluent tile: rounded blue square with a restrained vertical gradient.
tile = Image.new("RGBA", (S, S), (0, 0, 0, 0))
px = tile.load()
for y in range(S):
    t = max(0.0, min(1.0, (y - 70) / 884.0))
    r = int(79 + (39 - 79) * t)
    g = int(144 + (103 - 144) * t)
    b = int(255 + (236 - 255) * t)
    for x in range(S):
        px[x, y] = (r, g, b, 255)
mask = Image.new("L", (S, S), 0)
ImageDraw.Draw(mask).rounded_rectangle((62, 62, 962, 962), radius=212, fill=255)
img.alpha_composite(Image.composite(tile, Image.new("RGBA", (S, S), (0, 0, 0, 0)), mask))

d = ImageDraw.Draw(img, "RGBA")
# Soft depth shadow under the folder.
shadow = Image.new("RGBA", (S, S), (0, 0, 0, 0))
ImageDraw.Draw(shadow).rounded_rectangle((200, 398, 824, 744), radius=84, fill=(10, 31, 74, 96))
shadow = shadow.filter(ImageFilter.GaussianBlur(26))
img.alpha_composite(shadow)

# Folder silhouette: back tab, body, then a sleeker inner panel.
d.rounded_rectangle((242, 292, 584, 452), radius=56, fill=(232, 242, 255, 255))
d.rounded_rectangle((190, 356, 834, 728), radius=78, fill=(255, 255, 255, 255))
d.rounded_rectangle((190, 442, 834, 728), radius=78, fill=(241, 247, 255, 255))
# Crisp top highlight and small blue document accent.
d.rounded_rectangle((214, 380, 810, 406), radius=14, fill=(255, 255, 255, 190))
d.rounded_rectangle((300, 520, 724, 548), radius=14, fill=(47, 111, 232, 62))
d.rounded_rectangle((300, 590, 628, 618), radius=14, fill=(47, 111, 232, 45))
d.rounded_rectangle((300, 660, 524, 688), radius=14, fill=(47, 111, 232, 34))

# Trim transparent padding and emit multi-resolution ICO.
img.resize((256, 256), Image.LANCZOS).save(
    "res/smooth-files.ico",
    format="ICO",
    sizes=[(16, 16), (20, 20), (24, 24), (32, 32), (40, 40), (48, 48), (64, 64), (128, 128), (256, 256)],
)
print("wrote res/smooth-files.ico")
