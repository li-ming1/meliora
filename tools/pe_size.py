"""Report Windows release size in bytes. Compare builds with matching toolchain, profile and features."""

import argparse
import struct
from pathlib import Path


def measure(path: Path) -> tuple[int, dict[str, int]]:
    size = path.stat().st_size
    with path.open("rb") as binary:
        if binary.read(2) != b"MZ":
            raise ValueError(f"{path}: missing DOS header")
        binary.seek(0x3C)
        (offset,) = struct.unpack("<I", binary.read(4))
        binary.seek(offset)
        if binary.read(4) != b"PE\0\0":
            raise ValueError(f"{path}: missing PE signature")
        machine, count, optional_size = struct.unpack("<HH12xH2x", binary.read(20))
        binary.seek(optional_size, 1)
        sections = {}
        for _ in range(count):
            # SizeOfRawData includes file alignment. VirtualSize measures mapped memory.
            raw_name, length, start = struct.unpack("<8s8xII16x", binary.read(40))
            if length and start + length > size:
                raise ValueError(f"{path}: section extends past EOF")
            name = raw_name.rstrip(b"\0").decode("ascii")
            sections[name] = sections.get(name, 0) + length
    if not sections.get(".text"):
        raise ValueError(f"{path}: missing code section")
    return machine, {"total": size, **sections}


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("exe", type=Path)
    parser.add_argument("--baseline", type=Path, help="previous EXE built with the same options")
    parser.add_argument("--max-growth", type=int, help="fail when total growth exceeds this many bytes")
    args = parser.parse_args()
    if args.max_growth is not None and (args.baseline is None or args.max_growth < 0):
        parser.error("--max-growth needs a baseline and a nonnegative byte budget")
    previous = {}
    try:
        machine, current = measure(args.exe)
        if args.baseline:
            baseline_machine, previous = measure(args.baseline)
            if machine != baseline_machine:
                parser.error("baseline and current PE architectures differ")
    except (OSError, ValueError, struct.error) as error:
        parser.error(str(error))

    print(f"{args.exe} (machine 0x{machine:04x}, bytes)")
    for name in dict.fromkeys([*current, *previous]):
        value = current.get(name, 0)
        delta = f"  {value - previous.get(name, 0):+12,d}" if previous else ""
        print(f"{name:10} {value:12,d}{delta}")
    if args.max_growth is not None and current["total"] - previous["total"] > args.max_growth:
        raise SystemExit(f"EXE growth exceeds {args.max_growth:,} bytes")


if __name__ == "__main__":
    main()
