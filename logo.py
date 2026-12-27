# Draws the Lumen logo (crop corners around a solid square) and writes logo.ico + logo.png.
import struct, zlib, math

def box(x, y, left, top, right, bottom, r):
    qx = abs(x - (left + right) / 2) - ((right - left) / 2 - r)
    qy = abs(y - (top + bottom) / 2) - ((bottom - top) / 2 - r)
    return math.hypot(max(qx, 0), max(qy, 0)) + min(max(qx, qy), 0) - r

def spark(cx, cy, r):
    """The same four curves the app draws, as a polygon."""
    k = r * .16
    at, out = (0, -r), []
    for control, end in (((k, -k), (r, 0)), ((k, k), (0, r)), ((-k, k), (-r, 0)), ((-k, -k), (0, -r))):
        for i in range(24):
            t = i / 24
            out.append(tuple(c + (1 - t) ** 2 * a + 2 * (1 - t) * t * b + t * t * e
                             for c, a, b, e in zip((cx, cy), at, control, end)))
        at = end
    return out

def inside(x, y, shape):
    hit = False
    for (ax, ay), (bx, by) in zip(shape, shape[1:] + shape[:1]):
        if (ay > y) != (by > y) and x < ax + (y - ay) / (by - ay) * (bx - ax):
            hit = not hit
    return hit

def shapes(size):
    inset = size * (.1 if size <= 24 else .17)
    g = size - 2 * inset
    if size < 28:
        return [spark(size / 2, size / 2, g * .54)]
    return [spark(inset + g * .42, inset + g * .58, g * .44), spark(inset + g * .82, inset + g * .18, g * .2)]

def png(size):
    n = 4 if size >= 128 else 6
    white = shapes(size)
    rows = bytearray()
    for py in range(size):
        rows.append(0)
        for px in range(size):
            total = cover = 0
            for i in range(n):
                for j in range(n):
                    x, y = px + (i + .5) / n, py + (j + .5) / n
                    d = box(x, y, 0, 0, size, size, size * .24)
                    if d > 0:
                        continue
                    cover += 1
                    if any(inside(x, y, s) for s in white):
                        total += 255
                    else:   # black tile with a thin rim so it shows on dark taskbars
                        total += 70 if d > -max(1, size / 64) else 14
            g = round(total / cover) if cover else 0
            rows += bytes((g, g, g, round(255 * cover / n / n)))
    def chunk(kind, data):
        return struct.pack('>I', len(data)) + kind + data + struct.pack('>I', zlib.crc32(kind + data))
    return b'\x89PNG\r\n\x1a\n' + chunk(b'IHDR', struct.pack('>IIBBBBB', size, size, 8, 6, 0, 0, 0)) \
        + chunk(b'IDAT', zlib.compress(bytes(rows), 9)) + chunk(b'IEND', b'')

sizes = [16, 20, 24, 28, 30, 32, 36, 40, 48, 56, 60, 64, 72, 80, 96, 128, 144, 192, 256]
images = [png(s) for s in sizes]
head = struct.pack('<HHH', 0, 1, len(sizes))
offset = 6 + 16 * len(sizes)
for s, data in zip(sizes, images):
    head += struct.pack('<BBBBHHII', s % 256, s % 256, 0, 0, 1, 32, len(data), offset)
    offset += len(data)
open('logo.ico', 'wb').write(head + b''.join(images))
open('logo.png', 'wb').write(images[-1])
