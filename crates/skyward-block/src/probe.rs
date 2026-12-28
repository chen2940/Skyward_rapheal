//! What a partition holds now: the filesystem on it, which need not be the
//! one the phone's own table names for it. blkid names the filesystems it
//! knows. Read Android filesystem signatures directly when blkid is
//! unavailable or does not recognize the filesystem.

use crate::tools;
use anyhow::{Context, Result, ensure};
use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom};
use std::path::Path;

/// blkid is one of the commands in the ramdisk's box of them, which takes
/// the name of the one to run.
const BOX: &str = "toybox";
const BLKID: &str = "blkid";

const SUPER_OFFSET: u64 = 1024;
const EXT4_MAGIC_OFFSET: u64 = SUPER_OFFSET + 0x38;
const F2FS_SECONDARY_OFFSET: u64 = SUPER_OFFSET + 4096;
const EXT4_SUPER_MAGIC: [u8; 2] = [0x53, 0xef];
const EROFS_SUPER_MAGIC: [u8; 4] = [0xe2, 0xe1, 0xf5, 0xe0];
const F2FS_SUPER_MAGIC: [u8; 4] = [0x10, 0x20, 0xf5, 0xf2];

/// The filesystem on `device`; none where it holds nothing known, which is
/// how a partition reads after it has been discarded.
pub fn filesystem(device: &Path) -> Result<Option<String>> {
    if let Ok(tool) = tools::find(BOX)
        && let Ok(path) = tools::path(device)
        && let Ok(ran) = tool.run(&[BLKID.to_string(), path])
        && ran.status == 0
        && let Some(filesystem) = named(&ran.said)
    {
        return Ok(Some(filesystem));
    }
    let file = File::open(device).with_context(|| format!("open {}", device.display()))?;
    let signature = android_signature(file).with_context(|| format!("read the filesystem signatures on {}", device.display()))?;
    Ok(signature.map(str::to_owned))
}

fn signature_at<const N: usize>(device: &mut (impl Read + Seek), offset: u64) -> io::Result<Option<[u8; N]>> {
    device.seek(SeekFrom::Start(offset))?;
    let mut signature = [0; N];
    match device.read_exact(&mut signature) {
        Ok(()) => Ok(Some(signature)),
        Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => Ok(None),
        Err(e) => Err(e),
    }
}

fn android_signature(mut device: impl Read + Seek) -> io::Result<Option<&'static str>> {
    match signature_at(&mut device, SUPER_OFFSET)? {
        Some(EROFS_SUPER_MAGIC) => return Ok(Some("erofs")),
        Some(F2FS_SUPER_MAGIC) => return Ok(Some("f2fs")),
        None => return Ok(None),
        _ => {}
    }
    if signature_at(&mut device, EXT4_MAGIC_OFFSET)? == Some(EXT4_SUPER_MAGIC) {
        return Ok(Some("ext4"));
    }
    Ok((signature_at(&mut device, F2FS_SECONDARY_OFFSET)? == Some(F2FS_SUPER_MAGIC)).then_some("f2fs"))
}

/// Read the size declared by the primary ext4 superblock without mounting.
/// The caller checks it against the size of the containing device or slice.
pub fn ext4_size(device: &Path, offset: u64) -> Result<Option<u64>> {
    let mut file = File::open(device).with_context(|| format!("open {}", device.display()))?;
    let mut sb = [0; 1024];
    file.seek(SeekFrom::Start(offset.checked_add(1024).context("ext4 superblock offset overflow")?))?;
    file.read_exact(&mut sb).with_context(|| format!("read the ext4 superblock on {}", device.display()))?;
    ext4_size_from_superblock(&sb)
}

/// Read the used bytes declared by the primary ext4 superblock without mounting.
pub fn ext4_used_bytes(device: &Path, offset: u64) -> Result<Option<u64>> {
    let mut file = File::open(device).with_context(|| format!("open {}", device.display()))?;
    let mut sb = [0; 1024];
    file.seek(SeekFrom::Start(offset.checked_add(1024).context("ext4 superblock offset overflow")?))?;
    file.read_exact(&mut sb).with_context(|| format!("read the ext4 superblock on {}", device.display()))?;
    ext4_used_from_superblock(&sb)
}

pub fn ext4_has_file_encryption(device: &Path) -> Result<bool> {
    let mut file = File::open(device).with_context(|| format!("open {}", device.display()))?;
    file.seek(SeekFrom::Start(1024))?;
    let mut superblock = [0; 1024];
    file.read_exact(&mut superblock)?;
    ext4_file_encryption(&superblock)
}

/// Read the size declared by the primary F2FS superblock without mounting.
pub fn f2fs_size(device: &Path) -> Result<Option<u64>> {
    let mut file = File::open(device).with_context(|| format!("open {}", device.display()))?;
    let mut sb = [0; 3072];
    file.seek(SeekFrom::Start(1024))?;
    file.read_exact(&mut sb).with_context(|| format!("read the F2FS superblock on {}", device.display()))?;
    f2fs_size_from_superblock(&sb)
}

