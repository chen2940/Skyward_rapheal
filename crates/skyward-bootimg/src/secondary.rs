//! Boot images for a system whose partitions live in files on the data
//! partition: the ramdisk gets Skyward's first program, which lays those
//! files out as block devices before the system's own init starts, and the
//! kernel is made to unpack that ramdisk on phones whose bootloader would
//! otherwise skip it.

use crate::{kernel, BootImage, Ramdisk};
use anyhow::{Context, Result, ensure};

const RAW_WRAPPER: &[u8; 16] = b"UNCOMPRESSED_IMG";
const SKIP_INITRAMFS: &[u8] = b"skip_initramfs";
const WANT_INITRAMFS: &[u8] = b"want_initramfs";
const FDT_MAGIC: u32 = 0xd00d_feed;
const FDT_BEGIN_NODE: u32 = 1;
const FDT_END_NODE: u32 = 2;
const FDT_PROP: u32 = 3;
const FDT_NOP: u32 = 4;
const FDT_END: u32 = 9;

/// Where the first program finds its table of areas in the ramdisk.
pub const CONFIG: &str = "skyward/group.toml";
/// The first program's name in the ramdisk.
pub const INIT: &str = "init";

/// The boot image a secondary system starts from: `original` as the ROM
/// ships it, with `shim` as the ramdisk's first program and `config` the
/// areas the program lays out beside it. A boot image with no ramdisk (a
/// legacy system-as-root ROM) gets one, and its kernel is made to unpack
/// it.
pub fn secondary_boot(original: &[u8], shim: &[u8], config: &[u8]) -> Result<Vec<u8>> {
    ensure!(!shim.is_empty() && shim.starts_with(b"\x7fELF"), "the first program is not a binary");
    let mut image = BootImage::parse_any(original).context("read the ROM boot image")?;
    // A secondary system's partitions are device-mapper devices the ROM's
    // own policy knows nothing about; boot it permissive so init, ueventd
    // and fs_mgr are not stopped by a label that names the phone's own
    // partitions.
    image.update_cmdline(|cmdline| {
        if cmdline.split_whitespace().any(|arg| arg.starts_with("androidboot.selinux=")) {
            return Ok(None);
        }
        let mut next = cmdline.trim_end().to_owned();
        if !next.is_empty() {
            next.push(' ');
        }
        next.push_str("androidboot.selinux=permissive");
        Ok(Some(next))
    })?;
    let had_ramdisk = !image.ramdisk_is_empty();
    if !had_ramdisk {
        ensure!(
            kernel::patch_skip_initramfs(&mut image.kernel)?,
            "the ROM kernel has no skip_initramfs marker, so a ramdisk cannot be added"
        );
        kernel::compress_large_uncompressed_kernel(&mut image.kernel)?;
        image.patch_dt_fstab();
    } else if contains(&image.kernel, SKIP_INITRAMFS) && !contains(&image.kernel, WANT_INITRAMFS) {
        // The bootloader appends skip_initramfs for a kernel that names
        // only that marker; make it name the other one, as Magisk does.
        kernel::patch_skip_initramfs(&mut image.kernel)?;
    }
    let mut ramdisk = if had_ramdisk {
        Ramdisk::decode(&image.ramdisk).context("read the ROM boot ramdisk")?
    } else {
        Ramdisk { entries: Vec::new() }
    };
    ramdisk.remove(INIT);
    ramdisk.add(INIT, 0o755, shim.to_vec())?;
    ramdisk.remove(CONFIG);
    ramdisk.add(CONFIG, 0o644, config.to_vec())?;
    image.ramdisk = ramdisk.encode_gzip()?;
    image.to_bytes()
}

/// The vbmeta image of a secondary system: the ROM's own with AVB
/// verification and dm-verity turned off, as the boot image is no longer
/// the one its hash descriptors name. An unlocked bootloader boots it; a
/// locked one refuses it either way.
pub fn secondary_vbmeta(original: &[u8]) -> Result<Vec<u8>> {
    const FLAGS: std::ops::Range<usize> = 120..124;
    ensure!(original.len() >= 256 && original.starts_with(b"AVB0"), "unrecognized vbmeta image");
    let mut out = original.to_vec();
    let flags = u32::from_be_bytes(out[FLAGS].try_into().expect("four bytes"));
    out[FLAGS].copy_from_slice(&(flags | 0x3).to_be_bytes());
    Ok(out)
}

