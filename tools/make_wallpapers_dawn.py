"""More wallpapers in the exact 'Tahoe Dawn' recipe James loves:
soft gradient sky, glowing low sun, 5-6 layered hills with a light rim on each crest."""
import numpy as np, sys, os
from PIL import Image

W, H = 2560, 1440
out = sys.argv[1]
yy, xx = np.mgrid[0:H, 0:W].astype(np.float32)
u, v = xx / W, yy / H


def hexc(h):
    return np.array([int(h[i:i + 2], 16) for i in (0, 2, 4)], np.float32) / 255


def sm(e0, e1, x):
    t = np.clip((x - e0) / (e1 - e0), 0, 1)
    return t * t * (3 - 2 * t)


def grad(stops, t):
    t = np.clip(t, 0, 1)
    img = np.zeros(t.shape + (3,), np.float32)
    for (p0, c0), (p1, c1) in zip(stops, stops[1:]):
        m = (t >= p0) & (t <= p1)
        k = ((t - p0) / max(p1 - p0, 1e-6))[m]
        img[m] = hexc(c0) + (hexc(c1) - hexc(c0)) * k[:, None]
    return img


def hills(name, sky, sun, glow, cols, rim, seed, sunx, suny):
    rng = np.random.default_rng(seed)
    img = grad(sky, v * 1.05)
    d = np.sqrt(((u - sunx) * 1.78) ** 2 + (v - suny) ** 2)
    img += hexc(glow) * np.exp(-(d / 0.16) ** 2)[..., None] * sun
    n = len(cols)
    for i, (ct, cb) in enumerate(cols):
        base = 0.56 + i * (0.38 / n)
        amp = 0.028 + 0.005 * i
        f = rng.uniform(1.4, 2.8)
        ph = rng.uniform(0, 6.3)
        crest = base + amp * np.sin(u * np.pi * f + ph) + amp * 0.45 * np.sin(u * np.pi * f * 2.7 + ph * 1.9) \
            + amp * 0.2 * np.sin(u * np.pi * f * 6.1 + ph)
        inside = sm(crest - 0.0015, crest + 0.0015, v)
        depth = np.clip((v - crest) / 0.25, 0, 1)
        col = hexc(ct) + (hexc(cb) - hexc(ct)) * depth[..., None]
        col = col + (np.exp(-((v - crest) / 0.004) ** 2) * 0.16)[..., None] * hexc(rim)
        img = img * (1 - inside[..., None]) + col * inside[..., None]
    img = img + (rng.random(img.shape, dtype=np.float32) - 0.5) / 255 * 2.2
    Image.fromarray((np.clip(img, 0, 1) * 255 + 0.5).astype(np.uint8)).save(os.path.join(out, name), quality=95)


S = [
    # name, sky stops, sun strength, glow, hill (top,bottom) colours front-to-back order, rim, seed, sun x, sun y
    ('kaa-lilac-morning.jpg', [(0, '2a2f6e'), (0.4, '7b78c9'), (0.66, 'f1b3c8'), (0.86, 'ffd9c2'), (1, 'fff0dc')], 0.5, 'fff3e0',
     [('b19ad6', '8d79c0'), ('927dc4', '6f5fa9'), ('7563ad', '554890'), ('594b93', '3e3474'), ('3f3576', '2a2357'), ('2a2356', '1a163b')],
     'fff2e6', 101, 0.70, 0.60),
    ('kaa-rose-valley.jpg', [(0, '3a1d4f'), (0.4, '9a4f86'), (0.65, 'f39aa6'), (0.85, 'ffcfb4'), (1, 'ffe8d4')], 0.45, 'ffe2cc',
     [('d58aa4', 'b06b8e'), ('b06b8e', '8c5279'), ('8a5277', '693d62'), ('663c5d', '4a2a47'), ('472a45', '2f1b30')],
     'ffe6d8', 202, 0.40, 0.58),
    ('kaa-periwinkle-dawn.jpg', [(0, '18265c'), (0.42, '5872c4'), (0.66, 'b9b6e8'), (0.86, 'f6d2d8'), (1, 'fde9e0')], 0.5, 'fff6ee',
     [('8fa0dc', '6f80c6'), ('7383c8', '5666ae'), ('5a69b0', '414f93'), ('424f94', '2f3a75'), ('2e3a74', '1f2756')],
     'f4f0ff', 303, 0.55, 0.62),
    ('kaa-peach-hills.jpg', [(0, '2c2a63'), (0.38, '8a6cb8'), (0.62, 'f7a99a'), (0.82, 'ffd3a6'), (1, 'ffeccc')], 0.55, 'fff0d0',
     [('e3a39b', 'c48389'), ('c08289', 'a06779'), ('9b6779', '7b4f68'), ('764d66', '573752'), ('51344f', '362238'), ('342136', '201424')],
     'fff0dc', 404, 0.28, 0.57),
    ('kaa-twilight-mauve.jpg', [(0, '121433'), (0.4, '3d3a7c'), (0.66, 'a876b0'), (0.86, 'f0b6b8'), (1, 'f9d8cc')], 0.4, 'ffd6d0',
     [('8a6aa8', '6c5292'), ('6e5494', '533f7b'), ('544080', '3d2e66'), ('3c2e66', '2a204e'), ('2a2050', '1a1436')],
     'ffd8e4', 505, 0.80, 0.60),
    ('kaa-golden-lavender.jpg', [(0, '262a60'), (0.4, '6d6ab5'), (0.64, 'e9b0b0'), (0.82, 'ffd59a'), (1, 'fff0c8')], 0.6, 'fff4d0',
     [('a294cf', '8274b9'), ('8576bb', '675aa0'), ('6a5ca3', '4f4488'), ('4f4489', '3a316c'), ('39316d', '262050')],
     'fff2d8', 606, 0.62, 0.58),
]
for args in S:
    hills(*args)

c = Image.new('RGB', (3 * 480 + 20, 2 * 270 + 10), 'white')
for i, a in enumerate(S):
    c.paste(Image.open(os.path.join(out, a[0])).resize((480, 270)), ((i % 3) * 490, (i // 3) * 280))
c.save(sys.argv[2])
print('ok')
