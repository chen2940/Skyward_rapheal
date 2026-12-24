# Skyward Recovery for Redmi K20 Pro

English | [简体中文](README.zh-CN.md)

This port of [Skyward Recovery](https://github.com/kirklin/skyward) brings the Rust-based recovery to the **Redmi K20 Pro (`raphael`)**. One image detects both stock static and retrofit dynamic partition layouts. Installing or updating the recovery does not convert the layout.

**[Download from GitHub Releases](https://github.com/chen2940/Skyward_raphael/releases)** · [User guide (中文)](docs/raphael.md) · [CLI reference (中文)](docs/cli.zh-CN.md) · [Build and release](docs/build.md)

![Skyward Recovery](assets/hero.jpg)

## Install or update

1. Confirm that the device is `raphael`, unlock the bootloader, and back up important data off the phone. Use the package from this repository; check the release notes before installing a test build.
2. Verify the ZIP against the release's `SHA256SUMS`, then extract its `.img`. In Bootloader Fastboot, flash the extracted image to `recovery` (replace `recovery.img` with its actual filename):

   ```sh
   fastboot flash recovery recovery.img
   ```

3. Boot directly into Recovery and check the version. Do not flash the image to `boot` or treat the ZIP as a ROM installer.

Existing Raphael builds with OTA support can update online via **Settings → Skyward update**. If no update is offered, use the manual steps above. The updater writes only `recovery` and does not erase Data or change the layout.

## Features

- Data decryption with the existing screen lock, file management, backup and restore (grouped backups and single-partition images), ADB, and MTP.
- Local/OTG ROM ZIP, raw image, and ADB Sideload installation, with optional verification and low-battery toggles under **Settings → Security → Install settings**.
- Partition mounting, layout-aware partition tools, Wi-Fi, Recovery OTA, and optional AERA plugins (**Settings → Security → AERA plugins**).
- Boot switching for systems already configured on the device, and unified Root management for Magisk and KernelSU / Next / SukiSU (module management, detection, and verified Magisk Boot patching/rollback).
- File sorting and folder creation, browser-based Wi-Fi file transfer, and a Clock tool with millisecond readings and a global countdown alert. See the [user guide](docs/raphael.md).

Decryption and ROM compatibility vary by ROM and partition layout. Conversion, resizing, and restoring partition sizes are separate operations that can erase Data or leave the system unbootable. Back up to a computer or USB drive before using them.

## Project

This repository builds and publishes Recovery for Raphael's single-slot layouts. Please include the Skyward build, ROM version, partition layout, and a redacted log when reporting an issue.

Licensed under [AGPL-3.0-or-later](LICENSE).