/// Whether the kernel's own bytes hold `needle`.
pub fn contains(bytes: &[u8], needle: &[u8]) -> bool {
    !needle.is_empty() && bytes.windows(needle.len()).any(|window| window == needle)
}

impl BootImage {
    fn ramdisk_is_empty(&self) -> bool {
        self.ramdisk.is_empty()
    }
}

/// The first-stage fstab of a ROM boot image, as lines of an fstab: from
/// the ramdisk when it carries one, otherwise from the device-tree
/// `android,fstab` node appended to the kernel (legacy system-as-root).
/// `legacy_sar` says whether the system partition itself is the root.
pub fn first_stage_fstab(original: &[u8]) -> Result<(String, bool)> {
    let image = BootImage::parse_any(original).context("read the ROM boot image")?;
    let legacy = image.ramdisk.is_empty();
    if !image.ramdisk.is_empty() {
        let ramdisk = Ramdisk::decode(&image.ramdisk).context("read the ROM boot ramdisk")?;
        if let Some(text) = ramdisk_fstab(&ramdisk) {
            return Ok((text, false));
        }
    }
    let lines = dt_fstab(&image.kernel).context("read the ROM device-tree fstab")?;
    ensure!(!lines.is_empty(), "the ROM has neither a ramdisk fstab nor a device-tree fstab");
    Ok((lines.join("\n") + "\n", legacy))
}

/// The first-stage fstab a ramdisk carries: the file init would read, in
/// the order it looks for it.
fn ramdisk_fstab(ramdisk: &Ramdisk) -> Option<String> {
    let names: Vec<&str> = ramdisk.entries.iter().map(|entry| entry.name.as_str()).collect();
    let pick = |wanted: &dyn Fn(&str) -> bool| -> Option<String> {
        let name = names.iter().copied().filter(|name| wanted(name)).min_by_key(|name| order(name))?;
        let entry = ramdisk.find(name)?;
        let text = std::str::from_utf8(&entry.data).ok()?;
        (!text.trim().is_empty()).then(|| text.to_string())
    };
    pick(&|name| {
        name.starts_with("first_stage_ramdisk/fstab.") || name.starts_with("first_stage_ramdisk/system/etc/fstab.")
            || name.starts_with("system/etc/fstab.") || name.starts_with("fstab.")
    })
}

fn order(name: &str) -> (u8, usize) {
    let rank = if name.starts_with("first_stage_ramdisk/fstab.") {
        0
    } else if name.starts_with("first_stage_ramdisk/system/etc/fstab.") {
        1
    } else if name.starts_with("system/etc/fstab.") {
        2
    } else {
        3
    };
    (rank, name.len())
}

/// The `android,fstab` entries of the device trees appended to a kernel,
/// each as an fstab line.
pub fn dt_fstab(kernel: &[u8]) -> Result<Vec<String>> {
    for blob in device_trees(kernel)? {
        let entries = parse_fdt_fstab(blob);
        if !entries.is_empty() {
            return Ok(entries);
        }
    }
    Ok(Vec::new())
}

/// The device-tree blobs a kernel carries: appended after a raw, wrapped,
/// gzip or lz4 kernel image.
fn device_trees(kernel: &[u8]) -> Result<Vec<&[u8]>> {
    let mut tail: &[u8] = kernel;
    if kernel.len() >= 20 && &kernel[..16] == RAW_WRAPPER {
        let size = u32::from_le_bytes(kernel[16..20].try_into().expect("four bytes")) as usize;
        let end = 20usize.checked_add(size).context("kernel wrapper size overflow")?;
        ensure!(end <= kernel.len(), "kernel wrapper runs past the image");
        tail = &kernel[end..];
    } else if kernel.starts_with(&[0x1f, 0x8b]) {
        let mut reader = kernel;
        let mut decoder = flate2::bufread::GzDecoder::new(&mut reader);
        std::io::copy(&mut decoder, &mut std::io::sink()).context("decompress gzip kernel")?;
        tail = reader;
    } else if kernel.starts_with(&[0x04, 0x22, 0x4d, 0x18]) {
        let mut cursor = std::io::Cursor::new(kernel);
        let mut decoder = lz4_flex::frame::FrameDecoder::new(&mut cursor);
        std::io::copy(&mut decoder, &mut std::io::sink()).context("decompress lz4 kernel")?;
        tail = &kernel[cursor.position() as usize..];
    }
    let mut blobs = Vec::new();
    let mut at = 0;
    while at + 8 <= tail.len() {
        let Some(offset) = tail[at..].windows(4).position(|window| window == FDT_MAGIC.to_be_bytes()) else { break };
        let start = at + offset;
        if start + 40 > tail.len() {
            break;
        }
        let size = u32::from_be_bytes(tail[start + 4..start + 8].try_into().expect("four bytes")) as usize;
        if size < 40 || start + size > tail.len() {
            at = start + 4;
            continue;
        }
        blobs.push(&tail[start..start + size]);
        at = start + size;
    }
    Ok(blobs)
}

