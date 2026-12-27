"""Check that a macOS client is for the processor and macOS its archive names."""

import argparse
from pathlib import Path
import struct


# The CPU type in the Mach-O header (mach/machine.h) for each release target.
# Both Mac clients are built on Apple silicon, which also runs x86_64
# programs, so a client built for the wrong processor still starts there.
CPU_TYPES = {"x86_64-apple-darwin": 0x01000007, "aarch64-apple-darwin": 0x0100000C}
# The oldest macOS a release supports: release.yml's MACOSX_DEPLOYMENT_TARGET.
MINIMUM_MACOS = (11, 0, 0)
MH_MAGIC_64, MH_EXECUTE = 0xFEEDFACF, 2
LC_VERSION_MIN_MACOSX, LC_BUILD_VERSION, PLATFORM_MACOS = 0x24, 0x32, 1


def macos_build(data: bytes) -> tuple[int, tuple[int, int, int]]:
    """The CPU type and minimum macOS of a 64-bit Mach-O executable (mach-o/loader.h)."""
    try:
        magic, cpu, _, kind, count, size, _, _ = struct.unpack_from("<8I", data)
        if (magic, kind) != (MH_MAGIC_64, MH_EXECUTE):
            raise ValueError("expected a 64-bit Mach-O executable for one processor")
        offset, end, minimums = 32, 32 + size, []
        for _ in range(count):
            command, length = struct.unpack_from("<2I", data, offset)
            if length < 8 or offset + length > end:
                raise ValueError("malformed Mach-O load commands")
            if command == LC_BUILD_VERSION:
                platform, minimum = struct.unpack_from("<2I", data, offset + 8)
                if platform != PLATFORM_MACOS:
                    raise ValueError(f"expected a macOS executable, found platform {platform}")
                minimums.append(minimum)
            elif command == LC_VERSION_MIN_MACOSX:
                minimums.append(struct.unpack_from("<I", data, offset + 8)[0])
            offset += length
    except struct.error as error:
        raise ValueError("malformed Mach-O executable") from error
    if len(minimums) != 1:
        raise ValueError(f"expected one minimum macOS version, found {len(minimums)}")
    return cpu, (minimums[0] >> 16, minimums[0] >> 8 & 0xFF, minimums[0] & 0xFF)


def check_macos_binary(data: bytes, target: str) -> None:
    cpu, minimum = macos_build(data)
    if cpu != CPU_TYPES[target]:
        raise ValueError(f"macOS client is built for CPU type {cpu:#x}, not {target}")
    if minimum != MINIMUM_MACOS:
        raise ValueError("macOS client needs macOS {}.{}.{}, expected {}.{}.{}".format(*minimum, *MINIMUM_MACOS))
    print(f"macOS client is built for {target} and macOS {minimum[0]}.{minimum[1]} or later")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", type=Path)
    parser.add_argument("--target", choices=sorted(CPU_TYPES), required=True)
    args = parser.parse_args()
    try:
        check_macos_binary(args.binary.read_bytes(), args.target)
    except (OSError, ValueError) as error:
        parser.exit(1, f"{error}\n")
