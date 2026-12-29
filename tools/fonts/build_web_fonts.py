#!/usr/bin/env python3
"""Build the smaller faces that the published circuit page loads.

A visitor of a published page downloads its fonts, often on a phone. This script
takes the faces RSpice bundles, keeps the letters and signs a circuit page can
show, drops the hinting and the alternate letter forms, and writes them as
WOFF2: about 180 KB in all instead of 890 KB.

A subset is a Modified Version under the SIL Open Font License 1.1, so its names
do not use the Reserved Font Name "Plex". The licence texts are
OFL-IBMPlex.txt and OFL-RSpiceSymbols.txt.

Needs fontTools and brotli. Run it again when a source face changes:
    python tools/fonts/build_web_fonts.py
"""

from __future__ import annotations

import csv
import hashlib
from pathlib import Path

from fontTools import subset
from fontTools.ttLib import TTFont

FONTS = Path(__file__).resolve().parents[2] / "assets" / "fonts"
MANIFEST = FONTS / "SOURCES.tsv"

FACES = (
    ("IBMPlexSans-Regular.ttf", "RSpiceWebSans-Regular.woff2", "RSpice Web Sans"),
    ("IBMPlexSans-Medium.ttf", "RSpiceWebSans-Medium.woff2", "RSpice Web Sans"),
    ("IBMPlexSans-SemiBold.ttf", "RSpiceWebSans-SemiBold.woff2", "RSpice Web Sans"),
    ("IBMPlexMono-Regular.ttf", "RSpiceWebMono-Regular.woff2", "RSpice Web Mono"),
    ("IBMPlexMono-Medium.ttf", "RSpiceWebMono-Medium.woff2", "RSpice Web Mono"),
    ("RSpiceSymbols-Regular.ttf", "RSpiceWebSymbols-Regular.woff2", "RSpice Web Symbols"),
)

# Latin, Greek and Cyrillic, punctuation, currency, letterlike signs, arrows and
# mathematical signs. Box drawing and private-use letters stay behind.
KEPT = (
    (0x0020, 0x052F),
    (0x1E00, 0x1EFF),
    (0x2000, 0x24FF),
    (0x25A0, 0x2BFF),
    (0xFB00, 0xFB06),
)
# Kerning, accents, and figures of equal width.
FEATURES = ["kern", "mark", "mkmk", "ccmp", "locl", "tnum"]


def build(source: str, output: str, family: str) -> bytes:
    options = subset.Options()
    options.flavor = "woff2"
    options.layout_features = FEATURES
    options.hinting = False
    options.name_IDs = [0, 1, 2, 3, 4, 5, 6, 13, 14]
    options.notdef_outline = True
    font = TTFont(FONTS / source, recalcTimestamp=False)
    subsetter = subset.Subsetter(options)
    subsetter.populate(unicodes=[c for first, last in KEPT for c in range(first, last + 1)])
    subsetter.subset(font)
    style = Path(output).stem.split("-")[1]
    names = {
        1: family,
        2: style,
        3: f"{family} {style}",
        4: f"{family} {style}",
        6: Path(output).stem,
    }
    for record in font["name"].names:
        if record.nameID in names:
            record.string = names[record.nameID]
    subset.save_font(font, FONTS / output, options)
    return (FONTS / output).read_bytes()


def main() -> None:
    with MANIFEST.open(encoding="utf-8", newline="") as handle:
        reader = csv.DictReader(handle, delimiter="\t")
        fields, rows = reader.fieldnames, list(reader)
    built = {output for _, output, _ in FACES}
    rows = [row for row in rows if row["file"] not in built]
    for source, output, family in FACES:
        data = build(source, output, family)
        before = (FONTS / source).stat().st_size
        print(f"{output}: {len(data)} bytes, from {before}")
        rows.append(
            {
                "role": "derived",
                "file": output,
                "family": family,
                "version": f"subset of {source}",
                "release_url": "tools/fonts/build_web_fonts.py",
                "member": "-",
                "sha256": hashlib.sha256(data).hexdigest(),
                "bytes": str(len(data)),
            }
        )
    with MANIFEST.open("w", encoding="utf-8", newline="") as handle:
        writer = csv.DictWriter(handle, fields, delimiter="\t", lineterminator="\n")
        writer.writeheader()
        writer.writerows(rows)


if __name__ == "__main__":
    main()
