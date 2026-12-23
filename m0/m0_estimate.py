"""M0: size estimate for the SCX design vs WebP lossless. Not a codec: it tokenizes exactly as the
design says and sums the ideal static-entropy cost (order-0 per context) plus table/palette overhead.
A real rANS coder lands within ~1-2% of this.

Design under test
  1. Classify TxT tiles: PHOTO (gradient predictor + entropy) vs PALETTE-LZ, pick cheaper.
  2. Global palette built from non-photo pixels only, ranked by frequency.
  3. One LZ pass over the whole image in raster order (matches may reach anywhere earlier).
     Photo pixels are skipped (decoded first by the photo coder), but matches may run over them.
     Match sources: left run, up, 4 recent distances, hash chain.
  4. Far distances coded 1D (hybrid uint + raw bits) or 2D (dy, dx entropy-coded).

usage: python3 m0_estimate.py SHOTS_DIR [--tile 128] [--depth 16] [--d2 1] [--photo 1]
"""
import argparse, glob, os, time, math
import numpy as np, imagecodecs as ic
from numba import njit
from PIL import Image

@njit(cache=True)
def hybrid(v):
    """JXL-style hybrid uint -> (token, n_extra_bits)."""
    if v < 16:
        return v, 0
    n = 0
    t = v
    while t > 1:
        t >>= 1
        n += 1
    m = (v >> (n - 1)) & 1
    return 16 + (n - 4) * 2 + m, n - 1

@njit(cache=True)
def mlen(a, i, j, n):
    L = 0
    while i + L < n and L < 65535 and a[j + L] == a[i + L]:
        L += 1
    return L

@njit(cache=True)
def hsh(a, i):
    x = (np.uint64(a[i]) * np.uint64(2654435761)) ^ (np.uint64(a[i + 1]) * np.uint64(40503)) \
        ^ (np.uint64(a[i + 2]) * np.uint64(97)) ^ np.uint64(a[i + 3])
    x ^= x >> np.uint64(17)
    return np.int64(x & np.uint64((1 << 16) - 1))

@njit(cache=True)
def tokenize(key, lit, mask, w, depth, sym_cnt, dist_cnt, far_d, K):
    """key: packed RGB per pixel (match comparisons); lit: palette rank (literal symbol);
    mask: True = photo pixel (skip). Returns (len_extra_bits, far1d_extra_bits, n_far, n_lit, n_match)."""
    n = key.shape[0]
    head = np.full(1 << 16, -1, np.int64)
    prev = np.full(n, -1, np.int64)
    recent = np.empty(4, np.int64)
    recent[0] = 2; recent[1] = w + 1; recent[2] = w - 1; recent[3] = 2 * w
    G = sym_cnt.shape[1] - 64 - K
    cache = np.full(max(K, 1), -1, np.int64)
    ext_len = 0; ext_far = 0; nfar = 0; nlit = 0; nmatch = 0
    i = 0
    while i < n:
        bl = 0; bd = 0; bcode = -1
        if i >= 1:
            L = mlen(key, i, i - 1, n)
            if L > bl:
                bl = L; bd = 1; bcode = 0
        if i >= w:
            L = mlen(key, i, i - w, n)
            if L > bl:
                bl = L; bd = w; bcode = 1
        for k in range(4):
            d = recent[k]
            if i >= d and d != 1 and d != w:
                L = mlen(key, i, i - d, n)
                if L > bl + 1:
                    bl = L; bd = d; bcode = 2 + k
        if depth > 0 and i + 4 <= n:
            j = head[hsh(key, i)]
            c = 0
            while j >= 0 and c < depth:
                L = mlen(key, i, j, n)
                if L >= 4 and L > bl + 2:
                    bl = L; bd = i - j; bcode = -1
                j = prev[j]
                c += 1
        minlen = 1 if (bcode == 0 or bcode == 1) else (2 if bcode >= 2 else 4)
        if bl < minlen:
            bl = 0
        # lazy step: prefer literal now if 'up' gives a much longer match at i+1
        if bl > 0 and bl < 8 and i + 1 < n and i + 1 >= w:
            if mlen(key, i + 1, i + 1 - w, n) > bl + 2:
                bl = 0

        if bl == 0:
            if mask[i]:
                step = 1  # photo pixel, already known to decoder
            else:
                ctx = 1
                if i >= w and key[i - 1] == key[i - w]:
                    ctx = 0
                hit = -1
                for q in range(K):
                    if cache[q] == key[i]:
                        hit = q
                        break
                if hit >= 0:
                    sym_cnt[ctx, G + 64 + hit] += 1
                    for q in range(hit, 0, -1):
                        cache[q] = cache[q - 1]
                    cache[0] = key[i]
                else:
                    sym_cnt[ctx, lit[i]] += 1
                    if K > 0:
                        for q in range(K - 1, 0, -1):
                            cache[q] = cache[q - 1]
                        cache[0] = key[i]
                nlit += 1
                step = 1
        else:
            ctx = 1
            if i >= w and key[i - 1] == key[i - w]:
                ctx = 0
            t, e = hybrid(bl)
            sym_cnt[ctx, G + t] += 1
            ext_len += e
            if bcode == -1:
                dt, de = hybrid(bd)
                dist_cnt[6 + dt] += 1
                ext_far += de
                far_d[nfar] = bd
                nfar += 1
                recent[3] = recent[2]; recent[2] = recent[1]; recent[1] = recent[0]; recent[0] = bd
            else:
                dist_cnt[bcode] += 1
            nmatch += 1
            step = bl
        if depth > 0:
            e2 = min(i + step, n - 3)
            for p in range(i, e2):
                h = hsh(key, p)
                prev[p] = head[h]
                head[h] = p
        i += step
    return ext_len, ext_far, nfar, nlit, nmatch

