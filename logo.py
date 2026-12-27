# Draws the Lumen logo (crop corners around a solid square) and writes logo.ico + logo.png.
import struct, zlib, math

def box(x, y, left, top, right, bottom, r):
    qx = abs(x - (left + right) / 2) - ((right - left) / 2 - r)
    qy = abs(y - (top + bottom) / 2) - ((bottom - top) / 2 - r)
    return math.hypot(max(qx, 0), max(qy, 0)) + min(max(qx, qy), 0) - r

def shapes(size):
    """The white parts as (left, top, right, bottom, radius), on whole pixels."""
    inset = round(size * (.14 if size <= 24 else .2))
    g = size - 2 * inset
    thick, arm, middle = max(2, round(g * .13)), round(g * .34), round(g * .34)
    if (g - middle) % 2:
        middle += 1
    out = []
    for right in (0, 1):
        for bottom in (0, 1):
            x, y = inset + right * (g - arm), inset + bottom * (g - thick)
            out.append((x, y, x + arm, y + thick, 0))
            x, y = inset + right * (g - thick), inset + bottom * (g - arm)
            out.append((x, y, x + thick, y + arm, 0))
    at = inset + (g - middle) // 2
    out.append((at, at, at + middle, at + middle, int(middle * .22)))
    return out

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
                    d = box(x, y, 0, 0, size, size, size * .22)
                    if d > 0:
                        continue
                    cover += 1
                    if any(box(x, y, *s) < 0 for s in white):
                        total += 255
                    else:   # black tile with a thin rim so it shows on dark taskbars
                        total += 70 if d > -max(1, size / 64) else 16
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
