"""Generate crisp supersampled DeskPad launchpad icons (.ico and MSIX PNGs) using only stdlib."""
import math
import os
import struct
import zlib

ASSETS_DIR = os.path.dirname(os.path.abspath(__file__))


def clamp(v: float, lo: float = 0.0, hi: float = 1.0) -> float:
    return lo if v < lo else (hi if v > hi else v)


def smoothstep(edge0: float, edge1: float, x: float) -> float:
    t = clamp((x - edge0) / (edge1 - edge0))
    return t * t * (3.0 - 2.0 * t)


def sdf_rounded_rect(px: float, py: float, cx: float, cy: float, hw: float, hh: float, r: float) -> float:
    qx = abs(px - cx) - hw + r
    qy = abs(py - cy) - hh + r
    out_d = math.hypot(max(qx, 0.0), max(qy, 0.0))
    in_d = min(max(qx, qy), 0.0)
    return out_d + in_d - r


def blend_over(dst, src):
    dr, dg, db, da = dst
    sr, sg, sb, sa = src
    out_a = sa + da * (1.0 - sa)
    if out_a <= 1e-6:
        return (0.0, 0.0, 0.0, 0.0)
    out_r = (sr * sa + dr * da * (1.0 - sa)) / out_a
    out_g = (sg * sa + dg * da * (1.0 - sa)) / out_a
    out_b = (sb * sa + db * da * (1.0 - sa)) / out_a
    return (out_r, out_g, out_b, out_a)


def sample_icon(u: float, v: float, aa: float):
    # u, v in [0, 1]
    # Rounded squircle-like outer glass tile
    col = (0.0, 0.0, 0.0, 0.0)

    # Outer tile: margin 0.07 -> half-size 0.43, corner radius 0.20
    d_bg = sdf_rounded_rect(u, v, 0.5, 0.5, 0.43, 0.43, 0.195)
    a_bg = 1.0 - smoothstep(-aa, aa, d_bg)
    if a_bg > 0.0:
        # Smooth modern Win11 / macOS deep sapphire-to-indigo-to-cyan gradient
        t = clamp(0.65 * u + 0.75 * v - 0.15)
        r = 0.13 + (0.29 - 0.13) * t
        g = 0.27 + (0.56 - 0.27) * t
        b = 0.68 + (0.95 - 0.68) * t
        # Subtle top-left gloss highlight
        gloss = clamp(1.0 - math.hypot(u - 0.24, v - 0.18) * 1.35)
        r = clamp(r + 0.18 * gloss * gloss)
        g = clamp(g + 0.22 * gloss * gloss)
        b = clamp(b + 0.16 * gloss * gloss)
        col = blend_over(col, (r, g, b, a_bg))

        # Delicate glass inner rim highlight
        rim = smoothstep(-0.022, -0.008, d_bg) * (1.0 - smoothstep(-0.006, 0.004, d_bg))
        rim_alpha = rim * a_bg * (0.36 * (1.0 - 0.55 * v))
        col = blend_over(col, (1.0, 1.0, 1.0, rim_alpha))

    # 3x3 Launchpad grid tiles inside
    # Distinct subtle pastel-white glass tiles for a signature Launchpad feel
    tile_colors = [
        (0.98, 0.99, 1.00), (0.82, 0.93, 1.00), (0.98, 0.99, 1.00),
        (0.84, 0.95, 1.00), (1.00, 1.00, 1.00), (0.84, 0.95, 1.00),
        (0.98, 0.99, 1.00), (0.82, 0.93, 1.00), (0.98, 0.99, 1.00),
    ]
    positions = [0.275, 0.50, 0.725]
    hw = 0.072
    cr = 0.036

    for row, cy in enumerate(positions):
        for col_idx, cx in enumerate(positions):
            # Subtle drop shadow under each tile
            d_sh = sdf_rounded_rect(u, v, cx, cy + 0.015, hw, hw, cr)
            a_sh = (1.0 - smoothstep(-0.016, 0.020, d_sh)) * 0.22 * a_bg
            if a_sh > 0.001:
                col = blend_over(col, (0.04, 0.08, 0.22, a_sh))

            # Tile body
            d_tile = sdf_rounded_rect(u, v, cx, cy, hw, hw, cr)
            a_tile = 1.0 - smoothstep(-aa, aa, d_tile)
            if a_tile > 0.001:
                tr, tg, tb = tile_colors[row * 3 + col_idx]
                # Slight vertical shading on each micro-tile
                local_v = clamp((v - (cy - hw)) / (2.0 * hw))
                shade = 1.0 - 0.08 * local_v
                col = blend_over(col, (tr * shade, tg * shade, tb * shade, a_tile * 0.96))

    return col


