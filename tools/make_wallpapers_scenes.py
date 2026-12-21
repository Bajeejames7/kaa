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


def ridge(seed, rough=0.55, octaves=10):
    r = np.random.default_rng(seed)
    x = np.linspace(0, 1, W, dtype=np.float32)
    y = np.zeros(W, np.float32)
    a = 1.0
    for o in range(octaves):
        n = 2 ** (o + 1) + 1
        pts = r.uniform(-1, 1, n).astype(np.float32)
        y += a * np.interp(x, np.linspace(0, 1, n), pts)
        a *= rough
    return y / np.abs(y).max()


def fill(img, crest, col, aa=1.2):
    c = crest[None, :]
    inside = sm(c - aa / H, c + aa / H, v)[..., None]
    return img * (1 - inside) + col * inside


def depth_of(crest, span):
    return np.clip((v - crest[None, :]) / span, 0, 1)[..., None]


def stars(img, seed, n, top=0.6):
    r = np.random.default_rng(seed)
    xs = r.integers(1, W - 1, n)
    ys = (r.random(n) ** 1.6 * top * H).astype(int) + 1
    b = r.random(n) ** 3
    for x, y, bb in zip(xs, ys, b):
        img[y - 1:y + 1, x - 1:x + 1] += 0.3 + 0.7 * bb
    return img


def save(img, name, seed=1):
    r = np.random.default_rng(seed)
    img = img + (r.random(img.shape, dtype=np.float32) - 0.5) / 255 * 2
    Image.fromarray((np.clip(img, 0, 1) * 255 + 0.5).astype(np.uint8)).save(os.path.join(out, name), quality=95)


# 1 Starry peaks: moonlit jagged ranges, stars, mist
img = grad([(0, '03050f'), (0.45, '0b1636'), (0.75, '1d3260'), (1, '2b4a7c')], v)
img = stars(img, 3, 1400, 0.55)
d = np.sqrt(((u - 0.78) * 1.78) ** 2 + (v - 0.2) ** 2)
img += hexc('cfe0ff') * sm(0.032, 0.029, d)[..., None] * 0.95
img += hexc('9ab8ff') * np.exp(-(d / 0.12) ** 2)[..., None] * 0.18
for i, (base, amp, ct, cb, s) in enumerate([(0.52, 0.12, '2e4675', '1b2d55', 5), (0.62, 0.10, '1f3461', '132246', 8),
                                            (0.72, 0.09, '15264c', '0c1834', 11), (0.83, 0.07, '0b1630', '060c1d', 14)]):
    cr = base - amp * 1.6 * (0.5 + 0.5 * ridge(s, 0.5, 7))
    dep = depth_of(cr, 0.3)
    img = fill(img, cr, hexc(ct) + (hexc(cb) - hexc(ct)) * dep)
    img += np.exp(-((v - cr[None, :]) / 0.0012) ** 2)[..., None] * hexc('9fbfff') * 0.25
save(img, 'kaa-starry-peaks.jpg', 3)

# 2 Golden dunes: crisp lit and shadow faces
img = grad([(0, '2b1b4a'), (0.35, 'c0567a'), (0.6, 'f59b6a'), (0.75, 'ffd39a'), (1, 'ffe9c4')], v * 1.35)
d = np.sqrt(((u - 0.3) * 1.78) ** 2 + (v - 0.5) ** 2)
img += hexc('fff2c8') * sm(0.05, 0.045, d)[..., None] * 0.9 + hexc('ffcf8a') * np.exp(-(d / 0.2) ** 2)[..., None] * 0.3
r = np.random.default_rng(21)
X = np.linspace(0, 1, W, dtype=np.float32)
for i in range(6):
    base = 0.55 + i * 0.08
    ph = r.uniform(0, 6.3)
    f = r.uniform(1.2, 2.6)
    cr = base - 0.05 * np.sin(X * np.pi * f + ph) - 0.02 * np.sin(X * np.pi * f * 3.1 + ph * 2)
    lit = np.clip(-np.gradient(cr) * 900, -1, 1)[None, :, None]
    t = i / 5
    top = np.array([0.95, 0.62, 0.40]) * (1 - t) + np.array([0.55, 0.25, 0.22]) * t
    dep = depth_of(cr, 0.25)
    col = top[None, None, :] * (1 - 0.45 * dep) * (1 + 0.28 * lit)
    col = col + np.exp(-((v - cr[None, :]) / 0.0025) ** 2)[..., None] * hexc('ffe1b0') * 0.35
    img = fill(img, cr, col.astype(np.float32))
