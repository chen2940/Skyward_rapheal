//! What a partition holds now: the filesystem on it, which need not be the
//! one the phone's own table names for it. blkid names the filesystems it
//! knows; erofs, which the ramdisk's blkid does not know, is read by the
//! erofs tools the ramdisk carries.

use crate::tools;
use anyhow::{Context, Result, ensure};
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

/// blkid is one of the commands in the ramdisk's box of them, which takes
/// the name of the one to run.
const BOX: &str = "toybox";
const BLKID: &str = "blkid";

/// What reads an erofs superblock, ending well only on one.
const DUMP_EROFS: &str = "dump.erofs";
const EROFS: &str = "erofs";

/// The filesystem on `device`; none where it holds nothing known, which is
/// how a partition reads after it has been discarded.
pub fn filesystem(device: &Path) -> Result<Option<String>> {
    let path = tools::path(device)?;
    let ran = tools::find(BOX)?.run(&[BLKID.to_string(), path.clone()])?;
    if let Some(named) = named(&ran.said) {
        return Ok(Some(named));
    }
    let erofs = tools::find(DUMP_EROFS)?.run(&[path])?;
    Ok((erofs.status == 0).then(|| EROFS.to_string()))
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

fn ext4_size_from_superblock(sb: &[u8; 1024]) -> Result<Option<u64>> {
    if sb[0x38..0x3a] != [0x53, 0xef] {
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
    fn ext4_size_distinguishes_missing_and_invalid_superblocks_and_reads_64_bit_sizes() {
        let mut sb = [0; 1024];
        assert_eq!(ext4_size_from_superblock(&sb).unwrap(), None);
        sb[0x38..0x3a].copy_from_slice(&[0x53, 0xef]);
        assert!(ext4_size_from_superblock(&sb).is_err());
        sb[0x04..0x08].copy_from_slice(&17u32.to_le_bytes());
        sb[0x18] = 2;
        sb[0x150] = 1;
        assert_eq!(ext4_size_from_superblock(&sb).unwrap(), Some(17 * 4096));
        sb[0x60] = 0x80;
        assert_eq!(ext4_size_from_superblock(&sb).unwrap(), Some(((1 << 32) + 17) * 4096));
        sb[0x18] = 7;
        assert!(ext4_size_from_superblock(&sb).is_err());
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
