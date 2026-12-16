"""Writes carbon pickle frames as real Python clients produce them, for every protocol."""

import pathlib
import pickle
import struct

root = pathlib.Path(__file__).resolve().parents[2]

POINTS = [
    ("py.int", (1700000000, 7)),
    ("py.negative", (1700000000, -40000)),
    ("py.big", (1700000000, 2**40)),
    ("py.float", (1700000000.6, 1.25)),
    ("py.string", ("1700000000", "3")),
    ["py.list.item", [1700000000, 2.5e-7]],
    ("py.nan", (1700000000, float("nan"))),
    ("py.inf", (1700000000, float("inf"))),
    ("py.bool", (1700000000, True)),
    ("py.none", (None, 1)),
    ("py.short", (1,)),
    (5, (1700000000, 1)),
    "not-a-tuple",
    ("py.bytes", (1700000000, b"1")),
]


def frame(points, protocol):
    payload = pickle.dumps(points, protocol)
    return struct.pack("!L", len(payload)) + payload


shared = ("py.memo.name", (1700000000, 1))
frames = b"".join(frame(POINTS + [shared, shared], p) for p in range(5))
(root / "crates/parity/testdata/pickle_input.bin").write_bytes(frames)