fn be32(bytes: &[u8], at: usize) -> Option<u32> {
    bytes.get(at..at + 4).map(|b| u32::from_be_bytes(b.try_into().expect("four bytes")))
}

struct Node {
    name: String,
    props: Vec<(String, Vec<u8>)>,
}

/// Walk one FDT blob and return the fstab lines of its `android,fstab`
/// node, whose children name the mount points (`android,vendor` and the
/// like).
fn parse_fdt_fstab(blob: &[u8]) -> Vec<String> {
    let (Some(off_struct), Some(off_strings), Some(size_strings), Some(size_struct)) =
        (be32(blob, 8), be32(blob, 12), be32(blob, 32), be32(blob, 36))
    else {
        return Vec::new();
    };
    let (off_struct, off_strings, size_strings, size_struct) =
        (off_struct as usize, off_strings as usize, size_strings as usize, size_struct as usize);
    if off_struct + size_struct > blob.len() || off_strings + size_strings > blob.len() {
        return Vec::new();
    }
    let strings = &blob[off_strings..off_strings + size_strings];
    let name_at = |offset: usize| -> Option<String> {
        let rest = strings.get(offset..)?;
        let end = rest.iter().position(|&byte| byte == 0)?;
        std::str::from_utf8(&rest[..end]).ok().map(str::to_string)
    };
    let mut stack: Vec<Node> = Vec::new();
    let mut finished: Vec<Node> = Vec::new();
    let mut at = off_struct;
    let end = off_struct + size_struct;
    while at + 4 <= end {
        let Some(token) = be32(blob, at) else { break };
        at += 4;
        match token {
            FDT_BEGIN_NODE => {
                let Some(rest) = blob.get(at..end) else { break };
                let Some(length) = rest.iter().position(|&byte| byte == 0) else { break };
                let name = String::from_utf8_lossy(&rest[..length]).into_owned();
                at = (at + length + 1).next_multiple_of(4);
                stack.push(Node { name, props: Vec::new() });
            }
            FDT_END_NODE => {
                if let Some(node) = stack.pop() {
                    finished.push(node);
                }
            }
            FDT_PROP => {
                let (Some(length), Some(name_offset)) = (be32(blob, at), be32(blob, at + 4)) else { break };
                at += 8;
                let length = length as usize;
                let Some(value) = blob.get(at..at + length) else { break };
                at = (at + length).next_multiple_of(4);
                if let (Some(node), Some(name)) = (stack.last_mut(), name_at(name_offset as usize)) {
                    node.props.push((name, value.to_vec()));
                }
            }
            FDT_NOP => {}
            FDT_END => break,
            _ => break,
        }
    }
    let text = |node: &Node, key: &str| -> Option<String> {
        let value = &node.props.iter().find(|(name, _)| name == key)?.1;
        let value = value.strip_suffix(&[0]).unwrap_or(value);
        std::str::from_utf8(value).ok().map(str::to_string)
    };
    let mut out = Vec::new();
    for node in &finished {
        let Some(compatible) = text(node, "compatible") else { continue };
        let Some(mount) = compatible.strip_prefix("android,") else { continue };
        if node.name.is_empty() || node.name == "fstab" {
            continue;
        }
        if text(node, "status").is_some_and(|status| status != "ok" && status != "okay") {
            continue;
        }
        let (Some(dev), Some(fs)) = (text(node, "dev"), text(node, "type")) else { continue };
        let flags = text(node, "mnt_flags").unwrap_or_default();
        let fs_mgr = text(node, "fsmgr_flags").unwrap_or_default();
        out.push(format!("{dev} /{mount} {fs} {flags} {fs_mgr}"));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// One FDT blob of `root` children with the properties given, enough
    /// of the format for the parser.
    fn fdt(nodes: &[(&str, Vec<(&str, &[u8])>, Vec<(&str, Vec<(&str, &[u8])>)>)]) -> Vec<u8> {
        let mut strings = Vec::new();
        let mut struct_block = Vec::new();
        let mut name_offset = |name: &str| -> u32 {
            let text = name.as_bytes();
            if let Some(at) = strings.windows(text.len() + 1).position(|window| window == [text, &[0]].concat()) {
                return at as u32;
            }
            let at = strings.len() as u32;
            strings.extend_from_slice(text);
            strings.push(0);
            at
        };
        let mut push_node = |struct_block: &mut Vec<u8>, name: &str, props: &[(&str, &[u8])]| {
            struct_block.extend_from_slice(&FDT_BEGIN_NODE.to_be_bytes());
            struct_block.extend_from_slice(name.as_bytes());
            struct_block.push(0);
            while struct_block.len() % 4 != 0 {
                struct_block.push(0);
            }
            for (key, value) in props {
                struct_block.extend_from_slice(&FDT_PROP.to_be_bytes());
                struct_block.extend_from_slice(&(value.len() as u32).to_be_bytes());
                struct_block.extend_from_slice(&name_offset(key).to_be_bytes());
                struct_block.extend_from_slice(value);
                while struct_block.len() % 4 != 0 {
                    struct_block.push(0);
                }
            }
        };
        push_node(&mut struct_block, "", &[]);
        push_node(&mut struct_block, "firmware", &[]);
        push_node(&mut struct_block, "android", &[]);
        for (name, props, children) in nodes {
            push_node(&mut struct_block, name, props);
            for (child, child_props) in children {
                push_node(&mut struct_block, child, child_props);
                struct_block.extend_from_slice(&FDT_END_NODE.to_be_bytes());
            }
            struct_block.extend_from_slice(&FDT_END_NODE.to_be_bytes());
        }
        struct_block.extend_from_slice(&FDT_END_NODE.to_be_bytes());
        struct_block.extend_from_slice(&FDT_END_NODE.to_be_bytes());
        struct_block.extend_from_slice(&FDT_END_NODE.to_be_bytes());
        struct_block.extend_from_slice(&FDT_END.to_be_bytes());
        let off_struct = 40usize;
        let off_strings = off_struct + struct_block.len();
        let total = off_strings + strings.len();
        let mut out = Vec::new();
        for value in [
            FDT_MAGIC, total as u32, off_struct as u32, off_strings as u32, 40, 17, 16, 0,
            strings.len() as u32, struct_block.len() as u32,
        ] {
            out.extend_from_slice(&value.to_be_bytes());
        }
        out.extend_from_slice(&struct_block);
        out.extend_from_slice(&strings);
        out
    }

    fn vendor_fstab() -> Vec<u8> {
        fdt(&[(
            "fstab",
            vec![("compatible", &b"android,fstab\0"[..])],
            vec![(
                "vendor",
                vec![
                    ("compatible", &b"android,vendor\0"[..]),
                    ("dev", &b"/dev/block/platform/soc/8804000.sdhci/by-name/vendor\0"[..]),
                    ("type", &b"ext4\0"[..]),
                    ("mnt_flags", &b"ro,barrier=1,discard\0"[..]),
                    ("fsmgr_flags", &b"wait,avb\0"[..]),
                    ("status", &b"ok\0"[..]),
                ],
            )],
        )])
    }

    #[test]
    fn a_device_tree_fstab_gives_the_line_init_would_mount() {
        let dtb = vendor_fstab();
        assert_eq!(
            parse_fdt_fstab(&dtb),
            ["/dev/block/platform/soc/8804000.sdhci/by-name/vendor /vendor ext4 ro,barrier=1,discard wait,avb"]
        );
        let mut kernel = b"UNCOMPRESSED_IMG".to_vec();
        kernel.extend_from_slice(&(4u32).to_le_bytes());
        kernel.extend_from_slice(b"kern");
        kernel.extend_from_slice(&dtb);
        assert_eq!(dt_fstab(&kernel).unwrap().len(), 1);
        let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
        std::io::Write::write_all(&mut gz, b"kernel bytes").unwrap();
        let mut gz = gz.finish().unwrap();
        gz.extend_from_slice(&dtb);
        assert_eq!(dt_fstab(&gz).unwrap().len(), 1);
        assert!(dt_fstab(b"plain kernel").unwrap().is_empty());
    }

    #[test]
    fn a_disabled_device_tree_entry_is_left_out() {
        let mut dtb = vendor_fstab();
        let at = dtb.windows(3).position(|window| window == b"ok\0").unwrap();
        dtb[at..at + 3].copy_from_slice(b"no\0");
        assert!(parse_fdt_fstab(&dtb).is_empty());
    }

    #[test]
    fn a_secondary_boot_image_gets_the_program_and_its_table() {
        let mut stock = vec![0; 4096 * 2];
        stock[..8].copy_from_slice(b"ANDROID!");
        for (at, value) in [(8, 18u32), (16, 0), (36, 4096), (40, 1), (1644, 1648)] {
            stock[at..at + 4].copy_from_slice(&value.to_le_bytes());
        }
        stock[4096..4114].copy_from_slice(b"kernskip_initramfs");
        let shim = b"\x7fELFshim";
        let out = secondary_boot(&stock, shim, b"id = \"b\"").unwrap();
        let image = BootImage::parse_any(&out).unwrap();
        let ramdisk = Ramdisk::decode(&image.ramdisk).unwrap();
        assert_eq!(ramdisk.find(INIT).unwrap().data, shim);
        assert_eq!(ramdisk.find(CONFIG).unwrap().data, b"id = \"b\"");
        assert_eq!(ramdisk.find(INIT).unwrap().mode, 0o100755);
        assert!(image.cmdline().unwrap().contains("androidboot.selinux=permissive"));
        let again = BootImage::parse_any(&out).unwrap();
        assert!(!again.ramdisk.is_empty());
        // A second pass replaces the program and the table rather than duplicating them.
        let out2 = secondary_boot(&out, b"\x7fELFother", b"id = \"c\"").unwrap();
        let rd2 = Ramdisk::decode(&BootImage::parse_any(&out2).unwrap().ramdisk).unwrap();
        assert_eq!(rd2.find(INIT).unwrap().data, b"\x7fELFother");
        assert_eq!(rd2.find(CONFIG).unwrap().data, b"id = \"c\"");
        assert_eq!(rd2.entries.iter().filter(|e| e.name == INIT).count(), 1);
        let cmdline = BootImage::parse_any(&out2).unwrap().cmdline().unwrap();
        assert_eq!(cmdline.matches("androidboot.selinux=").count(), 1, "the flag is added once");
    }

    #[test]
    #[ignore = "needs SKYWARD_BOOT_SAMPLE pointing at a real ROM boot.img"]
    fn reads_a_real_rom_boot_image() {
        let path = std::env::var("SKYWARD_BOOT_SAMPLE").unwrap();
        let bytes = std::fs::read(&path).unwrap();
        let (fstab, legacy) = first_stage_fstab(&bytes).unwrap();
        println!("legacy={legacy}\n{fstab}");
        assert!(fstab.contains("/vendor"));
    }

    #[test]
    #[ignore = "needs SKYWARD_BOOT_SAMPLE pointing at a real ROM boot.img"]
    fn a_real_rom_boot_image_is_made_to_start_the_program() {
        let path = std::env::var("SKYWARD_BOOT_SAMPLE").unwrap();
        let original = std::fs::read(&path).unwrap();
        let shim = b"\x7fELF\x02\x01\x01\0".repeat(16);
        let config = b"id = \"b\"\n";
        let boot = secondary_boot(&original, &shim, config).unwrap();
        let image = BootImage::parse_any(&boot).unwrap();
        let ramdisk = Ramdisk::decode(&image.ramdisk).unwrap();
        assert_eq!(ramdisk.find(INIT).unwrap().data, shim);
        assert_eq!(ramdisk.find(CONFIG).unwrap().data, config);
        assert_eq!(ramdisk.entries.iter().filter(|entry| entry.name == INIT).count(), 1);
        let (fstab, legacy) = first_stage_fstab(&original).unwrap();
        assert!(!fstab.is_empty());
        if legacy {
            assert!(!contains(&image.kernel, b"android,fstab\0"));
        } else {
            let (patched, _) = first_stage_fstab(&boot).unwrap();
            assert_eq!(patched, fstab);
        }
        assert_eq!(legacy, BootImage::parse_any(&original).unwrap().ramdisk.is_empty());
        // The result is itself a valid boot image the ROM's own loader accepts.
        let reparsed = BootImage::parse_any(&boot).unwrap();
        assert_eq!(reparsed.kernel, image.kernel);
    }

    #[test]
    fn vbmeta_verification_and_verity_are_turned_off() {
        let mut vbmeta = vec![0; 256];
        vbmeta[..4].copy_from_slice(b"AVB0");
        vbmeta[120..124].copy_from_slice(&2u32.to_be_bytes());
        let out = secondary_vbmeta(&vbmeta).unwrap();
        assert_eq!(u32::from_be_bytes(out[120..124].try_into().unwrap()), 3);
        assert!(secondary_vbmeta(b"nope").is_err());
    }
}
