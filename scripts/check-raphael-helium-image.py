#!/usr/bin/env python3
import gzip
import struct
import sys


RECOVERY_SIZE = 64 << 20
KERNEL_WINDOW = 0x05680000
PAGE = 4096
DT_RESERVE = 2 << 20


def check(path):
    with open(path, "rb") as image:
        image.seek(0, 2)
        if image.tell() != RECOVERY_SIZE:
            raise ValueError("expected a complete 64 MiB recovery partition image")
        image.seek(0)
        header = image.read(PAGE)
        if header[:8] != b"ANDROID!" or struct.unpack_from("<II", header, 36) != (PAGE, 1):
            raise ValueError("expected a 4 KiB-page Android v1 recovery image")
        kernel_size = struct.unpack_from("<I", header, 8)[0]
        ramdisk_size = struct.unpack_from("<I", header, 16)[0]
        if not kernel_size or not ramdisk_size or PAGE + kernel_size + ramdisk_size > RECOVERY_SIZE:
            raise ValueError("invalid kernel or ramdisk size")
        with gzip.GzipFile(fileobj=image) as kernel:
            arm64 = kernel.read(64)
        if arm64[56:60] != b"ARM\x64":
            raise ValueError("missing ARM64 Image header")
        text_offset, runtime_size = struct.unpack_from("<QQ", arm64, 8)
        if text_offset != 0x80000 or not runtime_size:
            raise ValueError("unexpected ARM64 Image geometry")

    aligned_ramdisk = (ramdisk_size + PAGE - 1) // PAGE * PAGE
    budget = KERNEL_WINDOW - aligned_ramdisk - DT_RESERVE - 2 * PAGE
    if runtime_size > budget:
        raise ValueError(f"ARM64 runtime would overlap DTB: {runtime_size} bytes > {budget} bytes")
    print(f"ARM64 runtime fits before DTB: {runtime_size} bytes <= {budget} bytes")


if __name__ == "__main__":
    if len(sys.argv) != 2:
        sys.exit(f"usage: {sys.argv[0]} RECOVERY_IMG")
    try:
        check(sys.argv[1])
    except (OSError, ValueError, EOFError) as error:
        sys.exit(str(error))
