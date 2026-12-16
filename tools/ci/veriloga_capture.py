"""Check the exact portable Verilog-A model capture produced by a release build."""

import argparse
import hashlib
import os
from pathlib import Path


FIXTURES = Path(__file__).resolve().parents[1] / "rspice-conformance/testdata/veriloga-golden"


def capture_sha256(directory):
    # Sort strings rather than WindowsPath objects. The reviewed digest is
    # defined on case-sensitive filename order and raw, unnormalized bytes.
    names = sorted(path.name for path in directory.glob("*.txt"))
    expected = sorted(path.name for path in FIXTURES.glob("*.txt"))
    if len(names) != 60 or names != expected:
        raise ValueError(f"expected 60 golden captures, found {len(names)}, "
                         f"missing {sorted(set(expected) - set(names))}, "
                         f"unexpected {sorted(set(names) - set(expected))}")
    digest = hashlib.sha256()
    for name in names:
        digest.update((directory / name).read_bytes())
    return digest.hexdigest()


def verify(directory, expected):
    measured = capture_sha256(directory)
    message = f"Verilog-A release capture of 60 models, SHA-256: {measured}"
    print(message)
    if summary := os.environ.get("GITHUB_STEP_SUMMARY"):
        with Path(summary).open("a", encoding="utf-8") as output:
            print(message, file=output)
    if measured != expected:
        raise ValueError(f"capture differs from the reviewed portable SHA-256 {expected}")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("directory", type=Path)
    parser.add_argument("expected")
    args = parser.parse_args()
    verify(args.directory, args.expected)