save(img, 'kaa-golden-dunes.jpg', 21)

# 3 Mirror lake: hills reflected in still water
hz = 0.62
img = grad([(0, '0f1c3d'), (0.5, '3b4f8f'), (0.8, 'd98fa0'), (1, 'f6c7a8')], v / hz)
for base, amp, ct, cb, s in [(0.50, 0.10, '5b5f9c', '3f437a', 31), (0.56, 0.08, '3c3f72', '272a55', 33),
                             (0.60, 0.05, '232650', '15173a', 35)]:
    cr = base - amp * (0.5 + 0.5 * ridge(s, 0.5, 8))
    dep = depth_of(cr, 0.3)
    img = fill(img, cr, hexc(ct) + (hexc(cb) - hexc(ct)) * dep)
h0 = int(hz * H)
for y in range(h0, H):
    src = h0 - (y - h0) - 1
    if src < 0:
        img[y] = hexc('0a1430')
        continue
    row = np.roll(img[src], int(3 * np.sin(y * 0.9)), axis=0)
    img[y] = row * 0.78 + hexc('0a1430') * 0.22
img += ((np.sin(v * H * 0.55) * 0.5 + 0.5) * (v > hz) * 0.05)[..., None]
img[h0:h0 + 2] += 0.25
save(img, 'kaa-mirror-lake.jpg', 31)

# 4 Coastal sunset: horizon, sun disc, glitter path, cliffs
hz = 0.68
img = grad([(0, '1a1440'), (0.4, '7a2f6b'), (0.62, 'f26b5b'), (0.7, 'ffb46b'), (1, 'ffd9a0')], v / 0.7)
d = np.sqrt(((u - 0.58) * 1.78) ** 2 + (v - 0.62) ** 2)
img += hexc('fff0c0') * (sm(0.06, 0.056, d) * (v < hz))[..., None]
sea = grad([(0, '3a2a6a'), (1, '0d1030')], (v - hz) / 0.32)
img = np.where((v >= hz)[..., None], sea, img)
r = np.random.default_rng(41)
glit = np.exp(-((u - 0.58) / (0.02 + 0.25 * np.clip(v - hz, 0, 1))) ** 2) * (v > hz)
g = r.random((H, W)).astype(np.float32) > 0.985
img += (glit * g)[..., None] * hexc('ffd890') * 0.9
img += np.exp(-((v - hz) / 0.002) ** 2)[..., None] * 0.3
cl = 0.47 + 0.025 * ridge(43, 0.55, 8) + 0.7 * sm(0.22, 0.40, X) + 0.05 * X
cliff = sm(cl[None, :] - 1 / H, cl[None, :] + 1 / H, v)[..., None]
img = img * (1 - cliff) + hexc('120c25') * cliff
save(img, 'kaa-coastal-sunset.jpg', 41)

# Preview sheet
fs = ['kaa-starry-peaks', 'kaa-golden-dunes', 'kaa-mirror-lake', 'kaa-coastal-sunset']
c = Image.new('RGB', (3 * 480 + 20, 2 * 270 + 10), 'white')
for i, f in enumerate(fs):
    c.paste(Image.open(os.path.join(out, f + '.jpg')).resize((480, 270)), ((i % 3) * 490, (i // 3) * 280))
c.save(sys.argv[2])
print('ok')
