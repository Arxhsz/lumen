"""Rewrites the downloaded model so Windows' built-in engine can run it.

It has no ConvInteger, so that step is redone with the same numbers as floats.
Usage: python adapt.py model_int8.onnx tinyclip.onnx
"""
import sys


def varint(data, at):
    value = shift = 0
    while True:
        byte = data[at]
        value |= (byte & 0x7F) << shift
        at, shift = at + 1, shift + 7
        if byte < 0x80:
            return value, at


def number(value):
    out = bytearray()
    while value > 0x7F:
        out.append(value & 0x7F | 0x80)
        value >>= 7
    out.append(value)
    return bytes(out)


def fields(data):
    """(field number, wire type, payload, whole encoded field) for each field."""
    at = 0
    while at < len(data):
        start = at
        key, at = varint(data, at)
        wire = key & 7
        if wire == 2:
            size, at = varint(data, at)
            payload, at = data[at:at + size], at + size
        elif wire == 0:
            payload, at = varint(data, at)
        else:
            size = 8 if wire == 1 else 4
            payload, at = data[at:at + size], at + size
        yield key >> 3, wire, payload, data[start:at]


def block(field, payload):
    return number(field << 3 | 2) + number(len(payload)) + payload


def node(op, inputs, output, attributes=()):
    body = b"".join(block(1, i) for i in inputs) + block(2, output) + block(3, output + b"/node") + block(4, op)
    return block(1, body + b"".join(block(5, a) for a in attributes))


TO_FLOAT = block(1, b"to") + number(3 << 3) + number(1) + number(20 << 3) + number(2)


def as_float(value, zero, name):
    return (node(b"Cast", [value], name + b"/value", [TO_FLOAT])
            + node(b"Cast", [zero], name + b"/zero", [TO_FLOAT])
            + node(b"Sub", [name + b"/value", name + b"/zero"], name))


def graph(data):
    out, changed = [], 0
    for field, _, payload, whole in fields(data):
        parts = list(fields(payload)) if field == 1 else []
        if any(f == 4 and p == b"ConvInteger" for f, _, p, _ in parts):
            inputs = [p for f, _, p, _ in parts if f == 1]
            output = next(p for f, _, p, _ in parts if f == 2)
            attributes = [p for f, _, p, _ in parts if f == 5]
            x, w = output + b"/x", output + b"/w"
            out.append(as_float(inputs[0], inputs[2], x))
            out.append(as_float(inputs[1], inputs[3], w))
            out.append(node(b"Conv", [x, w], output, attributes))
            changed += 1
        else:
            out.append(whole)
    assert changed, "no ConvInteger found"
    print("rewrote", changed)
    return b"".join(out)


model = open(sys.argv[1], "rb").read()
with open(sys.argv[2], "wb") as out:
    for field, _, payload, whole in fields(model):
        out.write(block(7, graph(payload)) if field == 7 else whole)
