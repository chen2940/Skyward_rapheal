use crate::avb;
use anyhow::{ensure, Context, Result};
use sha2::{Digest, Sha256};
use skyward_bootimg::BootImage;
use std::fs::{self, File};
use std::io::{Cursor, Write};
use std::path::Path;

const PARTITION_SIZE: usize = 64 * 1024 * 1024;
const REFERENCE_SHA256: &str = "5daa1c6babb6cc89e0ef715a1ca7a62cf4c733b1b94d47916020d2676694d269";
const FDT_MAGIC: u32 = 0xd00d_feed;
const DT_TABLE_MAGIC: u32 = 0xd7b7_ab1e;
const TABLE_HEADER_SIZE: u32 = 32;
const TABLE_ENTRY_SIZE: u32 = 32;
const DT_PAGE_SIZE: u32 = 4096;

pub(super) fn pack(reference: &Path, artifacts: &Path, out: &Path) -> Result<()> {
    let reference_size = fs::metadata(reference)?.len();
    ensure!(reference_size == PARTITION_SIZE as u64, "expected a 64 MiB reference image");
    let reference_bytes = fs::read(reference)?;
    ensure!(format!("{:x}", Sha256::digest(&reference_bytes)) == REFERENCE_SHA256,
        "reference is not the known Skyward Raphael test33 image");
    let rollback_index = avb::stock_rollback_index(Cursor::new(&reference_bytes), PARTITION_SIZE)?;
    let mut image = BootImage::parse_recovery(&reference_bytes)?;
    drop(reference_bytes);
    replace_payload(&mut image, artifacts)?;
    let payload = image.to_bytes()?;
    let bytes = avb::footed(&payload, "recovery", PARTITION_SIZE, &Sha256::digest(&payload), &[], rollback_index)?;
    let mut output = File::create_new(out).with_context(|| format!("create {}", out.display()))?;
    output.write_all(&bytes)?;
    output.sync_all()?;
    Ok(())
}

pub(super) fn replace_payload(image: &mut BootImage, artifacts: &Path) -> Result<()> {
    let mut kernel = fs::read(artifacts.join("Image.gz"))?;
    ensure!(kernel.starts_with(b"\x1f\x8b\x08"), "expected a gzip ARM64 kernel");
    let base = fs::read(artifacts.join("sm8150-v2.dtb"))?;
    check_fdt(&base).context("SM8150 v2 base DTB")?;
    kernel.extend_from_slice(&base);
    let overlay = fs::read(artifacts.join("raphael-sm8150-overlay.dtbo"))?;
    image.replace_v1_recovery_payload(kernel, dt_table(&overlay)?)
}

fn check_fdt(bytes: &[u8]) -> Result<()> {
    ensure!(bytes.len() >= 40, "truncated FDT");
    ensure!(bytes[..4] == FDT_MAGIC.to_be_bytes(), "invalid FDT magic");
    let size = u32::from_be_bytes(bytes[4..8].try_into()?);
    ensure!(size as usize == bytes.len(), "FDT size does not match its header");
    Ok(())
}

fn dt_table(overlay: &[u8]) -> Result<Vec<u8>> {
    check_fdt(overlay).context("Raphael overlay")?;
    let length = u32::try_from(overlay.len())?;
    let offset = TABLE_HEADER_SIZE + TABLE_ENTRY_SIZE;
    let size = offset.checked_add(length).context("DTBO table too large")?;
    let mut table = Vec::with_capacity(size as usize);
    for word in [DT_TABLE_MAGIC, size, TABLE_HEADER_SIZE, TABLE_ENTRY_SIZE, 1,
        TABLE_HEADER_SIZE, DT_PAGE_SIZE, 0, length, offset, 0, 0, 0, 0, 0, 0] {
        table.extend_from_slice(&word.to_be_bytes());
    }
    table.extend_from_slice(overlay);
    Ok(table)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recovery_dtbo_table_contains_one_unpadded_fdt() {
        let mut overlay = [0; 43];
        overlay[..4].copy_from_slice(&FDT_MAGIC.to_be_bytes());
        overlay[4..8].copy_from_slice(&43u32.to_be_bytes());
        let table = dt_table(&overlay).unwrap();
        assert_eq!(&table[..8], &hex_bytes(DT_TABLE_MAGIC, 107));
        assert_eq!(&table[32..40], &hex_bytes(43, 64));
        assert_eq!(&table[40..64], &[0; 24]);
        assert_eq!(&table[64..], &overlay);
        assert!(dt_table(&overlay[..42]).is_err());
    }

    fn hex_bytes(first: u32, second: u32) -> Vec<u8> {
        [first.to_be_bytes(), second.to_be_bytes()].concat()
    }
}