def render_rgba(size: int, ss: int = 4) -> bytes:
    buf = bytearray(size * size * 4)
    aa = 0.65 / size
    inv_ss = 1.0 / (ss * ss)
    idx = 0
    for y in range(size):
        for x in range(size):
            ar = ag = ab = aa_sum = 0.0
            for sy in range(ss):
                v = (y + (sy + 0.5) / ss) / size
                for sx in range(ss):
                    u = (x + (sx + 0.5) / ss) / size
                    r, g, b, a = sample_icon(u, v, aa)
                    ar += r * a
                    ag += g * a
                    ab += b * a
                    aa_sum += a
            a_final = aa_sum * inv_ss
            if a_final > 1e-6:
                r_final = ar * inv_ss / a_final
                g_final = ag * inv_ss / a_final
                b_final = ab * inv_ss / a_final
            else:
                r_final = g_final = b_final = 0.0
            buf[idx] = int(clamp(r_final) * 255.0 + 0.5)
            buf[idx + 1] = int(clamp(g_final) * 255.0 + 0.5)
            buf[idx + 2] = int(clamp(b_final) * 255.0 + 0.5)
            buf[idx + 3] = int(clamp(a_final) * 255.0 + 0.5)
            idx += 4
    return bytes(buf)


def encode_png(width: int, height: int, rgba: bytes) -> bytes:
    def chunk(tag: bytes, data: bytes) -> bytes:
        return struct.pack(">I", len(data)) + tag + data + struct.pack(">I", zlib.crc32(tag + data) & 0xFFFFFFFF)

    raw = bytearray()
    stride = width * 4
    for y in range(height):
        raw.append(0)  # Filter None
        raw.extend(rgba[y * stride : (y + 1) * stride])

    ihdr = struct.pack(">IIBBBBB", width, height, 8, 6, 0, 0, 0)
    idat = zlib.compress(bytes(raw), level=9)
    return b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", ihdr) + chunk(b"IDAT", idat) + chunk(b"IEND", b"")


def write_png(path: str, size: int) -> bytes:
    ss = 4 if size <= 128 else 2
    png = encode_png(size, size, render_rgba(size, ss=ss))
    with open(path, "wb") as f:
        f.write(png)
    return png


def write_ico(path: str, sizes):
    images = []
    for s in sizes:
        ss = 4 if s <= 64 else 2
        png = encode_png(s, s, render_rgba(s, ss=ss))
        images.append((s, png))

    count = len(images)
    header = struct.pack("<HHH", 0, 1, count)
    entries = bytearray()
    offset = 6 + 16 * count
    blobs = bytearray()
    for s, png in images:
        dim = 0 if s >= 256 else s
        entries.extend(struct.pack("<BBBBHHII", dim, dim, 0, 0, 1, 32, len(png), offset))
        blobs.extend(png)
        offset += len(png)

    with open(path, "wb") as f:
        f.write(header)
        f.write(entries)
        f.write(blobs)


def main():
    os.makedirs(ASSETS_DIR, exist_ok=True)
    write_ico(os.path.join(ASSETS_DIR, "deskpad.ico"), [16, 24, 32, 48, 64, 128, 256])
    write_png(os.path.join(ASSETS_DIR, "StoreLogo.png"), 50)
    write_png(os.path.join(ASSETS_DIR, "Square44x44Logo.png"), 44)
    write_png(os.path.join(ASSETS_DIR, "Square150x150Logo.png"), 150)
    print("Generated DeskPad icons successfully in", ASSETS_DIR)


if __name__ == "__main__":
    main()