fn ext4_file_encryption(superblock: &[u8; 1024]) -> Result<bool> {
    ensure!(ext4_size_from_superblock(superblock)?.is_some(), "no valid ext4 superblock");
    let features = u32::from_le_bytes(superblock[0x60..0x64].try_into()?);
    Ok(features & 0x10000 != 0)
}

pub fn ext4_size_from_superblock(sb: &[u8; 1024]) -> Result<Option<u64>> {
    if sb[0x38..0x3a] != EXT4_SUPER_MAGIC {
        return Ok(None);
    }
    let word = |at| u32::from_le_bytes(sb[at..at + 4].try_into().unwrap());
    let block_shift = word(0x18);
    ensure!(block_shift <= 6, "invalid ext4 block size shift {block_shift}");
    let mut blocks = u64::from(word(0x04));
    // EXT4_FEATURE_INCOMPAT_64BIT
    if word(0x60) & 0x80 != 0 {
        blocks |= u64::from(word(0x150)) << 32;
    }
    ensure!(blocks != 0, "invalid ext4 block count of zero");
    Ok(Some(blocks.checked_mul(1024 << block_shift).context("ext4 filesystem size overflow")?))
}

pub fn ext4_used_from_superblock(sb: &[u8; 1024]) -> Result<Option<u64>> {
    if sb[0x38..0x3a] != EXT4_SUPER_MAGIC {
        return Ok(None);
    }
    let word = |at| u32::from_le_bytes(sb[at..at + 4].try_into().unwrap());
    let block_shift = word(0x18);
    ensure!(block_shift <= 6, "invalid ext4 block size shift {block_shift}");
    let mut blocks = u64::from(word(0x04));
    let mut free = u64::from(word(0x0c));
    // EXT4_FEATURE_INCOMPAT_64BIT
    if word(0x60) & 0x80 != 0 {
        blocks |= u64::from(word(0x150)) << 32;
        free |= u64::from(word(0x158)) << 32;
    }
    ensure!(blocks != 0 && free <= blocks, "invalid ext4 block or free block count");
    let used = blocks - free;
    Ok(Some(used.checked_mul(1024 << block_shift).context("ext4 used size overflow")?))
}

/// Size of a direct, single-device EROFS image supported by the recovery kernel.
pub fn erofs_size_from_superblock(sb: &[u8; 1024]) -> Result<Option<u64>> {
    if sb[..4] != EROFS_SUPER_MAGIC {
        return Ok(None);
    }
    let incompat = u32::from_le_bytes(sb[0x50..0x54].try_into()?);
    ensure!(incompat & 0x80 == 0, "48-bit EROFS addressing is not supported here");
    ensure!(incompat & 0x08 == 0 || sb[0x56..0x58] == [0, 0], "EROFS needs additional backing devices");
    let shift = sb[0x0c];
    ensure!((9..=16).contains(&shift), "invalid EROFS block size shift {shift}");
    let blocks = u64::from(u32::from_le_bytes(sb[0x24..0x28].try_into()?));
    let bytes = blocks << shift;
    ensure!(bytes >= SUPER_OFFSET + 128, "invalid EROFS filesystem size");
    Ok(Some(bytes))
}

pub fn f2fs_size_from_superblock(sb: &[u8; 3072]) -> Result<Option<u64>> {
    if sb[..4] != F2FS_SUPER_MAGIC {
        return Ok(None);
    }
    let block_shift = u32::from_le_bytes(sb[0x10..0x14].try_into()?);
    ensure!(block_shift == 12, "unsupported F2FS block size shift {block_shift}");
    let blocks = u64::from_le_bytes(sb[0x24..0x2c].try_into()?);
    ensure!(blocks > 2, "invalid F2FS block count {blocks}");
    ensure!(sb[2185] == 0, "F2FS names external backing devices");
    Ok(Some(blocks.checked_mul(4096).context("F2FS filesystem size overflow")?))
}

/// Identify a single-device Android filesystem from bytes 1024..4096.
pub fn android_filesystem(sb: &[u8; 3072]) -> Result<Option<(&'static str, u64)>> {
    let primary: &[u8; 1024] = sb[..1024].try_into()?;
    let ext4 = primary[0x38..0x3a] == EXT4_SUPER_MAGIC;
    let erofs = primary[..4] == EROFS_SUPER_MAGIC;
    let f2fs = sb[..4] == F2FS_SUPER_MAGIC;
    ensure!(u8::from(ext4) + u8::from(erofs) + u8::from(f2fs) <= 1, "conflicting filesystem signatures");
    match (ext4, erofs, f2fs) {
        (true, false, false) => Ok(ext4_size_from_superblock(primary)?.map(|bytes| ("ext4", bytes))),
        (false, true, false) => Ok(erofs_size_from_superblock(primary)?.map(|bytes| ("erofs", bytes))),
        (false, false, true) => Ok(f2fs_size_from_superblock(sb)?.map(|bytes| ("f2fs", bytes))),
        _ => Ok(None),
    }
}