def ent(cnt, idbits):
    c = cnt[cnt > 0].astype(np.float64)
    if c.size == 0:
        return 0.0
    return float((c * np.log2(c.sum() / c)).sum()) + c.size * (idbits + 4) + 16

def ent_vals(v):
    if v.size == 0:
        return 0.0
    u, c = np.unique(v, return_counts=True)
    return float((c * np.log2(c.sum() / c)).sum()) + len(u) * 12 + 16

@njit(cache=True)
def ycocg(rgb):
    h, w, _ = rgb.shape
    P = np.empty((3, h, w), np.int32)
    for y in range(h):
        for x in range(w):
            r = np.int32(rgb[y, x, 0]); g = np.int32(rgb[y, x, 1]); b = np.int32(rgb[y, x, 2])
            co = r - b; t = b + (co >> 1); cg = g - t
            P[0, y, x] = t + (cg >> 1); P[1, y, x] = co; P[2, y, x] = cg
    return P

@njit(cache=True)
def photo_code(P, variant, cnt):
    """variant 0: clamped gradient, 4 activity ctx (current M0)
       variant 1: clamped gradient, ctx = quantized (activity, |residual of W| + |residual of N|) 4x4
       variant 2: variant 1 + chroma ctx includes |Y residual| at same pixel"""
    C, h, w = P.shape
    R = np.zeros((C, h, w), np.int32)
    extra = 0
    for ch in range(C):
        for y in range(h):
            for x in range(w):
                N = P[ch, y - 1, x] if y > 0 else (P[ch, y, x - 1] if x > 0 else 0)
                W_ = P[ch, y, x - 1] if x > 0 else N
                NW = P[ch, y - 1, x - 1] if (x > 0 and y > 0) else N
                lo = min(N, W_); hi = max(N, W_)
                pred = min(max(N + W_ - NW, lo), hi)
                r = P[ch, y, x] - pred
                R[ch, y, x] = r
                u = 2 * r if r >= 0 else -2 * r - 1
                act = abs(N - NW) + abs(W_ - NW)
                qa = 0 if act == 0 else (1 if act < 4 else (2 if act < 16 else 3))
                if variant == 0:
                    c = qa
                else:
                    e = (abs(R[ch, y, x - 1]) if x > 0 else 0) + (abs(R[ch, y - 1, x]) if y > 0 else 0)
                    qe = 0 if e == 0 else (1 if e < 3 else (2 if e < 10 else 3))
                    c = qa * 4 + qe
                    if variant == 2 and ch > 0:
                        ry = abs(R[0, y, x])
                        c = c * 3 + (0 if ry == 0 else (1 if ry < 4 else 2))
                t, eb = hybrid(u)
                cnt[ch, c, t] += 1
                extra += eb
    return extra


def photo_tile(tile_rgb):
    """PHOTO v2 data bits (no table) + counts; tables are shared image-wide."""
    cnt = np.zeros((3, 48, 64), np.int64)
    extra = float(photo_code(ycocg(tile_rgb), 2, cnt))
    data = 0.0
    for ch in range(3):
        for c in range(48):
            x = cnt[ch, c][cnt[ch, c] > 0].astype(np.float64)
            if x.size:
                data += float((x * np.log2(x.sum() / x)).sum())
    return extra + data, cnt

