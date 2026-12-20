"""Small independent readers for the exact formats used by the release fixtures."""

import csv
import io
import re
import struct
from zlib import crc32

from .runner import decode, near, number, require

RC = ("time", "V(IN)", "V(OUT)", "I(V1)", "I(R1)", "I(C1)")
STEP = ("time", "V(in)", "V(out)", "I(C1)", "I(R1)", "I(V1)")


def table(text, names, count=None):
    reader = csv.reader(io.StringIO(text), strict=True)
    require(tuple(next(reader, ())) == names, f"expected CSV header {names}")
    data = []
    footer = False
    for row in reader:
        require(len(row) == len(names) and not footer, "malformed or extra CSV record")
        if row[0] == "# RSpiceTableLayoutV2":
            layout = decode(row[1])
            require(tuple(col["name"] for col in layout["columns"]) == names,
                    "layout and CSV header disagree")
            footer = True
            continue
        values = tuple(number(float(s)) for s in row)
        require(not data or data[-1][0] < values[0], "nonmonotonic CSV axis")
        data.append(values)
    require(data and (count is None or len(data) == count), f"unexpected CSV row count {len(data)}")
    return data


def store(path, *, events=False):
    """Check the RSR v6 manifest, frame CRCs and complete row coverage before corruption."""
    manifest = (path / "manifest.rsm").read_bytes()
    require(manifest.startswith(b"RSPMAN\r\n") and b"runs/000000.rsr" in manifest
            and crc32(manifest[:-4]) == int.from_bytes(manifest[-4:], "little"), "bad store manifest")
    segment = path / "runs/000000.rsr"
    require(64 < segment.stat().st_size <= 8 << 20, "missing or oversized fixture store")
    data = segment.read_bytes()
    magic, version, index, rows, end = struct.unpack_from("<8sI4xQQQ", data)
    require(magic == b"RSPSEG\r\n" and version == 6 and rows > 0 and 64 < index < end < len(data),
            "invalid segment or missing END")
    at, seen, events_found = 64, 0, False
    frames = {}
    while at < len(data):
        require(at + 16 <= len(data), "short frame header")
        tag, kind, flags, size, expected = struct.unpack_from("<4sBB2xII", data, at)
        payload = data[at + 16:at + 16 + size]
        require(tag == b"RSFR" and len(payload) == size and not flags & 1
                and crc32(payload, crc32(data[at:at + 12])) == expected,
                f"invalid frame at {at}")
        frames[at] = kind
        if kind == 3:
            require(len(payload) >= 20, "short chunk")
            first, length = struct.unpack_from("<QI", payload, 8)
            require(first == seen and length > 0, "missing rows")
            seen += length
        events_found |= kind == 4
        at += (16 + size + 7) & ~7
    require(at == len(data) and seen == rows and frames.get(index) == 6 and frames.get(end) == 7
            and list(frames)[-1] == end and events_found == events, "incomplete segment")
    return rows


def first_step(path):
    """The checked-in LTspice fixture is UTF-16LE followed by a double and five floats per row."""
    header, data = path.read_bytes().split("Binary:\n".encode("utf-16-le"), 1)
    require("stepped" in header.decode("utf-16-le") and len(data) == 105 * 28, "wrong LTspice input")
    rows = list(struct.iter_unpack("<d5f", data))
    require(rows[55][0] == 0 and rows[54][0] > 0, "missing LTspice step boundary")
    return [(abs(t), *values) for t, *values in rows[:55]]


def noise(text):
    spectra, integrated = text.split("Title: Integrated Noise")
    require("No. Points: 3" in spectra and "No. Points: 1" in integrated
            and "frequency" in spectra and "onoise_spectrum" in spectra
            and "v(onoise_total)" in integrated and "i(inoise_total)" in integrated,
            "missing noise section")
    rows = spectra.split("Values:\n")[1].strip().splitlines()
    require(len(rows) == 3, "incomplete noise spectrum")
    for i, line in enumerate(rows):
        index, frequency, voltage, current = map(float, line.split())
        near(index, i)
        near(frequency, 10 ** (i + 1))
        near(voltage, 4.071372e-9, 1e-14)
        near(current, voltage / 1000, 1e-18)
    index, voltage, current = map(float, integrated.split("Values:\n")[1].split())
    near(index, 0)
    near(voltage, 1.281027e-7, 1e-12)
    near(current, voltage / 1000, 1e-17)
    return voltage


def events(text):
    """Read the one scalar wire and one real variable of the bridge fixture."""
    require(re.search(r"\$timescale\s+1 fs\s+\$end", text), "wrong event precision")
    [wire] = re.findall(r"\$var wire 1 (\S+) D \$end", text)
    [real] = re.findall(r"\$var real 64 (\S+) RNODE \$end", text)
    changes, samples = [], []
    tick = -1
    for line in text.split("$enddefinitions $end")[1].splitlines():
        if not line or line in ("$dumpvars", "$end"):
            continue
        if line.startswith("#"):
            require(tick < int(line[1:]), "nonmonotonic VCD")
            tick = int(line[1:])
        elif line[1:] == wire:
            changes.append((tick, line[0]))
        else:
            value, symbol = line.split()
            require(symbol == real and value.startswith("r"), "unexpected VCD signal")
            samples.append((tick, number(float(value[1:]))))
    require("".join(value for _, value in changes) == "0x1x0x1x0" and samples,
            "missing bridge events")
    for (time, _), expected in zip(changes, (0, 1.2, 1.8, 7.2, 7.8, 11.2, 11.8, 17.2, 17.8)):
        near(time / 1e6, expected, 0.03)
    return changes, samples
