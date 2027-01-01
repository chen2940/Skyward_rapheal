#!/usr/bin/env python3
import argparse
import gzip
import hashlib
from pathlib import Path
import re
import ssl
import struct
import subprocess
import sys


RECOVERY_SIZE = 64 << 20
KERNEL_WINDOW = 0x05680000
PAGE = 4096
DT_RESERVE = 2 << 20
RELEASE_BASE = "dc281e42b23bf159d511755040a8127f39a38b38f3abb73679907f3f3d0903b1"
KERNEL_AND_DTB = "824b7ac06e09fbe7350aadb56a745297bd12d354c99a49afca3923a1ce86830a"
RECOVERY_DTBO = "8332027395f97ea37647544d9e4d3c2ccccd3e89474daf95621d946e63b21c98"
MIUI_CERT_DER = "d45f076fe23a1a5b7f486e3ff41547a2023dbfe1fe73353b1e48ebdfed72cc6f"
SYSTEM_INIT_OFFSET = 0x03400000


def file_sha256(path):
    digest = hashlib.sha256()
    with open(path, "rb") as source:
        for chunk in iter(lambda: source.read(1 << 20), b""):
            digest.update(chunk)
    return digest.hexdigest()


def check(path, require_release_kernel=False):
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
        if require_release_kernel:
            image.seek(PAGE)
            if hashlib.sha256(image.read(kernel_size)).hexdigest() != KERNEL_AND_DTB:
                raise ValueError("expected the pinned Raphael 5.4 kernel and base DTB")
            dtbo_size, dtbo_offset = struct.unpack_from("<IQ", header, 1632)
            image.seek(dtbo_offset)
            if hashlib.sha256(image.read(dtbo_size)).hexdigest() != RECOVERY_DTBO:
                raise ValueError("expected the pinned Raphael recovery DTBO")

    aligned_ramdisk = (ramdisk_size + PAGE - 1) // PAGE * PAGE
    budget = KERNEL_WINDOW - aligned_ramdisk - DT_RESERVE - 2 * PAGE
    if runtime_size > budget:
        raise ValueError(f"ARM64 runtime would overlap DTB: {runtime_size} bytes > {budget} bytes")
    print(f"ARM64 runtime fits before DTB: {runtime_size} bytes <= {budget} bytes")


def check_system_init(path, system_init):
    shim = system_init.read_bytes()
    if not (shim[:7] == b"\x7fELF\x02\x01\x01" and shim[18:20] == b"\xb7\x00"):
        raise ValueError("expected a static ARM64 multi-system init")
    with open(path, "rb") as image:
        image.seek(SYSTEM_INIT_OFFSET)
        head = image.read(56)
        if head[:16] != b"SKYWARD-SHIM-V1\x00":
            raise ValueError("the recovery image carries no multi-system init")
        length = struct.unpack_from("<Q", head, 16)[0]
        if length != len(shim) or head[24:56] != hashlib.sha256(shim).digest():
            raise ValueError("the embedded multi-system init does not match the built one")
        if image.read(length) != shim:
            raise ValueError("the embedded multi-system init did not read back")
    print("Embedded multi-system init verified")


def check_ota_ramdisk(path, packer):
    listing = subprocess.check_output([packer, "list", path], text=True, encoding="utf-8")
    entries = {}
    for row in listing.splitlines()[1:-1]:
        mode, _, size, name = row.split(maxsplit=3)
        entries[name] = (int(mode, 8), int(size))
    if "skyward/system-init" in entries:
        raise ValueError("unexpected multi-system init in the OTA ramdisk")
    executable = [f"system/bin/{name}" for name in (
        "recovery", "sh", "bash", "dd", "vold_prepare_subdirs", "skyward-aera-browser-jail", "skyward-wpa_supplicant",
        "skyward-ffmpeg", "skyward-ffprobe", "skyward-tinyplay",
    )] + ["skyward/raphael-radio/bin/cnss-daemon"]
    data = ["skyward/device.toml", "skyward/raphael-stock.fstab", "skyward/MiSansVF.ttf", "skyward/toybox-dd-LICENSE.txt"] + [
        f"system/etc/firmware/{name}" for name in
        ["tfa98xx.cnt", "adsp.mdt", *(f"adsp.b{i:02}" for i in range(14))]
    ]
    for name in executable + data:
        mode, size = entries.get(name, (0, 0))
        if not size or mode & 0o170000 != 0o100000 or (name in executable and not mode & 0o111):
            raise ValueError(f"missing or invalid required ramdisk file: {name}")
    for cli in ("skyward", "twrp"):
        system = f"system/bin/{cli}"
        for name, target in ((system, b"recovery"), (f"sbin/{cli}", f"../{system}".encode())):
            mode, _ = entries.get(name, (0, 0))
            if mode & 0o170000 != 0o120000 or subprocess.check_output([packer, "cat", path, name]) != target:
                raise ValueError(f"invalid recovery CLI ramdisk link: {name}")
    recovery = subprocess.check_output([packer, "cat", path, "system/bin/recovery"])
    certificates = re.findall(
        rb"-----BEGIN CERTIFICATE-----\r?\n[A-Za-z0-9+/=\r\n]+-----END CERTIFICATE-----", recovery,
    )
    if not any(hashlib.sha256(ssl.PEM_cert_to_DER_cert(pem.decode("ascii"))).hexdigest() == MIUI_CERT_DER
               for pem in certificates):
        raise ValueError("the Recovery binary does not include the official Raphael MIUI verification certificate")
    print("Required OTA ramdisk files and official MIUI certificate verified")


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("image", type=Path)
    mode = parser.add_mutually_exclusive_group()
    mode.add_argument("--release-base", action="store_true")
    mode.add_argument("--ota-packer", type=Path)
    parser.add_argument("--system-init", type=Path)
    args = parser.parse_args()
    try:
        if args.release_base:
            if file_sha256(args.image) != RELEASE_BASE:
                raise ValueError("expected the pinned skyward_raphael_bases.img")
        check(args.image, bool(args.release_base or args.ota_packer))
        if args.ota_packer:
            check_ota_ramdisk(args.image, args.ota_packer)
        if args.system_init:
            check_system_init(args.image, args.system_init)
    except (OSError, ValueError, EOFError, subprocess.CalledProcessError) as error:
        sys.exit(str(error))