def estimate(rgb, T, depth, d2, use_photo):
    H, W, _ = rgb.shape
    key = ((rgb[..., 0].astype(np.uint32) << 16) | (rgb[..., 1].astype(np.uint32) << 8) | rgb[..., 2])
    mask = np.zeros((H, W), np.bool_)
    bits_photo = 0.0; ntiles = nphoto = 0
    gph = np.zeros((3, 48, 64), np.int64)
    t0 = time.perf_counter()
    for y0 in range(0, H, T):
        for x0 in range(0, W, T):
            ntiles += 1
            if not use_photo:
                continue
            k = key[y0:y0 + T, x0:x0 + T]
            ncol = len(np.unique(k))
            if ncol < PTHR * k.size:
                continue
            pb, pc = photo_tile(np.ascontiguousarray(rgb[y0:y0 + T, x0:x0 + T]))
            proxy = 8 * len(ic.zstd_encode(np.ascontiguousarray(k).tobytes(), level=3)) * PSCALE
            if pb < proxy:
                mask[y0:y0 + T, x0:x0 + T] = True; bits_photo += pb; nphoto += 1; gph += pc
    # palette from non-photo pixels
    kv = key.ravel(); mv = mask.ravel()
    pal, inv = np.unique(kv[~mv], return_inverse=True)
    G = max(1, len(pal))
    cnts = np.bincount(inv, minlength=G); order = np.argsort(-cnts, kind="stable")
    rank = np.empty_like(order); rank[order] = np.arange(len(order))
    lit = np.zeros(kv.size, np.int64); lit[~mv] = rank[inv]
    palbits = 8 * len(ic.zstd_encode(pal[order].astype(">u4").tobytes(), level=19)) if len(pal) else 0
    idbits = max(1, math.ceil(math.log2(G + 64)))
    sym = np.zeros((2, G + 64 + CACHE), np.int64); dist = np.zeros(70, np.int64); far = np.zeros(kv.size, np.int64)
    ext_len, ext_far, nfar, nlit, nmatch = tokenize(np.ascontiguousarray(kv), lit, np.ascontiguousarray(mv), W, depth, sym, dist, far, CACHE)
    far = far[:nfar]
    if d2:
        dy = (far + W // 2) // W; dx = dy * W - far
        far_bits = ent_vals(dy) + ent_vals(dx)
        dist[6] = dist[6:].sum(); dist[7:] = 0
    else:
        far_bits = float(ext_far)
    bits_lz = ent(sym[0], idbits) + ent(sym[1], idbits) + ent(dist, 7) + ext_len + far_bits
    if nphoto:
        bits_photo += sum(np.count_nonzero(gph[ch, c]) * 10 + 8 for ch in range(3) for c in range(48) if gph[ch, c].any())
    total = 256 + palbits + bits_lz + bits_photo + ntiles * 2  # header + tile mode bits
    return total, dict(G=G, tiles=ntiles, photo=nphoto, lit=nlit, match=nmatch, far=nfar,
                       pal=palbits, lz=bits_lz, ph=bits_photo, t=time.perf_counter() - t0)

def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("shots"); ap.add_argument("--tile", type=int, default=128)
    ap.add_argument("--depth", type=int, default=16); ap.add_argument("--d2", type=int, default=1)
    ap.add_argument("--photo", type=int, default=1); ap.add_argument("--cache", type=int, default=0); ap.add_argument("--pthr", type=float, default=0.05); ap.add_argument("--pscale", type=float, default=0.75); ap.add_argument("--quiet", action="store_true")
    a = ap.parse_args()
    global CACHE, PTHR, PSCALE; CACHE = a.cache; PTHR = a.pthr; PSCALE = a.pscale
    per = {}; TP = TS = TW = TT = 0
    for f in sorted(glob.glob(a.shots + "/*.png")):
        rgb = np.ascontiguousarray(np.asarray(Image.open(f).convert("RGB")))
        px = rgb.shape[0] * rgb.shape[1]
        bits, st = estimate(rgb, a.tile, a.depth, a.d2, a.photo)
        webp = 8 * len(ic.webp_encode(rgb, level=75, lossless=True, method=4))
        cat = os.path.basename(f).split("_")[0]
        p = per.setdefault(cat, [0, 0, 0]); p[0] += px; p[1] += bits; p[2] += webp
        TP += px; TS += bits; TW += webp; TT += st["t"]
        if not a.quiet:
            print(f"{os.path.basename(f):12} G={st['G']:6d} photo={st['photo']:3d}/{st['tiles']:<4d} scx={bits/px:.3f} webp={webp/px:.3f} {100*(bits/webp-1):+6.1f}%  "
                  f"[pal {st['pal']/px:.3f} lz {st['lz']/px:.3f} photo {st['ph']/px:.3f}]")
    print(f"\ntile={a.tile} depth={a.depth} d2={a.d2} photo={a.photo} cache={a.cache}")
    for c, (px, b, w) in sorted(per.items()):
        print(f"  {c:6} scx {b/px:.3f} bpp  webp {w/px:.3f}  {100*(b/w-1):+6.1f}%")
    print(f"  ALL    scx {TS/TP:.3f} bpp  webp {TW/TP:.3f}  {100*(TS/TW-1):+6.1f}%   (prototype {TP/TT/1e6:.1f} Mpx/s, python+numba, not representative)")

if __name__ == "__main__":
    main()