/// Read and size-check an Android filesystem from a block device.
pub fn android_filesystem_on(device: &Path) -> Result<Option<&'static str>> {
    let mut file = File::open(device).with_context(|| format!("open {}", device.display()))?;
    let mut superblock = [0; 3072];
    file.seek(SeekFrom::Start(1024))?;
    file.read_exact(&mut superblock)
        .with_context(|| format!("read the superblock on {}", device.display()))?;
    let Some((filesystem, size)) = android_filesystem(&superblock)? else { return Ok(None) };
    ensure!(size <= crate::size_bytes(device)?, "{filesystem} is larger than {}", device.display());
    Ok(Some(filesystem))
}

/// The filesystem blkid names in a line such as
/// `/dev/block/dm-8: LABEL="data" UUID="…" TYPE="f2fs"`.
fn named(said: &str) -> Option<String> {
    said.split_whitespace().find_map(|field| {
        let value = field.strip_prefix("TYPE=")?.trim_matches('"');
        (!value.is_empty()).then(|| value.to_string())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ext4_encryption_probe_requires_a_valid_superblock() {
        let mut superblock = [0; 1024];
        assert!(ext4_file_encryption(&superblock).is_err());
        superblock[0x38..0x3a].copy_from_slice(&[0x53, 0xef]);
        superblock[4] = 17;
        assert!(!ext4_file_encryption(&superblock).unwrap());
        superblock[0x62] = 1;
        assert!(ext4_file_encryption(&superblock).unwrap());
    }

    #[test]
    fn ext4_size_distinguishes_missing_and_invalid_superblocks_and_reads_64_bit_sizes() {
        let mut sb = [0; 1024];
        assert_eq!(ext4_size_from_superblock(&sb).unwrap(), None);
        sb[0x38..0x3a].copy_from_slice(&[0x53, 0xef]);
        assert!(ext4_size_from_superblock(&sb).is_err());
        sb[0x04..0x08].copy_from_slice(&17u32.to_le_bytes());
        sb[0x0c..0x10].copy_from_slice(&5u32.to_le_bytes());
        sb[0x18] = 2;
        sb[0x150] = 1;
        assert_eq!(ext4_size_from_superblock(&sb).unwrap(), Some(17 * 4096));
        assert_eq!(ext4_used_from_superblock(&sb).unwrap(), Some(12 * 4096));
        sb[0x60] = 0x80;
        sb[0x158] = 1;
        assert_eq!(ext4_size_from_superblock(&sb).unwrap(), Some(((1 << 32) + 17) * 4096));
        assert_eq!(ext4_used_from_superblock(&sb).unwrap(), Some(12 * 4096));
        sb[0x18] = 7;
        assert!(ext4_size_from_superblock(&sb).is_err());
    }

    #[test]
    fn android_signatures_distinguish_blank_and_truncated_devices() {
        let mut image = [0; 8192];
        assert_eq!(android_signature(io::Cursor::new(image)).unwrap(), None);
        image[1024..1028].copy_from_slice(&[0xe2, 0xe1, 0xf5, 0xe0]);
        assert_eq!(android_signature(io::Cursor::new(image)).unwrap(), Some("erofs"));
        assert_eq!(android_signature(io::Cursor::new(&image[..1027])).unwrap(), None);
        image[1024..1028].copy_from_slice(&F2FS_SUPER_MAGIC);
        assert_eq!(android_signature(io::Cursor::new(image)).unwrap(), Some("f2fs"));
    }

    #[test]
    fn f2fs_backup_signature_is_used_when_no_primary_filesystem_is_present() {
        let mut image = [0; 8192];
        image[5120..5124].copy_from_slice(&F2FS_SUPER_MAGIC);
        assert_eq!(android_signature(io::Cursor::new(image)).unwrap(), Some("f2fs"));
        image[1080..1082].copy_from_slice(&EXT4_SUPER_MAGIC);
        assert_eq!(android_signature(io::Cursor::new(image)).unwrap(), Some("ext4"));
    }

    #[test]
    fn the_filesystem_is_read_off_the_line_blkid_prints() {
        assert_eq!(named("/dev/block/dm-8: TYPE=\"f2fs\"\n").as_deref(), Some("f2fs"));
        assert_eq!(named("/dev/block/dm-9: LABEL=\"metadata\" UUID=\"2d0f\" TYPE=\"ext4\"").as_deref(), Some("ext4"));
    }

    #[test]
    fn a_partition_blkid_makes_nothing_of_holds_no_filesystem_it_knows() {
        assert_eq!(named(""), None, "a partition it says nothing about");
        assert_eq!(named("/dev/block/dm-8: PTTYPE=\"dos\""), None, "a partition table is not a filesystem");
    }
}
