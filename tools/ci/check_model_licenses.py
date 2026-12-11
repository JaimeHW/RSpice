"""Model files RSpice may ship: two licence checks over models/.

1. Every top-level directory of models/veriloga/ holds a vendored release, so
   it carries a PROVENANCE.md with a line beginning "License" that names the
   terms the copy arrives under.
2. Nothing under models/ carries non-commercial or no-derivatives terms.
   RSpice ships commercially, so such a file cannot be vendored at all.

    python tools/ci/check_model_licenses.py
"""

from __future__ import annotations

import re
import sys
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parents[2]
MODELS_ROOT = REPO_ROOT / "models"
VERILOGA_ROOT = MODELS_ROOT / "veriloga"
PROVENANCE = "PROVENANCE.md"

LICENSE_LINE = re.compile(r"^[ \t]*License\b", re.IGNORECASE | re.MULTILINE)
RESTRICTED_TERMS = (
    re.compile(r"CC[-\s]?BY[-\s]?N[CD]", re.IGNORECASE),
    re.compile(r"NonCommercial", re.IGNORECASE),
    re.compile(r"NoDerivatives", re.IGNORECASE),
    re.compile(r"\bN[CD][-\s]?4\.0\b", re.IGNORECASE),
)
BINARY_SUFFIXES = {
    ".png", ".jpg", ".jpeg", ".gif", ".svg", ".pdf", ".gds", ".gz", ".zip",
    ".7z", ".xls", ".xlsx", ".doc", ".docx", ".exe", ".dll", ".data",
}


def read_text(path: Path) -> str | None:
    """A file's text, or None for one that is not text."""
    try:
        raw = path.read_bytes()
    except OSError:
        return None
    if b"\x00" in raw[:4096]:
        return None
    for encoding in ("utf-8", "cp1252", "latin-1"):
        try:
            return raw.decode(encoding)
        except UnicodeDecodeError:
            continue
    return None


def provenance_gaps(root: Path = VERILOGA_ROOT) -> list[str]:
    """Each Verilog-A release directory with no licence line in its PROVENANCE.md."""
    gaps = []
    for directory in sorted(path for path in root.iterdir() if path.is_dir()):
        name = directory.relative_to(root.parent.parent).as_posix()
        provenance = directory / PROVENANCE
        text = read_text(provenance) if provenance.is_file() else None
        if text is None:
            gaps.append(f"{name}/ has no {PROVENANCE}")
        elif not LICENSE_LINE.search(text):
            gaps.append(f'{name}/{PROVENANCE} has no line beginning "License"')
    return gaps


def restricted_files(root: Path = MODELS_ROOT) -> list[str]:
    """Each file under `root` naming non-commercial or no-derivatives terms, at its first such line."""
    hits = []
    for path in sorted(root.rglob("*"), key=lambda path: path.as_posix()):
        if not path.is_file() or path.suffix.lower() in BINARY_SUFFIXES:
            continue
        text = read_text(path)
        if text is None:
            continue
        for number, line in enumerate(text.splitlines(), start=1):
            if any(term.search(line) for term in RESTRICTED_TERMS):
                name = path.relative_to(root.parent).as_posix()
                hits.append(f"{name}:{number} {' '.join(line.split())[:120]}")
                break
    return hits


def main() -> int:
    gaps = provenance_gaps()
    hits = restricted_files()
    for gap in gaps:
        print(f"error: {gap}", file=sys.stderr)
    for hit in hits:
        print(f"error: non-commercial or no-derivatives terms: {hit}", file=sys.stderr)
    if gaps or hits:
        return 1
    print("models/: every Verilog-A release declares its licence; no NC or ND terms")
    return 0


if __name__ == "__main__":
    sys.exit(main())
